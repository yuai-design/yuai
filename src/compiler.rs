use crate::ir::*;
use crate::typecheck;
use crate::value::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CompileError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "compile error at {}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for CompileError {}

/// Compile a `.yuai` source string into a typechecked `Bundle`.
/// Supports inline `module foo { ... }` blocks and `use` statements.
pub fn compile(source: &str) -> Result<Bundle, CompileError> {
    compile_with_ports(source, &[])
}

/// Compile a `.yuai` source string with external `.port.json` manifests auto-wrapped into modules
/// named after each port (e.g. `use gtk4::HeaderBar` or `<gtk4::HeaderBar />`).
pub fn compile_with_ports(source: &str, extra_ports: &[PortDef]) -> Result<Bundle, CompileError> {
    let mut parser = Parser::new(source);
    let parsed_mods = parser.parse_module_items("")?;
    compile_parsed_modules(parsed_mods, Some(0), extra_ports)
}

#[derive(Debug, Clone)]
enum UseTree {
    /// `use a::b::Item` or `use a::b::Item as Alias`
    Single(Vec<String>, Option<String>),
    /// `use a::b::*`
    Glob(Vec<String>),
    /// `use a::b::{Item1, Item2 as Alias}`
    Group(Vec<String>, Vec<(String, Option<String>)>),
}

struct ParsedModule {
    namespace: String,
    uses: Vec<UseTree>,
    targets: Vec<TargetDef>,
    schemas: Vec<SchemaDef>,
    enums: Vec<EnumDef>,
    themes: Vec<ThemeDef>,
    styles: Vec<StyleDef>,
    stores: Vec<StoreDef>,
    functions: Vec<FunDef>,
    widgets: Vec<WidgetDef>,
    ports: Vec<PortDef>,
    sources: Vec<SourceDef>,
    components: Vec<ComponentDef>,
    tests: Vec<TestDef>,
    entry_hint: Option<String>,
}

/// Compile a `.yuai` project rooted at `path`'s parent directory using directory-based namespacing,
/// inline `module foo { ... }` blocks, `use` statements, and auto-discovered `yuai.toml` port manifests.
pub fn compile_file(path: &Path) -> Result<Bundle, CompileError> {
    compile_file_with_ports(path, &[])
}

/// Compile a `.yuai` project with explicit `.port.json` manifests plus any discovered in `yuai.toml`.
pub fn compile_file_with_ports(path: &Path, extra_ports: &[PortDef]) -> Result<Bundle, CompileError> {
    let root_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let entry_canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());

    let mut files = Vec::new();
    collect_yuai_files(root_dir, &mut files)?;
    files.sort();

    let mut all_mods = Vec::new();
    let mut entry_mod_idx = None;

    for file_path in &files {
        let src = std::fs::read_to_string(file_path).map_err(|e| CompileError {
            message: format!("failed to read '{}': {}", file_path.display(), e),
            line: 1,
            col: 1,
        })?;
        let ns = namespace_for_file(root_dir, file_path);
        let file_canon = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.clone());
        let is_entry = file_canon == entry_canon;
        let mut parser = Parser::new(&src);
        let mods = parser.parse_module_items(&ns)?;
        if is_entry && !mods.is_empty() {
            entry_mod_idx = Some(all_mods.len());
        }
        all_mods.extend(mods);
    }

    let mut combined_ports: Vec<PortDef> = extra_ports.to_vec();
    let discovered = crate::ports::discover_project_config(path).ports;
    for dp in discovered {
        if !combined_ports
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&dp.name))
        {
            combined_ports.push(dp);
        }
    }

    compile_parsed_modules(all_mods, entry_mod_idx, &combined_ports)
}

fn synthesize_port_widget(port_name: &str, comp: &PortComponentDef) -> WidgetDef {
    let properties = comp
        .properties
        .iter()
        .map(|p| {
            let default = if let Some(val) = &p.default {
                Some(Chunk {
                    ops: vec![Op::PushConst(val.clone())],
                })
            } else if !p.required {
                Some(Chunk {
                    ops: vec![Op::PushConst(Value::Null)],
                })
            } else {
                None
            };
            StateDecl {
                name: p.name.clone(),
                ty: p.ty.clone(),
                default,
            }
        })
        .collect();
    let events = comp
        .events
        .iter()
        .map(|e| EventDecl {
            name: e.name.clone(),
            params: e.params.clone(),
        })
        .collect();
    WidgetDef {
        name: format!("{}::{}", port_name, comp.name),
        properties,
        events,
        fallback: Vec::new(),
        provider_port: Some(port_name.to_string()),
        slots: Some(comp.slots.clone()),
        doc: comp.doc.clone(),
    }
}

fn compile_parsed_modules(
    parsed_mods: Vec<ParsedModule>,
    entry_mod_idx: Option<usize>,
    extra_ports: &[PortDef],
) -> Result<Bundle, CompileError> {
    let mut global_symbols: BTreeSet<String> = BTreeSet::new();
    let mut ns_members: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();

    // Auto-module-wrap every target-provided component & enum under a module named after its port
    // (both from inline `port foo { ... }` blocks and external `.port.json` manifests).
    let mut all_ports_for_symbols: Vec<PortDef> = extra_ports.to_vec();
    for pm in &parsed_mods {
        for p in &pm.ports {
            if let Some(existing) = all_ports_for_symbols
                .iter_mut()
                .find(|ep| ep.name.eq_ignore_ascii_case(&p.name))
            {
                *existing = p.clone();
            } else {
                all_ports_for_symbols.push(p.clone());
            }
        }
    }
    for port in &all_ports_for_symbols {
        let ns = port.name.clone();
        for comp in &port.components {
            global_symbols.insert(format!("{}::{}", ns, comp.name));
            ns_members.entry(ns.clone()).or_default().push(comp.name.clone());
        }
        for en in &port.enums {
            global_symbols.insert(format!("{}::{}", ns, en.name));
            ns_members.entry(ns.clone()).or_default().push(en.name.clone());
        }
    }

    for pm in &parsed_mods {
        let qualify = |name: &str| -> String {
            if pm.namespace.is_empty() {
                name.to_string()
            } else {
                format!("{}::{}", pm.namespace, name)
            }
        };
        for t in &pm.targets {
            global_symbols.insert(qualify(&t.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(t.name.clone());
        }
        for s in &pm.schemas {
            global_symbols.insert(qualify(&s.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(s.name.clone());
        }
        for e in &pm.enums {
            global_symbols.insert(qualify(&e.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(e.name.clone());
        }
        for st in &pm.styles {
            global_symbols.insert(qualify(&st.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(st.name.clone());
        }
        for st in &pm.stores {
            global_symbols.insert(qualify(&st.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(st.name.clone());
        }
        for f in &pm.functions {
            global_symbols.insert(qualify(&f.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(f.name.clone());
        }
        for w in &pm.widgets {
            global_symbols.insert(qualify(&w.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(w.name.clone());
        }
        for p in &pm.ports {
            global_symbols.insert(qualify(&p.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(p.name.clone());
        }
        for s in &pm.sources {
            global_symbols.insert(qualify(&s.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(s.name.clone());
        }
        for c in &pm.components {
            global_symbols.insert(qualify(&c.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(c.name.clone());
        }
    }

    let mut merged_targets = Vec::new();
    let mut merged_schemas = Vec::new();
    let mut merged_enums = Vec::new();
    let mut merged_themes = Vec::new();
    let mut merged_styles = Vec::new();
    let mut merged_stores = Vec::new();
    let mut merged_functions = Vec::new();
    let mut merged_widgets = Vec::new();
    let mut merged_ports = Vec::new();
    let mut merged_sources = Vec::new();
    let mut merged_components = Vec::new();
    let mut merged_tests = Vec::new();
    let mut entry_name = String::new();

    for (idx, pm) in parsed_mods.into_iter().enumerate() {
        let mut scope: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();

        // 1. All symbols in the module's own namespace are directly in scope
        if let Some(members) = ns_members.get(&pm.namespace) {
            for m in members {
                let q = if pm.namespace.is_empty() {
                    m.clone()
                } else {
                    format!("{}::{}", pm.namespace, m)
                };
                scope.insert(m.clone(), q);
            }
        }

        // 2. Process Rust-style `use` statements (including `as Alias` for disambiguation)
        for u in &pm.uses {
            match u {
                UseTree::Single(segs, alias) => {
                    let q = segs.join("::");
                    if !global_symbols.contains(&q) {
                        return Err(CompileError {
                            message: format!("unresolved `use {}`", q),
                            line: 1,
                            col: 1,
                        });
                    }
                    if let Some(local_name) = alias.as_ref().or_else(|| segs.last()) {
                        scope.insert(local_name.clone(), q);
                    }
                }
                UseTree::Glob(prefix) => {
                    let target_ns = prefix.join("::");
                    let Some(members) = ns_members.get(&target_ns) else {
                        return Err(CompileError {
                            message: format!("unresolved namespace `{}::*`", target_ns),
                            line: 1,
                            col: 1,
                        });
                    };
                    for m in members {
                        let q = if target_ns.is_empty() {
                            m.clone()
                        } else {
                            format!("{}::{}", target_ns, m)
                        };
                        scope.insert(m.clone(), q);
                    }
                }
                UseTree::Group(prefix, names) => {
                    let target_ns = prefix.join("::");
                    for (name, alias) in names {
                        let q = if target_ns.is_empty() {
                            name.clone()
                        } else {
                            format!("{}::{}", target_ns, name)
                        };
                        if !global_symbols.contains(&q) {
                            return Err(CompileError {
                                message: format!("unresolved `use {}`", q),
                                line: 1,
                                col: 1,
                            });
                        }
                        let local_name = alias.as_ref().unwrap_or(name);
                        scope.insert(local_name.clone(), q);
                    }
                }
            }
        }

        let qualify_own = |name: &str| -> String {
            if pm.namespace.is_empty() {
                name.to_string()
            } else {
                format!("{}::{}", pm.namespace, name)
            }
        };

        if Some(idx) == entry_mod_idx {
            if let Some(ref hint) = pm.entry_hint {
                entry_name = qualify_own(hint);
            }
        }

        for mut t in pm.targets {
            t.name = qualify_own(&t.name);
            merged_targets.push(t);
        }
        for mut s in pm.schemas {
            s.name = qualify_own(&s.name);
            merged_schemas.push(s);
        }
        for mut e in pm.enums {
            e.name = qualify_own(&e.name);
            merged_enums.push(e);
        }
        for th in pm.themes {
            merged_themes.push(th);
        }
        for mut st in pm.styles {
            st.name = qualify_own(&st.name);
            merged_styles.push(st);
        }
        for mut st in pm.stores {
            st.name = qualify_own(&st.name);
            for sig in &mut st.signals {
                if let Some(d) = &mut sig.default {
                    resolve_chunk_scopes(d, &scope);
                }
            }
            for d in &mut st.derived {
                if let Some(expr) = &mut d.default {
                    resolve_chunk_scopes(expr, &scope);
                }
            }
            for a in &mut st.actions {
                resolve_chunk_scopes(&mut a.body, &scope);
            }
            merged_stores.push(st);
        }
        for mut f in pm.functions {
            f.name = qualify_own(&f.name);
            resolve_chunk_scopes(&mut f.body, &scope);
            merged_functions.push(f);
        }
        for mut w in pm.widgets {
            w.name = qualify_own(&w.name);
            resolve_ui_scopes(&mut w.fallback, &scope);
            merged_widgets.push(w);
        }
        for p in pm.ports {
            merged_ports.push(p);
        }
        for mut s in pm.sources {
            s.name = qualify_own(&s.name);
            merged_sources.push(s);
        }
        for mut c in pm.components {
            c.name = qualify_own(&c.name);
            for p in &mut c.properties {
                if let Some(d) = &mut p.default {
                    resolve_chunk_scopes(d, &scope);
                }
            }
            for s in &mut c.states {
                if let Some(d) = &mut s.default {
                    resolve_chunk_scopes(d, &scope);
                }
            }
            for d in &mut c.derived {
                if let Some(expr) = &mut d.default {
                    resolve_chunk_scopes(expr, &scope);
                }
            }
            for f in &mut c.functions {
                resolve_chunk_scopes(&mut f.body, &scope);
            }
            resolve_ui_scopes(&mut c.render, &scope);
            merged_components.push(c);
        }
        for mut t in pm.tests {
            for step in &mut t.steps {
                match step {
                    TestStep::Render { component, .. } => {
                        *component = resolve_name(component, &scope);
                    }
                    TestStep::Provide { source, .. }
                    | TestStep::Stream { source, .. }
                    | TestStep::Reply { source, .. } => {
                        *source = resolve_name(source, &scope);
                    }
                    _ => {}
                }
            }
            merged_tests.push(t);
        }
    }

    if entry_name.is_empty() {
        entry_name = merged_components
            .iter()
            .find(|c| c.name == "Main" || c.name == "App")
            .or_else(|| merged_components.first())
            .map(|c| c.name.clone())
            .unwrap_or_default();
    }

    // Materialize auto-module-wrapped target-provided components & enums into the bundle
    for port in &all_ports_for_symbols {
        for comp in &port.components {
            let synth = synthesize_port_widget(&port.name, comp);
            if !merged_widgets.iter().any(|w| w.name == synth.name) {
                merged_widgets.push(synth);
            }
        }
        for en in &port.enums {
            let mut qen = en.clone();
            qen.name = format!("{}::{}", port.name, en.name);
            if !merged_enums.iter().any(|e| e.name == qen.name) {
                merged_enums.push(qen);
            }
        }
        if !merged_ports
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&port.name))
        {
            merged_ports.push(port.clone());
        }
    }

    let mut bundle = Bundle {
        version: BUNDLE_VERSION,
        entry: entry_name,
        targets: merged_targets,
        requires: BundleRequires::default(),
        schemas: merged_schemas,
        enums: merged_enums,
        themes: merged_themes,
        styles: merged_styles,
        stores: merged_stores,
        functions: merged_functions,
        widgets: merged_widgets,
        ports: merged_ports,
        sources: merged_sources,
        components: merged_components,
        tests: merged_tests,
    };
    resolve_source_calls(&mut bundle);
    bundle.requires = crate::ports::compute_requires(&bundle);
    validate_bundle(&bundle)?;
    Ok(bundle)
}

/// Post-parse pass:
/// 1. Rewrites `Op::InvokeCommand` into `Op::CreateDemand` when targeting a declared `query` or `stream`.
/// 2. Rewrites `Op::InvokeCommand` into `Op::CallStoreAction` when targeting a declared `store` action.
/// 3. Rewrites `[LoadVar(Store), GetField(f)]` into `Op::LoadStoreSignal` and `[LoadVar("theme"), GetField(t)]` into `Op::LoadThemeToken`.
fn resolve_source_calls(bundle: &mut Bundle) {
    let demand_members: BTreeSet<(String, String)> = bundle
        .sources
        .iter()
        .flat_map(|s| {
            s.queries
                .iter()
                .chain(s.streams.iter())
                .map(move |q| (s.name.clone(), q.name.clone()))
        })
        .collect();
    let store_names: BTreeSet<String> = bundle.stores.iter().map(|s| s.name.clone()).collect();
    let store_actions: BTreeSet<(String, String)> = bundle
        .stores
        .iter()
        .flat_map(|s| s.actions.iter().map(move |a| (s.name.clone(), a.name.clone())))
        .collect();

    for st in &mut bundle.stores {
        for sig in &mut st.signals {
            if let Some(ch) = &mut sig.default {
                resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
            }
        }
        for d in &mut st.derived {
            if let Some(ch) = &mut d.default {
                resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
            }
        }
        for a in &mut st.actions {
            resolve_chunk_source_calls(&mut a.body, &demand_members, &store_names, &store_actions);
        }
    }
    for f in &mut bundle.functions {
        resolve_chunk_source_calls(&mut f.body, &demand_members, &store_names, &store_actions);
    }
    for w in &mut bundle.widgets {
        for p in &mut w.properties {
            if let Some(c) = &mut p.default {
                resolve_chunk_source_calls(c, &demand_members, &store_names, &store_actions);
            }
        }
        resolve_ui_source_calls(&mut w.fallback, &demand_members, &store_names, &store_actions);
    }
    for c in &mut bundle.components {
        for p in &mut c.properties {
            if let Some(ch) = &mut p.default {
                resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
            }
        }
        for s in &mut c.states {
            if let Some(ch) = &mut s.default {
                resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
            }
        }
        for d in &mut c.derived {
            if let Some(ch) = &mut d.default {
                resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
            }
        }
        for f in &mut c.functions {
            resolve_chunk_source_calls(&mut f.body, &demand_members, &store_names, &store_actions);
        }
        for st in &mut c.styles {
            for prop in &mut st.props {
                if let StyleValue::Dynamic(ch) = &mut prop.value {
                    resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
                }
            }
            for r in &mut st.rules {
                for prop in &mut r.props {
                    if let StyleValue::Dynamic(ch) = &mut prop.value {
                        resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
                    }
                }
            }
            for r in &mut st.state_rules {
                for prop in &mut r.props {
                    if let StyleValue::Dynamic(ch) = &mut prop.value {
                        resolve_chunk_source_calls(ch, &demand_members, &store_names, &store_actions);
                    }
                }
            }
        }
        resolve_ui_source_calls(&mut c.render, &demand_members, &store_names, &store_actions);
    }
}

fn resolve_chunk_source_calls(
    chunk: &mut Chunk,
    demand_members: &BTreeSet<(String, String)>,
    store_names: &BTreeSet<String>,
    store_actions: &BTreeSet<(String, String)>,
) {
    // First pass: rewrite single ops and recurse into nested chunks
    for op in &mut chunk.ops {
        match op {
            Op::InvokeCommand {
                source,
                command,
                arg_names,
                ok_chunk,
                err_chunk,
                ..
            } => {
                if let Some(c) = ok_chunk {
                    resolve_chunk_source_calls(c, demand_members, store_names, store_actions);
                }
                if let Some(c) = err_chunk {
                    resolve_chunk_source_calls(c, demand_members, store_names, store_actions);
                }
                if ok_chunk.is_none() && err_chunk.is_none() {
                    if demand_members.contains(&(source.clone(), command.clone())) {
                        *op = Op::CreateDemand {
                            source: source.clone(),
                            query: command.clone(),
                            arg_names: arg_names.clone(),
                            stream_ops: Vec::new(),
                        };
                    } else if store_actions.contains(&(source.clone(), command.clone())) {
                        *op = Op::CallStoreAction {
                            store: source.clone(),
                            action: command.clone(),
                            arg_count: arg_names.len(),
                        };
                    }
                }
            }
            Op::CreateDemand { stream_ops, .. } => {
                for sop in stream_ops {
                    if let StreamOp::Fold { init, reducer, .. } = sop {
                        resolve_chunk_source_calls(init, demand_members, store_names, store_actions);
                        resolve_chunk_source_calls(reducer, demand_members, store_names, store_actions);
                    }
                }
            }
            Op::ListTransform { body, .. } => {
                resolve_chunk_source_calls(body, demand_members, store_names, store_actions);
            }
            Op::ListReduce { init, body, .. } => {
                resolve_chunk_source_calls(init, demand_members, store_names, store_actions);
                resolve_chunk_source_calls(body, demand_members, store_names, store_actions);
            }
            _ => {}
        }
    }

    // Second pass: peephole `[LoadVar(Store), GetField(f)]` -> `LoadStoreSignal`
    // and `[LoadVar("theme"), GetField(tok)]` -> `LoadThemeToken` while adjusting jump targets!
    let mut i = 0;
    while i + 1 < chunk.ops.len() {
        let replacement = match (&chunk.ops[i], &chunk.ops[i + 1]) {
            (Op::LoadVar(name), Op::GetField(field)) if store_names.contains(name) => {
                Some(Op::LoadStoreSignal {
                    store: name.clone(),
                    field: field.clone(),
                })
            }
            (Op::LoadVar(name), Op::GetField(tok)) if name == "theme" => {
                Some(Op::LoadThemeToken(tok.clone()))
            }
            _ => None,
        };
        if let Some(new_op) = replacement {
            chunk.ops[i] = new_op;
            chunk.ops.remove(i + 1);
            // Fix up any Jump / JumpIfFalse targets past `i + 1`
            for op in &mut chunk.ops {
                match op {
                    Op::Jump(t) | Op::JumpIfFalse(t) if *t > i + 1 => *t -= 1,
                    _ => {}
                }
            }
        }
        i += 1;
    }
}

fn resolve_ui_source_calls(
    nodes: &mut [UiNode],
    demand_members: &BTreeSet<(String, String)>,
    store_names: &BTreeSet<String>,
    store_actions: &BTreeSet<(String, String)>,
) {
    for node in nodes {
        match node {
            UiNode::TextExpr(ch) => {
                resolve_chunk_source_calls(ch, demand_members, store_names, store_actions);
            }
            UiNode::Element {
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
                ..
            } => {
                for sref in style_ref.iter_mut().chain(extra_styles.iter_mut()) {
                    for arg in &mut sref.args {
                        resolve_chunk_source_calls(arg, demand_members, store_names, store_actions);
                    }
                }
                for a in attrs {
                    resolve_chunk_source_calls(&mut a.value, demand_members, store_names, store_actions);
                }
                for ev in events {
                    resolve_chunk_source_calls(&mut ev.handler, demand_members, store_names, store_actions);
                }
                resolve_ui_source_calls(children, demand_members, store_names, store_actions);
            }
            UiNode::WhenValue { expr, arms } => {
                resolve_chunk_source_calls(expr, demand_members, store_names, store_actions);
                for (_, body) in arms {
                    resolve_ui_source_calls(body, demand_members, store_names, store_actions);
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    resolve_ui_source_calls(body, demand_members, store_names, store_actions);
                }
            }
            UiNode::Let { value, body, .. } => {
                resolve_chunk_source_calls(value, demand_members, store_names, store_actions);
                resolve_ui_source_calls(body, demand_members, store_names, store_actions);
            }
            UiNode::For {
                list_expr,
                key_expr,
                body,
                ..
            } => {
                resolve_chunk_source_calls(list_expr, demand_members, store_names, store_actions);
                if let Some(k) = key_expr {
                    resolve_chunk_source_calls(k, demand_members, store_names, store_actions);
                }
                resolve_ui_source_calls(body, demand_members, store_names, store_actions);
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                resolve_chunk_source_calls(cond, demand_members, store_names, store_actions);
                resolve_ui_source_calls(then_branch, demand_members, store_names, store_actions);
                resolve_ui_source_calls(else_branch, demand_members, store_names, store_actions);
            }
            UiNode::ComponentRef {
                style_ref,
                extra_styles,
                props,
                events,
                children,
                ..
            } => {
                for sref in style_ref.iter_mut().chain(extra_styles.iter_mut()) {
                    for arg in &mut sref.args {
                        resolve_chunk_source_calls(arg, demand_members, store_names, store_actions);
                    }
                }
                for (_, p) in props {
                    resolve_chunk_source_calls(p, demand_members, store_names, store_actions);
                }
                for ev in events {
                    resolve_chunk_source_calls(&mut ev.handler, demand_members, store_names, store_actions);
                }
                resolve_ui_source_calls(children, demand_members, store_names, store_actions);
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    resolve_chunk_source_calls(&mut ev.handler, demand_members, store_names, store_actions);
                }
            }
            UiNode::SlotFill { children, .. } => {
                resolve_ui_source_calls(children, demand_members, store_names, store_actions)
            }
            UiNode::Slot { .. } | UiNode::TextStatic(_) => {}
        }
    }
}

fn validate_bundle(bundle: &Bundle) -> Result<(), CompileError> {
    if let Err(errs) = typecheck::typecheck(bundle) {
        let joined = errs
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
            .join("; ");
        return Err(CompileError {
            message: format!("type error: {}", joined),
            line: 1,
            col: 1,
        });
    }
    Ok(())
}

fn collect_yuai_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CompileError> {
    let entries = std::fs::read_dir(dir).map_err(|e| CompileError {
        message: format!("failed to read dir '{}': {}", dir.display(), e),
        line: 1,
        col: 1,
    })?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                collect_yuai_files(&p, out)?;
            }
        } else if p.extension().and_then(|s| s.to_str()) == Some("yuai") {
            out.push(p);
        }
    }
    Ok(())
}

fn namespace_for_file(root_dir: &Path, file_path: &Path) -> String {
    let parent = file_path.parent().unwrap_or(root_dir);
    let rel = parent.strip_prefix(root_dir).unwrap_or(Path::new(""));
    rel.components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("::")
}

fn resolve_name(name: &str, scope: &std::collections::BTreeMap<String, String>) -> String {
    if name.contains("::") {
        name.to_string()
    } else {
        scope.get(name).cloned().unwrap_or_else(|| name.to_string())
    }
}

fn resolve_chunk_scopes(chunk: &mut Chunk, scope: &std::collections::BTreeMap<String, String>) {
    for op in &mut chunk.ops {
        match op {
            Op::InvokeCommand {
                source,
                ok_chunk,
                err_chunk,
                ..
            } => {
                *source = resolve_name(source, scope);
                if let Some(c) = ok_chunk {
                    resolve_chunk_scopes(c, scope);
                }
                if let Some(c) = err_chunk {
                    resolve_chunk_scopes(c, scope);
                }
            }
            Op::CreateDemand {
                source, stream_ops, ..
            } => {
                *source = resolve_name(source, scope);
                for sop in stream_ops {
                    if let StreamOp::Fold { init, reducer, .. } = sop {
                        resolve_chunk_scopes(init, scope);
                        resolve_chunk_scopes(reducer, scope);
                    }
                }
            }
            Op::ListTransform { body, .. } => {
                resolve_chunk_scopes(body, scope);
            }
            Op::ListReduce { init, body, .. } => {
                resolve_chunk_scopes(init, scope);
                resolve_chunk_scopes(body, scope);
            }
            Op::LoadStoreSignal { store, .. }
            | Op::StoreStoreSignal { store, .. }
            | Op::StoreStoreSignalIndex { store, .. }
            | Op::CallStoreAction { store, .. } => {
                *store = resolve_name(store, scope);
            }
            Op::LoadVar(name) => {
                if name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                    if let Some(resolved) = scope.get(name.as_str()) {
                        *name = resolved.clone();
                    }
                }
            }
            Op::CallFun { name, .. } => {
                if let Some(resolved) = scope.get(name.as_str()) {
                    *name = resolved.clone();
                }
            }
            _ => {}
        }
    }
}

fn resolve_ui_scopes(nodes: &mut [UiNode], scope: &std::collections::BTreeMap<String, String>) {
    for node in nodes {
        match node {
            UiNode::TextExpr(chunk) => resolve_chunk_scopes(chunk, scope),
            UiNode::Element {
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
                ..
            } => {
                for sref in style_ref.iter_mut().chain(extra_styles.iter_mut()) {
                    if let Some(resolved) = scope.get(sref.name.as_str()) {
                        sref.name = resolved.clone();
                    }
                    for arg in &mut sref.args {
                        resolve_chunk_scopes(arg, scope);
                    }
                }
                for a in attrs {
                    resolve_chunk_scopes(&mut a.value, scope);
                }
                for ev in events {
                    resolve_chunk_scopes(&mut ev.handler, scope);
                }
                resolve_ui_scopes(children, scope);
            }
            UiNode::WhenValue { expr, arms } => {
                resolve_chunk_scopes(expr, scope);
                for (_, body) in arms {
                    resolve_ui_scopes(body, scope);
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    resolve_ui_scopes(body, scope);
                }
            }
            UiNode::Let { value, body, .. } => {
                resolve_chunk_scopes(value, scope);
                resolve_ui_scopes(body, scope);
            }
            UiNode::For {
                list_expr,
                key_expr,
                body,
                ..
            } => {
                resolve_chunk_scopes(list_expr, scope);
                if let Some(k) = key_expr {
                    resolve_chunk_scopes(k, scope);
                }
                resolve_ui_scopes(body, scope);
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                resolve_chunk_scopes(cond, scope);
                resolve_ui_scopes(then_branch, scope);
                resolve_ui_scopes(else_branch, scope);
            }
            UiNode::ComponentRef {
                name,
                style_ref,
                extra_styles,
                props,
                events,
                children,
            } => {
                *name = resolve_name(name, scope);
                for sref in style_ref.iter_mut().chain(extra_styles.iter_mut()) {
                    if let Some(resolved) = scope.get(sref.name.as_str()) {
                        sref.name = resolved.clone();
                    }
                    for arg in &mut sref.args {
                        resolve_chunk_scopes(arg, scope);
                    }
                }
                for (_, p) in props {
                    resolve_chunk_scopes(p, scope);
                }
                for ev in events {
                    resolve_chunk_scopes(&mut ev.handler, scope);
                }
                resolve_ui_scopes(children, scope);
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    resolve_chunk_scopes(&mut ev.handler, scope);
                }
            }
            UiNode::SlotFill { children, .. } => resolve_ui_scopes(children, scope),
            _ => {}
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, CompileError> {
        Err(CompileError {
            message: msg.into(),
            line: self.line,
            col: self.col,
        })
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_str(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws(&mut self) {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek_str("//") {
                while let Some(c) = self.advance() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn consume_str(&mut self, s: &str) -> bool {
        self.skip_ws();
        if self.peek_str(s) {
            for _ in s.chars() {
                self.advance();
            }
            true
        } else {
            false
        }
    }

    fn expect_str(&mut self, s: &str) -> Result<(), CompileError> {
        if self.consume_str(s) {
            Ok(())
        } else {
            self.err(format!("expected '{}'", s))
        }
    }

    fn parse_ident(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                if self.pos == start && (c.is_ascii_digit() || c == '-') {
                    break;
                }
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            self.err("expected identifier")
        } else {
            Ok(self.src[start..self.pos].to_string())
        }
    }

    fn parse_type_expr(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        let start = self.pos;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '(' => {
                    depth += 1;
                    self.advance();
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    self.advance();
                }
                c if depth == 0
                    && (c.is_whitespace()
                        || c == ','
                        || c == '='
                        || c == '{'
                        || c == '}'
                        || c == ';'
                        || c == ')') =>
                {
                    break;
                }
                _ => {
                    self.advance();
                }
            }
        }
        let ty = self.src[start..self.pos].trim().to_string();
        if ty.is_empty() {
            self.err("expected type expression")
        } else {
            Ok(ty)
        }
    }

    fn parse_module_items(&mut self, base_ns: &str) -> Result<Vec<ParsedModule>, CompileError> {
        self.parse_module_body(base_ns, false)
    }

    fn parse_module_body(
        &mut self,
        ns: &str,
        stop_at_brace: bool,
    ) -> Result<Vec<ParsedModule>, CompileError> {
        let mut uses = Vec::new();
        let mut targets = Vec::new();
        let mut schemas = Vec::new();
        let mut enums = Vec::new();
        let mut themes = Vec::new();
        let mut styles = Vec::new();
        let mut stores = Vec::new();
        let mut functions = Vec::new();
        let mut widgets = Vec::new();
        let mut ports = Vec::new();
        let mut sources = Vec::new();
        let mut components = Vec::new();
        let mut tests = Vec::new();
        let mut sub_modules = Vec::new();

        loop {
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            if stop_at_brace && self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "use" => uses.push(self.parse_use_decl()?),
                "module" => {
                    let mod_name = self.parse_ident()?;
                    self.expect_str("{")?;
                    let child_ns = if ns.is_empty() {
                        mod_name
                    } else {
                        format!("{}::{}", ns, mod_name)
                    };
                    let nested = self.parse_module_body(&child_ns, true)?;
                    sub_modules.extend(nested);
                }
                "target" => targets.push(self.parse_target_def()?),
                "schema" => schemas.push(self.parse_schema()?),
                "enum" => enums.push(self.parse_enum()?),
                "theme" => themes.push(self.parse_theme_def()?),
                "style" => {
                    let prefix = if ns.is_empty() {
                        "shared".to_string()
                    } else {
                        ns.replace("::", "-")
                    };
                    styles.push(self.parse_style(&prefix)?);
                }
                "store" => stores.push(self.parse_store_def()?),
                "fun" => functions.push(self.parse_fun_def()?),
                "widget" => widgets.push(self.parse_widget_def()?),
                "port" => ports.push(self.parse_port_def()?),
                "source" => sources.push(self.parse_source()?),
                "component" => components.push(self.parse_component()?),
                "test" => tests.push(self.parse_test_def()?),
                other => return self.err(format!("unexpected top-level keyword '{}'", other)),
            }
        }

        let entry_hint = components
            .iter()
            .find(|c| c.name == "Main" || c.name == "App")
            .or_else(|| components.first())
            .map(|c| c.name.clone());

        let mut out = vec![ParsedModule {
            namespace: ns.to_string(),
            uses,
            targets,
            schemas,
            enums,
            themes,
            styles,
            stores,
            functions,
            widgets,
            ports,
            sources,
            components,
            tests,
            entry_hint,
        }];
        out.extend(sub_modules);
        Ok(out)
    }

    fn parse_theme_def(&mut self) -> Result<ThemeDef, CompileError> {
        self.expect_str("{")?;
        let mut tokens = std::collections::BTreeMap::new();
        let mut rules = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "when" {
                    let subj = self.parse_ident()?;
                    if subj != "target" {
                        return self.err(format!("expected 'when target' in theme, got 'when {}'", subj));
                    }
                    self.expect_str("{")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("}") {
                            break;
                        }
                        let predicate = self.parse_target_predicate()?;
                        self.expect_str("=>")?;
                        self.expect_str("{")?;
                        let mut rule_tokens = std::collections::BTreeMap::new();
                        loop {
                            self.skip_ws();
                            if self.consume_str("}") {
                                break;
                            }
                            let k = self.parse_ident()?;
                            self.expect_str(":")?;
                            let v = self.parse_theme_value()?;
                            let _ = self.consume_str(",");
                            let _ = self.consume_str(";");
                            rule_tokens.insert(k, v);
                        }
                        rules.push(ThemeRule {
                            predicate,
                            tokens: rule_tokens,
                        });
                    }
                    continue;
                }
            }
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;
            let k = self.parse_ident()?;
            self.expect_str(":")?;
            let v = self.parse_theme_value()?;
            let _ = self.consume_str(",");
            let _ = self.consume_str(";");
            tokens.insert(k, v);
        }
        Ok(ThemeDef { tokens, rules })
    }

    fn parse_theme_value(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        if self.peek_str("\"") {
            self.parse_raw_string()
        } else {
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == '\n' || c == ';' || c == '}' || c == ',' {
                    break;
                }
                self.advance();
            }
            Ok(self.src[start..self.pos].trim().to_string())
        }
    }

    fn parse_store_def(&mut self) -> Result<StoreDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut signals = Vec::new();
        let mut derived = Vec::new();
        let mut actions = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "signal" => {
                    let (decl, is_derived) = self.parse_signal_decl()?;
                    if is_derived {
                        derived.push(decl);
                    } else {
                        signals.push(decl);
                    }
                }
                "state" => {
                    signals.push(self.parse_state_decl()?);
                }
                "fun" => {
                    actions.push(self.parse_fun_def()?);
                }
                other => return self.err(format!("unexpected item '{}' in store {}", other, name)),
            }
        }
        Ok(StoreDef {
            name,
            signals,
            derived,
            actions,
        })
    }

    fn parse_test_def(&mut self) -> Result<TestDef, CompileError> {
        let name = self.parse_raw_string()?;
        self.expect_str("{")?;
        let mut steps = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "render" => {
                    let mut component = self.parse_ident()?;
                    while self.consume_str("::") {
                        component = format!("{}::{}", component, self.parse_ident()?);
                    }
                    let mut route = None;
                    let mut target = None;
                    loop {
                        let save = (self.pos, self.line, self.col);
                        if let Ok(opt) = self.parse_ident() {
                            if opt == "route" {
                                route = Some(self.parse_raw_string()?);
                                continue;
                            } else if opt == "target" {
                                target = Some(self.parse_ident()?);
                                continue;
                            }
                        }
                        self.pos = save.0;
                        self.line = save.1;
                        self.col = save.2;
                        break;
                    }
                    steps.push(TestStep::Render {
                        component,
                        route,
                        target,
                    });
                }
                "expect" => {
                    let text = self.parse_raw_string()?;
                    steps.push(TestStep::Expect { text });
                }
                "expect_not" => {
                    let text = self.parse_raw_string()?;
                    steps.push(TestStep::ExpectNot { text });
                }
                "expect_renders" => {
                    self.expect_str("<=")?;
                    let max = self.parse_u32_px()? as usize;
                    steps.push(TestStep::ExpectRendersLte { max });
                }
                "click" => {
                    let label = self.parse_raw_string()?;
                    steps.push(TestStep::Click { label });
                }
                "input" => {
                    let label = self.parse_raw_string()?;
                    let value = self.parse_raw_string()?;
                    steps.push(TestStep::Input { label, value });
                }
                "submit" => steps.push(TestStep::Submit),
                "shortcut" => {
                    let spec = self.parse_raw_string()?;
                    steps.push(TestStep::Shortcut { spec });
                }
                "provide" | "provide_err" => {
                    let ok = kw == "provide";
                    let source = self.parse_ident()?;
                    self.expect_str(".")?;
                    let query = self.parse_ident()?;
                    let args = if self.peek_ws_char() == Some('(') {
                        self.parse_test_named_values()?
                    } else {
                        std::collections::BTreeMap::new()
                    };
                    let value = self.parse_test_value()?;
                    steps.push(TestStep::Provide {
                        source,
                        query,
                        args,
                        ok,
                        value,
                    });
                }
                "stream" => {
                    let source = self.parse_ident()?;
                    self.expect_str(".")?;
                    let stream = self.parse_ident()?;
                    let args = if self.peek_ws_char() == Some('(') {
                        self.parse_test_named_values()?
                    } else {
                        std::collections::BTreeMap::new()
                    };
                    let value = self.parse_test_value()?;
                    steps.push(TestStep::Stream {
                        source,
                        stream,
                        args,
                        value,
                    });
                }
                "reply" | "reply_err" => {
                    let ok = kw == "reply";
                    let source = self.parse_ident()?;
                    self.expect_str(".")?;
                    let command = self.parse_ident()?;
                    let value = self.parse_test_value()?;
                    steps.push(TestStep::Reply {
                        source,
                        command,
                        ok,
                        value,
                    });
                }
                "navigate" => {
                    let path = self.parse_raw_string()?;
                    steps.push(TestStep::Navigate { path });
                }
                other => return self.err(format!("unknown test step '{}'", other)),
            }
            let _ = self.consume_str(";");
        }
        Ok(TestDef { name, steps })
    }

    fn parse_test_named_values(
        &mut self,
    ) -> Result<std::collections::BTreeMap<String, Value>, CompileError> {
        self.expect_str("(")?;
        let mut map = std::collections::BTreeMap::new();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            let k = self.parse_ident()?;
            self.expect_str(":")?;
            let v = self.parse_test_value()?;
            map.insert(k, v);
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(map)
    }

    fn parse_test_value(&mut self) -> Result<Value, CompileError> {
        self.skip_ws();
        if self.consume_str("[") {
            let mut items = Vec::new();
            loop {
                self.skip_ws();
                if self.consume_str("]") {
                    break;
                }
                items.push(self.parse_test_value()?);
                if !self.consume_str(",") {
                    self.expect_str("]")?;
                    break;
                }
            }
            return Ok(Value::List(items));
        }
        if self.consume_str("{") {
            let mut map = std::collections::BTreeMap::new();
            loop {
                self.skip_ws();
                if self.consume_str("}") {
                    break;
                }
                let k = if self.peek_str("\"") {
                    self.parse_raw_string()?
                } else {
                    self.parse_ident()?
                };
                self.expect_str(":")?;
                let v = self.parse_test_value()?;
                map.insert(k, v);
                if !self.consume_str(",") {
                    self.expect_str("}")?;
                    break;
                }
            }
            return Ok(Value::Map(map));
        }
        self.parse_literal_value()
    }

    fn parse_enum(&mut self) -> Result<EnumDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut variants = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            variants.push(self.parse_ident()?);
            let _ = self.consume_str(",");
            let _ = self.consume_str(";");
        }
        Ok(EnumDef { name, variants })
    }

    fn parse_fun_def(&mut self) -> Result<FunDef, CompileError> {
        let name = self.parse_ident()?;
        let params = if self.peek_ws_char() == Some('(') {
            self.parse_param_list()?
        } else {
            Vec::new()
        };
        let return_ty = if self.consume_str(":") {
            self.parse_type_expr()?
        } else {
            "Any".to_string()
        };
        self.expect_str("{")?;
        let body = self.parse_block_chunk()?;
        self.expect_str("}")?;
        Ok(FunDef {
            name,
            params,
            return_ty,
            body,
        })
    }

    fn parse_event_decl(&mut self) -> Result<EventDecl, CompileError> {
        let name = self.parse_ident()?;
        let params = if self.peek_ws_char() == Some('(') {
            self.parse_param_list()?
        } else {
            Vec::new()
        };
        let _ = self.consume_str(";");
        Ok(EventDecl { name, params })
    }

    fn parse_widget_def(&mut self) -> Result<WidgetDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut properties = Vec::new();
        let mut events = Vec::new();
        let mut fallback = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "property" => properties.push(self.parse_state_decl()?),
                "event" => events.push(self.parse_event_decl()?),
                "fallback" => {
                    self.expect_str("{")?;
                    fallback = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
                }
                other => return self.err(format!("unexpected item '{}' in widget {}", other, name)),
            }
        }
        Ok(WidgetDef {
            name,
            properties,
            events,
            fallback,
            provider_port: None,
            slots: None,
            doc: None,
        })
    }

    fn parse_port_def(&mut self) -> Result<PortDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut port = PortDef {
            name,
            form: "desktop".into(),
            ..Default::default()
        };
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "form" => {
                    self.expect_str(":")?;
                    port.form = self.parse_ident()?;
                    let _ = self.consume_str(";");
                }
                "capabilities" => {
                    self.expect_str(":")?;
                    self.expect_str("[")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("]") {
                            break;
                        }
                        port.capabilities.push(self.parse_ident()?);
                        let _ = self.consume_str(",");
                    }
                    let _ = self.consume_str(";");
                }
                "provides" => {
                    let group = self.parse_ident()?;
                    match group.as_str() {
                        "component" => {
                            let comp = self.parse_port_component_def()?;
                            port.widgets.insert(comp.name.clone());
                            port.components.push(comp);
                        }
                        "enum" => {
                            let en = self.parse_enum()?;
                            port.enums.push(en);
                        }
                        _ => {
                            self.expect_str("{")?;
                            let mut items = BTreeSet::new();
                            loop {
                                self.skip_ws();
                                if self.consume_str("}") {
                                    break;
                                }
                                items.insert(self.parse_ident()?);
                                let _ = self.consume_str(",");
                                let _ = self.consume_str(";");
                            }
                            match group.as_str() {
                                "primitives" => port.primitives.extend(items),
                                "widgets" => port.widgets.extend(items),
                                "styles" => port.styles.extend(items),
                                "events" => port.events.extend(items),
                                other => {
                                    return self
                                        .err(format!("unknown provides group '{}' in port", other))
                                }
                            }
                        }
                    }
                }
                "normalizes" => {
                    self.expect_str("{")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("}") {
                            break;
                        }
                        let from = self.parse_ident()?;
                        self.expect_str("=>")?;
                        let to = self.parse_ident()?;
                        port.normalizes.insert(from, to);
                        let _ = self.consume_str(",");
                        let _ = self.consume_str(";");
                    }
                }
                other => return self.err(format!("unexpected item '{}' in port {}", other, port.name)),
            }
        }
        Ok(port)
    }

    fn parse_port_component_def(&mut self) -> Result<PortComponentDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut properties = Vec::new();
        let mut events = Vec::new();
        let mut named_slots = Vec::new();
        let mut saw_slot_decl = false;
        let mut allows_default_slot = false;
        let mut doc = None;
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "doc" => {
                    self.expect_str(":")?;
                    doc = Some(self.parse_raw_string()?);
                    let _ = self.consume_str(";");
                }
                "property" => {
                    let decl = self.parse_state_decl()?;
                    let default_val = decl.default.as_ref().and_then(|ch| {
                        if let Some(Op::PushConst(v)) = ch.ops.first() {
                            Some(v.clone())
                        } else {
                            None
                        }
                    });
                    properties.push(PortComponentProp {
                        name: decl.name,
                        ty: decl.ty,
                        required: decl.default.is_none(),
                        default: default_val,
                        doc: None,
                    });
                }
                "event" => {
                    let ev = self.parse_event_decl()?;
                    events.push(PortComponentEvent {
                        name: ev.name,
                        params: ev.params,
                        doc: None,
                    });
                }
                "slot" => {
                    saw_slot_decl = true;
                    let sname = self.parse_ident()?;
                    if sname == "default" {
                        allows_default_slot = true;
                    } else {
                        named_slots.push(sname);
                    }
                    let _ = self.consume_str(";");
                }
                other => {
                    return self.err(format!(
                        "unexpected item '{}' in port component {}",
                        other, name
                    ))
                }
            }
        }
        Ok(PortComponentDef {
            name,
            doc,
            properties,
            events,
            slots: PortComponentSlots {
                default: if saw_slot_decl { allows_default_slot } else { true },
                named: named_slots,
            },
        })
    }

    fn consume_word(&mut self, kw: &str) -> bool {
        self.skip_ws();
        let rest = &self.src[self.pos..];
        if let Some(after) = rest.strip_prefix(kw) {
            let boundary = after
                .chars()
                .next()
                .map(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(true);
            if boundary {
                for _ in 0..kw.len() {
                    self.advance();
                }
                return true;
            }
        }
        false
    }

    fn parse_use_decl(&mut self) -> Result<UseTree, CompileError> {
        let mut prefix = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("*") {
                let _ = self.consume_str(";");
                return Ok(UseTree::Glob(prefix));
            }
            if self.consume_str("{") {
                let mut names = Vec::new();
                loop {
                    self.skip_ws();
                    if self.consume_str("}") {
                        break;
                    }
                    let item = self.parse_ident()?;
                    self.skip_ws();
                    let alias = if self.consume_word("as") {
                        Some(self.parse_ident()?)
                    } else {
                        None
                    };
                    names.push((item, alias));
                    if !self.consume_str(",") {
                        self.expect_str("}")?;
                        break;
                    }
                }
                let _ = self.consume_str(";");
                return Ok(UseTree::Group(prefix, names));
            }
            let seg = self.parse_ident()?;
            prefix.push(seg);
            if !self.consume_str("::") {
                self.skip_ws();
                let alias = if self.consume_word("as") {
                    Some(self.parse_ident()?)
                } else {
                    None
                };
                let _ = self.consume_str(";");
                return Ok(UseTree::Single(prefix, alias));
            }
        }
    }

    fn parse_target_def(&mut self) -> Result<TargetDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("=")?;
        let predicate = self.parse_target_predicate()?;
        let _ = self.consume_str(";");
        Ok(TargetDef { name, predicate })
    }

    fn parse_target_predicate(&mut self) -> Result<TargetPredicate, CompileError> {
        let mut lhs = self.parse_target_and()?;
        while self.consume_str("||") {
            let rhs = self.parse_target_and()?;
            lhs = TargetPredicate::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_target_and(&mut self) -> Result<TargetPredicate, CompileError> {
        let mut lhs = self.parse_target_primary()?;
        while self.consume_str("&&") {
            let rhs = self.parse_target_primary()?;
            lhs = TargetPredicate::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_target_primary(&mut self) -> Result<TargetPredicate, CompileError> {
        self.skip_ws();
        if self.consume_str("!") {
            let inner = self.parse_target_primary()?;
            return Ok(TargetPredicate::Not(Box::new(inner)));
        }
        if self.consume_str("(") {
            let inner = self.parse_target_predicate()?;
            self.expect_str(")")?;
            return Ok(inner);
        }
        if self.consume_str("_") {
            return Ok(TargetPredicate::Any);
        }
        let ident = self.parse_ident()?;
        match ident.as_str() {
            "port" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Port(v))
            }
            "form" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Form(v))
            }
            "scheme" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Scheme(v))
            }
            "supports" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Supports(v))
            }
            "width" => {
                if self.consume_str("<") {
                    let n = self.parse_u32_px()?;
                    Ok(TargetPredicate::WidthLt(n))
                } else if self.consume_str(">=") {
                    let n = self.parse_u32_px()?;
                    Ok(TargetPredicate::WidthGte(n))
                } else {
                    self.err("expected '<' or '>=' after 'width'")
                }
            }
            other => Ok(TargetPredicate::Named(other.to_string())),
        }
    }

    fn parse_u32_px(&mut self) -> Result<u32, CompileError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.advance();
            } else {
                break;
            }
        }
        let num_str = &self.src[start..self.pos];
        let val: u32 = num_str.parse().map_err(|_| CompileError {
            message: format!("expected integer width, got '{}'", num_str),
            line: self.line,
            col: self.col,
        })?;
        // Optional "px" unit suffix
        if self.peek_str("px") {
            self.advance();
            self.advance();
        }
        Ok(val)
    }

    fn parse_schema(&mut self) -> Result<SchemaDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut fields = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let fname = self.parse_ident()?;
            self.expect_str(":")?;
            let ty = self.parse_type_expr()?;
            let _ = self.consume_str(",");
            let _ = self.consume_str(";");
            fields.push(FieldDef { name: fname, ty });
        }
        Ok(SchemaDef { name, fields })
    }

    fn parse_source(&mut self) -> Result<SourceDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut queries = Vec::new();
        let mut streams = Vec::new();
        let mut commands = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kind = self.parse_ident()?;
            match kind.as_str() {
                "query" | "stream" => {
                    let qname = self.parse_ident()?;
                    let params = self.parse_param_list()?;
                    self.expect_str(":")?;
                    let return_ty = self.parse_type_expr()?;
                    let _ = self.consume_str(";");
                    let def = QueryDef {
                        name: qname,
                        params,
                        return_ty,
                    };
                    if kind == "stream" {
                        streams.push(def);
                    } else {
                        queries.push(def);
                    }
                }
                "command" => {
                    let cname = self.parse_ident()?;
                    let params = self.parse_param_list()?;
                    let return_ty = if self.consume_str(":") {
                        self.parse_type_expr()?
                    } else {
                        "Unit".to_string()
                    };
                    let mut invalidates = Vec::new();
                    let save = (self.pos, self.line, self.col);
                    if let Ok(kw) = self.parse_ident() {
                        if kw == "invalidates" {
                            self.expect_str("[")?;
                            loop {
                                self.skip_ws();
                                if self.consume_str("]") {
                                    break;
                                }
                                invalidates.push(self.parse_ident()?);
                                if !self.consume_str(",") {
                                    self.expect_str("]")?;
                                    break;
                                }
                            }
                        } else {
                            self.pos = save.0;
                            self.line = save.1;
                            self.col = save.2;
                        }
                    } else {
                        self.pos = save.0;
                        self.line = save.1;
                        self.col = save.2;
                    }
                    let _ = self.consume_str(";");
                    commands.push(CommandDef {
                        name: cname,
                        params,
                        return_ty,
                        invalidates,
                    });
                }
                other => return self.err(format!("unexpected item '{}' in source", other)),
            }
        }
        Ok(SourceDef {
            name,
            queries,
            streams,
            commands,
        })
    }

    fn parse_param_list(&mut self) -> Result<Vec<ParamDef>, CompileError> {
        self.expect_str("(")?;
        let mut params = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            let name = self.parse_ident()?;
            self.expect_str(":")?;
            let ty = self.parse_type_expr()?;
            let default = if self.consume_str("=") {
                Some(self.parse_literal_value()?)
            } else {
                None
            };
            params.push(ParamDef { name, ty, default });
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(params)
    }

    fn parse_component(&mut self) -> Result<ComponentDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut properties = Vec::new();
        let mut states = Vec::new();
        let mut derived = Vec::new();
        let mut events = Vec::new();
        let mut functions = Vec::new();
        let mut styles = Vec::new();
        let mut render = Vec::new();

        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "property" => {
                    let decl = self.parse_state_decl()?;
                    properties.push(decl);
                }
                "state" => {
                    let decl = self.parse_state_decl()?;
                    states.push(decl);
                }
                "signal" => {
                    let (decl, is_derived) = self.parse_signal_decl()?;
                    if is_derived {
                        derived.push(decl);
                    } else {
                        states.push(decl);
                    }
                }
                "event" => {
                    events.push(self.parse_event_decl()?);
                }
                "style" => {
                    let style = self.parse_style(&name)?;
                    styles.push(style);
                }
                "fun" => {
                    let save = (self.pos, self.line, self.col);
                    let fname = self.parse_ident()?;
                    if fname == "render" {
                        if self.consume_str("(") {
                            self.expect_str(")")?;
                        }
                        self.expect_str("{")?;
                        render = self.parse_ui_nodes_until("}")?;
                        self.expect_str("}")?;
                    } else {
                        self.pos = save.0;
                        self.line = save.1;
                        self.col = save.2;
                        functions.push(self.parse_fun_def()?);
                    }
                }
                other => return self.err(format!("unexpected member '{}' in component {}", other, name)),
            }
        }

        Ok(ComponentDef {
            name,
            properties,
            states,
            derived,
            events,
            functions,
            styles,
            render,
        })
    }

    /// Parses `signal name [: Type] = init_expr` (writable signal) or
    /// `signal name [: Type] => reactive_expr` (derived reactive signal).
    fn parse_signal_decl(&mut self) -> Result<(StateDecl, bool), CompileError> {
        let name = self.parse_ident()?;
        let ty = if self.consume_str(":") {
            self.parse_type_expr()?
        } else {
            "Any".to_string()
        };
        let is_derived = if self.consume_str("=>") {
            true
        } else if self.consume_str("=") {
            false
        } else {
            return self.err(format!(
                "expected '=' (writable signal) or '=>' (derived signal) in signal '{}'",
                name
            ));
        };
        let expr = self.parse_expr_chunk()?;
        let _ = self.consume_str(";");
        Ok((
            StateDecl {
                name,
                ty,
                default: Some(expr),
            },
            is_derived,
        ))
    }

    fn parse_state_decl(&mut self) -> Result<StateDecl, CompileError> {
        let name = self.parse_ident()?;
        let ty = if self.consume_str(":") {
            self.parse_type_expr()?
        } else {
            "Any".to_string()
        };
        let default = if self.consume_str("=") {
            Some(self.parse_expr_chunk()?)
        } else {
            None
        };
        let _ = self.consume_str(";");
        Ok(StateDecl { name, ty, default })
    }

    fn parse_style(&mut self, comp_name: &str) -> Result<StyleDef, CompileError> {
        let name = self.parse_ident()?;
        let params = if self.peek_ws_char() == Some('(') {
            self.parse_param_list()?
        } else {
            Vec::new()
        };
        self.expect_str("{")?;

        let class_name = format!("y-{}-{}", comp_name, name);
        let mut props = Vec::new();
        let mut rules = Vec::new();
        let mut state_rules = Vec::new();

        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            // Support `when target { ... }` AND `when state { hover => { ... } }` inside style blocks!
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "when" {
                    let subject = self.parse_ident()?;
                    if subject == "target" {
                        self.expect_str("{")?;
                        loop {
                            self.skip_ws();
                            if self.consume_str("}") {
                                break;
                            }
                            let predicate = self.parse_target_predicate()?;
                            self.expect_str("=>")?;
                            self.expect_str("{")?;
                            let rule_props = self.parse_style_props_until_brace()?;
                            rules.push(StyleRule {
                                predicate,
                                props: rule_props,
                            });
                        }
                        continue;
                    } else if subject == "state" {
                        self.expect_str("{")?;
                        loop {
                            self.skip_ws();
                            if self.consume_str("}") {
                                break;
                            }
                            let st_name = self.parse_ident()?;
                            self.expect_str("=>")?;
                            self.expect_str("{")?;
                            let rule_props = self.parse_style_props_until_brace()?;
                            state_rules.push(StateStyleRule {
                                state: st_name,
                                props: rule_props,
                            });
                        }
                        continue;
                    } else {
                        return self.err(format!(
                            "expected 'when target' or 'when state' in style block, got 'when {}'",
                            subject
                        ));
                    }
                }
            }
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;

            if let Some(prop) = self.parse_single_style_prop()? {
                props.push(prop);
            } else {
                break;
            }
        }

        Ok(StyleDef {
            name,
            class_name,
            params,
            props,
            rules,
            state_rules,
        })
    }

    fn parse_style_props_until_brace(&mut self) -> Result<Vec<StyleProp>, CompileError> {
        let mut props = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            if let Some(prop) = self.parse_single_style_prop()? {
                props.push(prop);
            } else {
                break;
            }
        }
        Ok(props)
    }

    fn parse_single_style_prop(&mut self) -> Result<Option<StyleProp>, CompileError> {
        self.skip_ws();
        let prop_start = self.pos;
        while let Some(c) = self.peek() {
            if c == ':' || c == '}' {
                break;
            }
            self.advance();
        }
        let prop = self.src[prop_start..self.pos].trim().to_string();
        if prop.is_empty() {
            return Ok(None);
        }
        self.expect_str(":")?;
        self.skip_ws();

        let val_start = self.pos;
        let mut brace_depth = 0usize;
        while let Some(c) = self.peek() {
            if c == '{' {
                brace_depth += 1;
            } else if c == '}' {
                if brace_depth == 0 {
                    break;
                }
                brace_depth -= 1;
            } else if c == ';' && brace_depth == 0 {
                break;
            }
            self.advance();
        }
        let raw_val = self.src[val_start..self.pos].trim().to_string();
        let _ = self.consume_str(";");

        let value = if raw_val.contains("#{") {
            StyleValue::Dynamic(self.compile_interpolated_string(&raw_val)?)
        } else {
            StyleValue::Static(raw_val)
        };
        Ok(Some(StyleProp { name: prop, value }))
    }

    fn peek_ws_char(&self) -> Option<char> {
        let mut idx = self.pos;
        while idx < self.bytes.len() {
            let c = self.src[idx..].chars().next()?;
            if c.is_whitespace() {
                idx += c.len_utf8();
            } else {
                return Some(c);
            }
        }
        None
    }

    // ---- UI Template Parsing ----

    fn parse_ui_nodes_until(&mut self, stop: &str) -> Result<Vec<UiNode>, CompileError> {
        let mut nodes = Vec::new();
        loop {
            self.skip_ws();
            if self.is_eof() || self.peek_str(stop) {
                break;
            }
            nodes.push(self.parse_ui_node()?);
        }
        Ok(nodes)
    }

    fn parse_ui_node(&mut self) -> Result<UiNode, CompileError> {
        self.skip_ws();
        if self.peek_str("<") {
            self.parse_element()
        } else if self.peek_str("{") {
            self.parse_brace_ui()
        } else if self.peek_str("\"") {
            let chunk = self.parse_string_expr_chunk()?;
            if chunk.ops.len() == 1 {
                if let Op::PushConst(Value::String(s)) = &chunk.ops[0] {
                    return Ok(UiNode::TextStatic(s.clone()));
                }
            }
            Ok(UiNode::TextExpr(chunk))
        } else {
            // Bare text until <, {, or }
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == '<' || c == '{' || c == '}' {
                    break;
                }
                self.advance();
            }
            let text = self.src[start..self.pos].trim().to_string();
            if text.is_empty() {
                self.err("unexpected token in UI template")
            } else {
                Ok(UiNode::TextStatic(text))
            }
        }
    }

    fn parse_element(&mut self) -> Result<UiNode, CompileError> {
        self.expect_str("<")?;
        let mut tag = self.parse_ident()?;
        let mut style_ref = None;
        let mut extra_styles = Vec::new();

        // Disambiguate `<components::Hero />` (qualified component path) from `<Column::hero::wide>` (multi-style refs).
        while self.peek_str("::") {
            self.advance();
            self.advance();
            let next_seg = self.parse_ident()?;
            let is_ns_segment = style_ref.is_none()
                && tag
                    .chars()
                    .next()
                    .map(|c| c.is_lowercase())
                    .unwrap_or(false)
                && (next_seg
                    .chars()
                    .next()
                    .map(|c| c.is_uppercase())
                    .unwrap_or(false)
                    || self.peek_str("::"));

            if is_ns_segment {
                tag = format!("{}::{}", tag, next_seg);
            } else {
                let mut args = Vec::new();
                if self.peek_str("(") {
                    self.advance();
                    loop {
                        self.skip_ws();
                        if self.consume_str(")") {
                            break;
                        }
                        args.push(self.parse_expr_chunk()?);
                        if !self.consume_str(",") {
                            self.expect_str(")")?;
                            break;
                        }
                    }
                }
                let sref = StyleRef {
                    name: next_seg,
                    args,
                };
                if style_ref.is_none() {
                    style_ref = Some(sref);
                } else {
                    extra_styles.push(sref);
                }
            }
        }

        // Unified ambient host listeners: `<Host onShortcut("mod+k")={...} onWindowFocus={...} />`
        if tag == "Host" {
            let mut host_events = Vec::new();
            loop {
                self.skip_ws();
                if self.consume_str("/>") {
                    break;
                }
                let attr_name = self.parse_ident()?;
                if !(attr_name.starts_with("on")
                    && attr_name.len() > 2
                    && attr_name.chars().nth(2).unwrap().is_uppercase())
                {
                    return self.err(format!(
                        "<Host /> only accepts on<Event> bindings, got '{}'",
                        attr_name
                    ));
                }
                let kind = attr_name[2..].to_lowercase();
                let spec = if self.consume_str("(") {
                    let s = self.parse_raw_string()?;
                    self.expect_str(")")?;
                    Some(s)
                } else {
                    None
                };
                self.expect_str("=")?;
                self.expect_str("{")?;
                let (params, handler) = self.parse_event_handler()?;
                self.expect_str("}")?;
                host_events.push(HostEventBinding {
                    kind,
                    spec,
                    params,
                    handler,
                });
            }
            return Ok(UiNode::HostListener {
                events: host_events,
            });
        }

        let mut attrs = Vec::new();
        let mut events = Vec::new();
        let mut props = Vec::new();
        let last_seg = tag.rsplit("::").next().unwrap_or(&tag);
        let is_slot_fill = tag == "Slot";
        let is_component = !is_slot_fill
            && last_seg
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            && !is_portable_primitive(&tag);

        loop {
            self.skip_ws();
            if self.peek_str("/>") || self.peek_str(">") {
                break;
            }
            let attr_name = self.parse_ident()?;
            self.expect_str("=")?;
            self.skip_ws();

            if attr_name.starts_with("on")
                && attr_name.len() > 2
                && attr_name.chars().nth(2).unwrap().is_uppercase()
            {
                let event = attr_name[2..].to_lowercase();
                self.expect_str("{")?;
                let (params, handler) = self.parse_event_handler()?;
                self.expect_str("}")?;
                events.push(EventBinding {
                    event,
                    params,
                    handler,
                });
            } else {
                let value = if self.peek_str("\"") {
                    self.parse_string_expr_chunk()?
                } else if self.consume_str("{") {
                    let chunk = self.parse_expr_chunk()?;
                    self.expect_str("}")?;
                    chunk
                } else {
                    return self.err(format!(
                        "expected string or {{expr}} for attribute '{}'",
                        attr_name
                    ));
                };
                if is_component {
                    props.push((attr_name, value));
                } else {
                    attrs.push(AttrBinding {
                        name: attr_name,
                        value,
                    });
                }
            }
        }

        let extract_slot_name = |attrs: &[AttrBinding]| -> Option<String> {
            attrs.iter().find(|a| a.name == "name").and_then(|a| {
                if let Some(Op::PushConst(Value::String(s))) = a.value.ops.first() {
                    Some(s.clone())
                } else {
                    None
                }
            })
        };

        if self.consume_str("/>") {
            if tag == "slot" {
                return Ok(UiNode::Slot {
                    name: extract_slot_name(&attrs),
                });
            }
            if is_slot_fill {
                let sname = extract_slot_name(&attrs)
                    .ok_or_else(|| CompileError {
                        message: "<Slot> requires a string name attribute".into(),
                        line: self.line,
                        col: self.col,
                    })?;
                return Ok(UiNode::SlotFill {
                    name: sname,
                    children: Vec::new(),
                });
            }
            if is_component {
                return Ok(UiNode::ComponentRef {
                    name: tag,
                    style_ref,
                    extra_styles,
                    props,
                    events,
                    children: Vec::new(),
                });
            }
            return Ok(UiNode::Element {
                tag,
                style_ref,
                extra_styles,
                attrs,
                events,
                children: Vec::new(),
            });
        }

        self.expect_str(">")?;
        let close_tag = format!("</{}", tag);
        let children = self.parse_ui_nodes_until(&close_tag)?;
        self.expect_str(&close_tag)?;
        self.expect_str(">")?;

        if tag == "slot" {
            Ok(UiNode::Slot {
                name: extract_slot_name(&attrs),
            })
        } else if is_slot_fill {
            let sname = extract_slot_name(&attrs)
                .ok_or_else(|| CompileError {
                    message: "<Slot> requires a string name attribute".into(),
                    line: self.line,
                    col: self.col,
                })?;
            Ok(UiNode::SlotFill {
                name: sname,
                children,
            })
        } else if is_component {
            Ok(UiNode::ComponentRef {
                name: tag,
                style_ref,
                extra_styles,
                props,
                events,
                children,
            })
        } else {
            Ok(UiNode::Element {
                tag,
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
            })
        }
    }

    fn parse_event_handler(&mut self) -> Result<(Vec<String>, Chunk), CompileError> {
        self.skip_ws();
        // Check for multi-arg arrow lambda `(a, b, ...) => body`
        let save = (self.pos, self.line, self.col);
        if self.consume_str("(") {
            let mut params = Vec::new();
            let mut ok = true;
            loop {
                self.skip_ws();
                if self.consume_str(")") {
                    break;
                }
                match self.parse_ident() {
                    Ok(p) => params.push(p),
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
                if !self.consume_str(",") {
                    if !self.consume_str(")") {
                        ok = false;
                    }
                    break;
                }
            }
            if ok && self.consume_str("=>") {
                let chunk = if self.consume_str("{") {
                    let c = self.parse_block_chunk()?;
                    self.expect_str("}")?;
                    c
                } else {
                    self.parse_block_chunk()?
                };
                return Ok((params, chunk));
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;

        // Check for single-arg arrow lambda `v => body`
        if let Ok(ident) = self.parse_ident() {
            if self.consume_str("=>") {
                let chunk = if self.consume_str("{") {
                    let c = self.parse_block_chunk()?;
                    self.expect_str("}")?;
                    c
                } else {
                    self.parse_block_chunk()?
                };
                return Ok((vec![ident], chunk));
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        let chunk = self.parse_block_chunk()?;
        Ok((Vec::new(), chunk))
    }

    /// Parses one or more statements separated by `;` (for pure `fun` bodies and multi-statement event handlers).
    fn parse_block_chunk(&mut self) -> Result<Chunk, CompileError> {
        let mut combined = Chunk::default();
        let mut stmt_count = 0usize;
        loop {
            self.skip_ws();
            if self.is_eof() || self.peek_str("}") {
                break;
            }
            if stmt_count > 0 {
                // Pop previous statement's unused value (unless it was StoreState/StoreStateIndex/StoreStoreSignal/StoreLocal/EmitEvent)
                if !matches!(
                    combined.ops.last(),
                    Some(Op::StoreState(_))
                        | Some(Op::StoreStateIndex(_))
                        | Some(Op::StoreStoreSignal { .. })
                        | Some(Op::StoreStoreSignalIndex { .. })
                        | Some(Op::StoreLocal(_))
                        | Some(Op::EmitEvent { .. })
                ) {
                    combined.ops.push(Op::Pop);
                }
            }
            let mut stmt = self.parse_single_statement()?;
            let offset = combined.ops.len();
            for op in &mut stmt.ops {
                match op {
                    Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                    _ => {}
                }
            }
            combined.ops.append(&mut stmt.ops);
            stmt_count += 1;
            let _ = self.consume_str(";");
        }
        Ok(combined)
    }

    fn parse_single_statement(&mut self) -> Result<Chunk, CompileError> {
        self.skip_ws();
        let save = (self.pos, self.line, self.col);
        if let Ok(kw) = self.parse_ident() {
            if kw == "let" {
                let var_name = self.parse_ident()?;
                self.expect_str("=")?;
                let mut chunk = self.parse_expr_chunk()?;
                chunk.ops.push(Op::StoreLocal(var_name));
                return Ok(chunk);
            }
            if kw == "if" {
                let mut chunk = Chunk::default();
                self.compile_if_expr(&mut chunk)?;
                return Ok(chunk);
            }
            if kw == "when" {
                let mut chunk = Chunk::default();
                self.compile_when_expr(&mut chunk)?;
                return Ok(chunk);
            }
            if kw == "emit" {
                let ev_name = self.parse_ident()?;
                let mut chunk = Chunk::default();
                let mut arg_count = 0usize;
                if self.consume_str("(") {
                    loop {
                        self.skip_ws();
                        if self.consume_str(")") {
                            break;
                        }
                        let mut arg = self.parse_expr_chunk()?;
                        let offset = chunk.ops.len();
                        for op in &mut arg.ops {
                            match op {
                                Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                _ => {}
                            }
                        }
                        chunk.ops.append(&mut arg.ops);
                        arg_count += 1;
                        if !self.consume_str(",") {
                            self.expect_str(")")?;
                            break;
                        }
                    }
                }
                chunk.ops.push(Op::EmitEvent {
                    event: ev_name.to_lowercase(),
                    arg_count,
                });
                return Ok(chunk);
            }
            self.skip_ws();
            // Store signal assignment: `Store.field = expr` or `Store.field[key] = expr`
            if kw.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) && self.peek_str(".") {
                let save_st = (self.pos, self.line, self.col);
                self.advance();
                if let Ok(field) = self.parse_ident() {
                    self.skip_ws();
                    if self.peek_str("[") {
                        let save_idx = (self.pos, self.line, self.col);
                        self.advance();
                        if let Ok(mut key_chunk) = self.parse_expr_chunk() {
                            if self.consume_str("]") {
                                self.skip_ws();
                                if self.peek_str("=") && !self.peek_str("==") && !self.peek_str("=>")
                                {
                                    self.advance();
                                    let mut val_chunk = self.parse_expr_chunk()?;
                                    let offset = key_chunk.ops.len();
                                    for op in &mut val_chunk.ops {
                                        match op {
                                            Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                            _ => {}
                                        }
                                    }
                                    key_chunk.ops.append(&mut val_chunk.ops);
                                    key_chunk.ops.push(Op::StoreStoreSignalIndex {
                                        store: kw,
                                        field,
                                    });
                                    return Ok(key_chunk);
                                }
                            }
                        }
                        self.pos = save_idx.0;
                        self.line = save_idx.1;
                        self.col = save_idx.2;
                    }
                    if self.peek_str("=") && !self.peek_str("==") && !self.peek_str("=>") {
                        self.advance();
                        let mut chunk = self.parse_expr_chunk()?;
                        chunk.ops.push(Op::StoreStoreSignal { store: kw, field });
                        return Ok(chunk);
                    }
                }
                self.pos = save_st.0;
                self.line = save_st.1;
                self.col = save_st.2;
            }
            if self.peek_str("[") {
                let save_idx = (self.pos, self.line, self.col);
                self.advance();
                if let Ok(mut key_chunk) = self.parse_expr_chunk() {
                    if self.consume_str("]") {
                        self.skip_ws();
                        if self.peek_str("=") && !self.peek_str("==") && !self.peek_str("=>") {
                            self.advance();
                            let mut val_chunk = self.parse_expr_chunk()?;
                            let offset = key_chunk.ops.len();
                            for op in &mut val_chunk.ops {
                                match op {
                                    Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                    _ => {}
                                }
                            }
                            key_chunk.ops.append(&mut val_chunk.ops);
                            key_chunk.ops.push(Op::StoreStateIndex(kw));
                            return Ok(key_chunk);
                        }
                    }
                }
                self.pos = save_idx.0;
                self.line = save_idx.1;
                self.col = save_idx.2;
            }
            if self.peek_str("=") && !self.peek_str("==") && !self.peek_str("=>") {
                self.advance();
                let mut chunk = self.parse_expr_chunk()?;
                chunk.ops.push(Op::StoreState(kw));
                return Ok(chunk);
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        self.parse_expr_chunk()
    }

    fn append_chunk(dst: &mut Chunk, mut src: Chunk) {
        let offset = dst.ops.len();
        for op in &mut src.ops {
            match op {
                Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                _ => {}
            }
        }
        dst.ops.append(&mut src.ops);
    }

    /// Compiles `if cond { block } [else if ... | else { block }]` into a balanced value-producing expression/statement.
    fn compile_if_expr(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        let cond = self.parse_expr_chunk()?;
        Self::append_chunk(chunk, cond);
        let jmp_false = chunk.ops.len();
        chunk.ops.push(Op::JumpIfFalse(0));

        self.expect_str("{")?;
        let then_blk = self.parse_block_chunk()?;
        self.expect_str("}")?;
        if then_blk.ops.is_empty() {
            chunk.ops.push(Op::PushConst(Value::Null));
        } else {
            let needs_null = matches!(
                then_blk.ops.last(),
                Some(Op::StoreLocal(_)) | Some(Op::EmitEvent { .. })
            );
            Self::append_chunk(chunk, then_blk);
            if needs_null {
                chunk.ops.push(Op::PushConst(Value::Null));
            }
        }

        let jmp_end = chunk.ops.len();
        chunk.ops.push(Op::Jump(0));
        let else_start = chunk.ops.len();
        chunk.ops[jmp_false] = Op::JumpIfFalse(else_start);

        let save_else = (self.pos, self.line, self.col);
        if let Ok(kw) = self.parse_ident() {
            if kw == "else" {
                let save_if = (self.pos, self.line, self.col);
                if let Ok(next_kw) = self.parse_ident() {
                    if next_kw == "if" {
                        self.compile_if_expr(chunk)?;
                        let end = chunk.ops.len();
                        chunk.ops[jmp_end] = Op::Jump(end);
                        return Ok(());
                    }
                }
                self.pos = save_if.0;
                self.line = save_if.1;
                self.col = save_if.2;
                self.expect_str("{")?;
                let else_blk = self.parse_block_chunk()?;
                self.expect_str("}")?;
                if else_blk.ops.is_empty() {
                    chunk.ops.push(Op::PushConst(Value::Null));
                } else {
                    let needs_null = matches!(
                        else_blk.ops.last(),
                        Some(Op::StoreLocal(_)) | Some(Op::EmitEvent { .. })
                    );
                    Self::append_chunk(chunk, else_blk);
                    if needs_null {
                        chunk.ops.push(Op::PushConst(Value::Null));
                    }
                }
                let end = chunk.ops.len();
                chunk.ops[jmp_end] = Op::Jump(end);
                return Ok(());
            }
        }
        self.pos = save_else.0;
        self.line = save_else.1;
        self.col = save_else.2;
        chunk.ops.push(Op::PushConst(Value::Null));
        let end = chunk.ops.len();
        chunk.ops[jmp_end] = Op::Jump(end);
        Ok(())
    }

    /// Compiles `when expr { pat => expr_or_block ... }` inside pure `fun`s or event handlers.
    fn compile_when_expr(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        let subj = self.parse_expr_chunk()?;
        let tmp_name = format!("__when_{}", self.pos);
        Self::append_chunk(chunk, subj);
        chunk.ops.push(Op::StoreLocal(tmp_name.clone()));

        self.expect_str("{")?;
        let mut end_jumps = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let pat = self.parse_value_pattern()?;
            self.expect_str("=>")?;
            let body = if self.consume_str("{") {
                let c = self.parse_block_chunk()?;
                self.expect_str("}")?;
                c
            } else {
                self.parse_single_statement()?
            };
            let _ = self.consume_str(",");
            let _ = self.consume_str(";");

            match pat {
                ValuePattern::Wildcard => {
                    if body.ops.is_empty() {
                        chunk.ops.push(Op::PushConst(Value::Null));
                    } else {
                        Self::append_chunk(chunk, body);
                    }
                    end_jumps.push(chunk.ops.len());
                    chunk.ops.push(Op::Jump(0));
                }
                ValuePattern::Literal(lit) => {
                    chunk.ops.push(Op::LoadVar(tmp_name.clone()));
                    chunk.ops.push(Op::PushConst(lit));
                    chunk.ops.push(Op::Eq);
                    let jmp_next = chunk.ops.len();
                    chunk.ops.push(Op::JumpIfFalse(0));
                    if body.ops.is_empty() {
                        chunk.ops.push(Op::PushConst(Value::Null));
                    } else {
                        Self::append_chunk(chunk, body);
                    }
                    end_jumps.push(chunk.ops.len());
                    chunk.ops.push(Op::Jump(0));
                    let next_ip = chunk.ops.len();
                    chunk.ops[jmp_next] = Op::JumpIfFalse(next_ip);
                }
                ValuePattern::Variant { name, binding } => {
                    // Matches either enum/string `tmp == name` OR Signal `tmp.state == name`
                    chunk.ops.push(Op::LoadVar(tmp_name.clone()));
                    chunk.ops.push(Op::PushConst(Value::String(name.clone())));
                    chunk.ops.push(Op::Eq);
                    chunk.ops.push(Op::LoadVar(tmp_name.clone()));
                    chunk.ops.push(Op::GetField("state".into()));
                    chunk.ops.push(Op::PushConst(Value::String(name.clone())));
                    chunk.ops.push(Op::Eq);
                    chunk.ops.push(Op::Or);
                    let jmp_next = chunk.ops.len();
                    chunk.ops.push(Op::JumpIfFalse(0));
                    if let Some(var) = binding {
                        chunk.ops.push(Op::LoadVar(tmp_name.clone()));
                        if name == "Failed" {
                            chunk.ops.push(Op::GetField("error".into()));
                        } else {
                            chunk.ops.push(Op::GetField("value".into()));
                        }
                        chunk.ops.push(Op::StoreLocal(var));
                    }
                    if body.ops.is_empty() {
                        chunk.ops.push(Op::PushConst(Value::Null));
                    } else {
                        Self::append_chunk(chunk, body);
                    }
                    end_jumps.push(chunk.ops.len());
                    chunk.ops.push(Op::Jump(0));
                    let next_ip = chunk.ops.len();
                    chunk.ops[jmp_next] = Op::JumpIfFalse(next_ip);
                }
            }
        }
        // Fallback null if no arm matched
        chunk.ops.push(Op::PushConst(Value::Null));
        let end = chunk.ops.len();
        for j in end_jumps {
            chunk.ops[j] = Op::Jump(end);
        }
        Ok(())
    }

    fn parse_brace_ui(&mut self) -> Result<UiNode, CompileError> {
        self.expect_str("{")?;
        self.skip_ws();

        // Lookahead for keywords: when, for, if, let
        let save = (self.pos, self.line, self.col);
        if let Ok(kw) = self.parse_ident() {
            match kw.as_str() {
                "when" => {
                    let node = self.parse_when()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                "for" => {
                    let node = self.parse_for()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                "if" => {
                    let node = self.parse_if_ui()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                "let" => {
                    let mut bindings = Vec::new();
                    let name = self.parse_ident()?;
                    self.expect_str("=")?;
                    let value = self.parse_expr_chunk()?;
                    let _ = self.consume_str(";");
                    bindings.push((name, value));
                    loop {
                        let save_next = (self.pos, self.line, self.col);
                        if let Ok(next_kw) = self.parse_ident() {
                            if next_kw == "let" {
                                let n = self.parse_ident()?;
                                self.expect_str("=")?;
                                let v = self.parse_expr_chunk()?;
                                let _ = self.consume_str(";");
                                bindings.push((n, v));
                                continue;
                            }
                        }
                        self.pos = save_next.0;
                        self.line = save_next.1;
                        self.col = save_next.2;
                        break;
                    }
                    let mut body = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
                    for (bname, bval) in bindings.into_iter().rev() {
                        body = vec![UiNode::Let {
                            name: bname,
                            value: bval,
                            body,
                        }];
                    }
                    return Ok(body.into_iter().next().unwrap());
                }
                _ => {}
            }
        }

        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        let chunk = self.parse_expr_chunk()?;
        self.expect_str("}")?;
        Ok(UiNode::TextExpr(chunk))
    }

    fn parse_when(&mut self) -> Result<UiNode, CompileError> {
        let save_all = (self.pos, self.line, self.col);
        if let Ok(first) = self.parse_ident() {
            if first == "target" {
                self.expect_str("{")?;
                let mut arms = Vec::new();
                loop {
                    self.skip_ws();
                    if self.consume_str("}") {
                        break;
                    }
                    let pred = self.parse_target_predicate()?;
                    self.expect_str("=>")?;
                    let body = self.parse_when_arm_body()?;
                    arms.push((pred, body));
                }
                return Ok(UiNode::WhenTarget { arms });
            }
        }

        // Unified `when expr { Pattern => <Node> | { <Node>... } ... }`
        // Covers queries/streams (`when Source.query(...)`), command signals (`when gc`),
        // derived signals (`when cpu`), store signals, enums, and primitive values!
        self.pos = save_all.0;
        self.line = save_all.1;
        self.col = save_all.2;
        let expr = self.parse_expr_chunk()?;
        self.expect_str("{")?;
        let mut arms = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let pat = self.parse_value_pattern()?;
            self.expect_str("=>")?;
            let body = self.parse_when_arm_body()?;
            arms.push((pat, body));
        }
        Ok(UiNode::WhenValue { expr, arms })
    }

    /// Parses either a single UI node or a multi-node fragment block `{ <A/> <B/> }` in a `when` arm.
    fn parse_when_arm_body(&mut self) -> Result<Vec<UiNode>, CompileError> {
        self.skip_ws();
        if self.peek_str("{") {
            let save = (self.pos, self.line, self.col);
            self.advance();
            self.skip_ws();
            let is_block = matches!(self.peek(), Some('<') | Some('"') | Some('}'));
            if is_block {
                let nodes = self.parse_ui_nodes_until("}")?;
                self.expect_str("}")?;
                return Ok(nodes);
            }
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;
        }
        Ok(vec![self.parse_ui_node()?])
    }

    fn parse_value_pattern(&mut self) -> Result<ValuePattern, CompileError> {
        self.skip_ws();
        if self.consume_str("_") {
            return Ok(ValuePattern::Wildcard);
        }
        if self.peek_str("\"") {
            return Ok(ValuePattern::Literal(Value::String(self.parse_raw_string()?)));
        }
        if let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '-' {
                return Ok(ValuePattern::Literal(self.parse_number_literal()?));
            }
        }
        let ident = self.parse_ident()?;
        match ident.as_str() {
            "true" => Ok(ValuePattern::Literal(Value::Bool(true))),
            "false" => Ok(ValuePattern::Literal(Value::Bool(false))),
            "null" => Ok(ValuePattern::Literal(Value::Null)),
            _ => {
                let binding = if self.consume_str("(") {
                    let v = self.parse_ident()?;
                    self.expect_str(")")?;
                    Some(v)
                } else {
                    None
                };
                Ok(ValuePattern::Variant {
                    name: ident,
                    binding,
                })
            }
        }
    }

    fn parse_stream_combinators(&mut self) -> Result<Vec<StreamOp>, CompileError> {
        let mut ops = Vec::new();
        while self.peek_ws_char() == Some('.') {
            let save = (self.pos, self.line, self.col);
            self.consume_str(".");
            let method = match self.parse_ident() {
                Ok(m) => m,
                Err(_) => {
                    self.pos = save.0;
                    self.line = save.1;
                    self.col = save.2;
                    break;
                }
            };
            let is_stream_op = matches!(
                method.as_str(),
                "latest" | "collect" | "window" | "keyed" | "fold"
            );
            if !is_stream_op || self.peek_ws_char() != Some('(') {
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                break;
            }
            self.expect_str("(")?;
            match method.as_str() {
                "latest" => {
                    self.expect_str(")")?;
                    ops.push(StreamOp::Latest);
                }
                "collect" => {
                    self.expect_str(")")?;
                    ops.push(StreamOp::Collect);
                }
                "window" => {
                    let n = self.parse_u32_px()? as usize;
                    self.expect_str(")")?;
                    ops.push(StreamOp::Window(n.max(1)));
                }
                "keyed" => {
                    let key_field = self.parse_raw_string()?;
                    self.expect_str(")")?;
                    ops.push(StreamOp::Keyed(key_field));
                }
                "fold" => {
                    let init = self.parse_expr_chunk()?;
                    self.expect_str(",")?;
                    self.expect_str("(")?;
                    let acc_var = self.parse_ident()?;
                    self.expect_str(",")?;
                    let item_var = self.parse_ident()?;
                    self.expect_str(")")?;
                    self.expect_str("=>")?;
                    let reducer = self.parse_expr_chunk()?;
                    self.expect_str(")")?;
                    ops.push(StreamOp::Fold {
                        init,
                        acc_var,
                        item_var,
                        reducer,
                    });
                }
                _ => unreachable!(),
            }
        }
        Ok(ops)
    }

    fn parse_for(&mut self) -> Result<UiNode, CompileError> {
        let item_var = self.parse_ident()?;
        let kw = self.parse_ident()?;
        if kw != "of" && kw != "in" {
            return self.err(format!("expected 'of' or 'in' in for loop, got '{}'", kw));
        }
        let list_expr = self.parse_expr_chunk()?;
        let key_expr = {
            let save = (self.pos, self.line, self.col);
            if let Ok(k) = self.parse_ident() {
                if k == "key" {
                    Some(self.parse_expr_chunk()?)
                } else {
                    self.pos = save.0;
                    self.line = save.1;
                    self.col = save.2;
                    None
                }
            } else {
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                None
            }
        };
        self.expect_str("{")?;
        let body = self.parse_ui_nodes_until("}")?;
        self.expect_str("}")?;
        Ok(UiNode::For {
            item_var,
            list_expr,
            key_expr,
            body,
        })
    }

    fn parse_if_ui(&mut self) -> Result<UiNode, CompileError> {
        let cond = self.parse_expr_chunk()?;
        self.expect_str("{")?;
        let then_branch = self.parse_ui_nodes_until("}")?;
        self.expect_str("}")?;
        let else_branch = {
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "else" {
                    self.expect_str("{")?;
                    let nodes = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
                    nodes
                } else {
                    self.pos = save.0;
                    self.line = save.1;
                    self.col = save.2;
                    Vec::new()
                }
            } else {
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                Vec::new()
            }
        };
        Ok(UiNode::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    fn parse_named_args(&mut self) -> Result<Vec<(String, Chunk)>, CompileError> {
        self.expect_str("(")?;
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            let name = self.parse_ident()?;
            self.expect_str(":")?;
            let val = self.parse_expr_chunk()?;
            args.push((name, val));
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(args)
    }

    // ---- Expression Compiler ----

    fn parse_expr_chunk(&mut self) -> Result<Chunk, CompileError> {
        let mut chunk = Chunk::default();
        self.compile_ternary(&mut chunk)?;
        Ok(chunk)
    }

    fn compile_ternary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_or(chunk)?;
        if self.consume_str("?") {
            let jmp_false_idx = chunk.ops.len();
            chunk.ops.push(Op::JumpIfFalse(0));
            self.compile_or(chunk)?;
            self.expect_str(":")?;
            let jmp_end_idx = chunk.ops.len();
            chunk.ops.push(Op::Jump(0));
            let else_start = chunk.ops.len();
            self.compile_ternary(chunk)?;
            let end = chunk.ops.len();
            chunk.ops[jmp_false_idx] = Op::JumpIfFalse(else_start);
            chunk.ops[jmp_end_idx] = Op::Jump(end);
        }
        Ok(())
    }

    fn compile_or(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_and(chunk)?;
        while self.consume_str("||") {
            self.compile_and(chunk)?;
            chunk.ops.push(Op::Or);
        }
        Ok(())
    }

    fn compile_and(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_eq(chunk)?;
        while self.consume_str("&&") {
            self.compile_eq(chunk)?;
            chunk.ops.push(Op::And);
        }
        Ok(())
    }

    fn compile_eq(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_cmp(chunk)?;
        loop {
            if self.consume_str("==") {
                self.compile_cmp(chunk)?;
                chunk.ops.push(Op::Eq);
            } else if self.consume_str("!=") {
                self.compile_cmp(chunk)?;
                chunk.ops.push(Op::Neq);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_cmp(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_add(chunk)?;
        loop {
            if self.consume_str("<=") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Lte);
            } else if self.consume_str(">=") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Gte);
            } else if self.consume_str("<") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Lt);
            } else if self.consume_str(">") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Gt);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_add(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_mul(chunk)?;
        loop {
            if self.consume_str("+") {
                self.compile_mul(chunk)?;
                chunk.ops.push(Op::Add);
            } else if self.consume_str("-") {
                self.compile_mul(chunk)?;
                chunk.ops.push(Op::Sub);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_mul(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_unary(chunk)?;
        loop {
            if self.consume_str("*") {
                self.compile_unary(chunk)?;
                chunk.ops.push(Op::Mul);
            } else if self.consume_str("/") {
                self.compile_unary(chunk)?;
                chunk.ops.push(Op::Div);
            } else if self.consume_str("%") {
                self.compile_unary(chunk)?;
                chunk.ops.push(Op::Mod);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_unary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        if self.consume_str("!") {
            self.compile_unary(chunk)?;
            chunk.ops.push(Op::Not);
            Ok(())
        } else if self.consume_str("-") {
            self.compile_unary(chunk)?;
            chunk.ops.push(Op::Neg);
            Ok(())
        } else {
            self.compile_postfix(chunk)
        }
    }

    fn compile_postfix(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.skip_ws();
        // Check for Route.path / Route.params.<k>, Source.query/stream(...).window(N),
        // or Source.command(arg: val) { ok(...) => ... err(...) => ... }
        let save = (self.pos, self.line, self.col);
        let mut parsed_special = false;
        if let Ok(first) = self.parse_ident() {
            if first == "Route" && self.peek_str(".") {
                self.advance();
                let member = self.parse_ident()?;
                if member == "path" {
                    chunk.ops.push(Op::LoadRoutePath);
                    parsed_special = true;
                } else if member == "params" && self.consume_str(".") {
                    let pname = self.parse_ident()?;
                    chunk.ops.push(Op::LoadRouteParam(pname));
                    parsed_special = true;
                } else if (member == "go" || member == "replace" || member == "matches")
                    && self.consume_str("(")
                {
                    self.compile_ternary(chunk)?;
                    self.expect_str(")")?;
                    match member.as_str() {
                        "go" => chunk.ops.push(Op::NavigateRoute { replace: false }),
                        "replace" => chunk.ops.push(Op::NavigateRoute { replace: true }),
                        "matches" => chunk.ops.push(Op::MatchRoute),
                        _ => unreachable!(),
                    }
                    parsed_special = true;
                }
            } else if first
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
                && self.peek_str(".")
            {
                self.advance();
                let member = self.parse_ident()?;
                if self.peek_ws_char() == Some('(') {
                    // Try named args `Source.op(k: v, ...)` first; fall back to positional `Store.action(v1, v2)`
                    let save_args = (self.pos, self.line, self.col);
                    if let Ok(args) = self.parse_named_args() {
                        let mut arg_names = Vec::with_capacity(args.len());
                        for (name, mut arg_chunk) in args {
                            arg_names.push(name);
                            let offset = chunk.ops.len();
                            for op in &mut arg_chunk.ops {
                                match op {
                                    Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                    _ => {}
                                }
                            }
                            chunk.ops.append(&mut arg_chunk.ops);
                        }

                        let stream_ops = self.parse_stream_combinators()?;
                        if !stream_ops.is_empty() {
                            chunk.ops.push(Op::CreateDemand {
                                source: first,
                                query: member,
                                arg_names,
                                stream_ops,
                            });
                            parsed_special = true;
                        } else {
                            // Optional inline `{ ok(v) => { ... } err(e) => { ... } }` completion handlers
                            let mut ok_var = None;
                            let mut ok_chunk = None;
                            let mut err_var = None;
                            let mut err_chunk = None;
                            if self.peek_ws_char() == Some('{') {
                                let save_blk = (self.pos, self.line, self.col);
                                self.expect_str("{")?;
                                let save_kw = (self.pos, self.line, self.col);
                                if let Ok(first_kw) = self.parse_ident() {
                                    if first_kw == "ok" || first_kw == "err" {
                                        self.pos = save_kw.0;
                                        self.line = save_kw.1;
                                        self.col = save_kw.2;
                                        loop {
                                            self.skip_ws();
                                            if self.consume_str("}") {
                                                break;
                                            }
                                            let arm = self.parse_ident()?;
                                            let bind = if self.consume_str("(") {
                                                let v = self.parse_ident()?;
                                                self.expect_str(")")?;
                                                Some(v)
                                            } else {
                                                None
                                            };
                                            self.expect_str("=>")?;
                                            let body = if self.consume_str("{") {
                                                let c = self.parse_block_chunk()?;
                                                self.expect_str("}")?;
                                                c
                                            } else {
                                                self.parse_single_statement()?
                                            };
                                            let _ = self.consume_str(",");
                                            let _ = self.consume_str(";");
                                            match arm.as_str() {
                                                "ok" => {
                                                    ok_var = bind;
                                                    ok_chunk = Some(body);
                                                }
                                                "err" => {
                                                    err_var = bind;
                                                    err_chunk = Some(body);
                                                }
                                                other => {
                                                    return self.err(format!(
                                                        "expected 'ok' or 'err' in command handler, got '{}'",
                                                        other
                                                    ))
                                                }
                                            }
                                        }
                                    } else {
                                        self.pos = save_blk.0;
                                        self.line = save_blk.1;
                                        self.col = save_blk.2;
                                    }
                                } else {
                                    self.pos = save_blk.0;
                                    self.line = save_blk.1;
                                    self.col = save_blk.2;
                                }
                            }
                            chunk.ops.push(Op::InvokeCommand {
                                source: first,
                                command: member,
                                arg_names,
                                ok_var,
                                ok_chunk,
                                err_var,
                                err_chunk,
                            });
                            parsed_special = true;
                        }
                    } else {
                        // Positional store action call: `Workspace.select(9)`
                        self.pos = save_args.0;
                        self.line = save_args.1;
                        self.col = save_args.2;
                        self.expect_str("(")?;
                        let mut arg_count = 0usize;
                        loop {
                            self.skip_ws();
                            if self.consume_str(")") {
                                break;
                            }
                            self.compile_ternary(chunk)?;
                            arg_count += 1;
                            if !self.consume_str(",") {
                                self.expect_str(")")?;
                                break;
                            }
                        }
                        chunk.ops.push(Op::CallStoreAction {
                            store: first,
                            action: member,
                            arg_count,
                        });
                        parsed_special = true;
                    }
                }
            }
        }
        if !parsed_special {
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;
            self.compile_primary(chunk)?;
        }
        loop {
            if self.consume_str(".") {
                let member = self.parse_ident()?;
                if self.peek_ws_char() == Some('(') {
                    let list_transform = match member.as_str() {
                        "filter" => Some(ListTransformKind::Filter),
                        "map" => Some(ListTransformKind::Map),
                        "flatMap" => Some(ListTransformKind::FlatMap),
                        "sortBy" => Some(ListTransformKind::SortBy),
                        "sortByDesc" => Some(ListTransformKind::SortByDesc),
                        "find" => Some(ListTransformKind::Find),
                        "any" => Some(ListTransformKind::Any),
                        "all" => Some(ListTransformKind::All),
                        _ => None,
                    };
                    if member == "reduce" {
                        self.expect_str("(")?;
                        let init = self.parse_expr_chunk()?;
                        self.expect_str(",")?;
                        self.expect_str("(")?;
                        let acc_var = self.parse_ident()?;
                        self.expect_str(",")?;
                        let item_var = self.parse_ident()?;
                        self.expect_str(")")?;
                        self.expect_str("=>")?;
                        let body = if self.consume_str("{") {
                            let c = self.parse_block_chunk()?;
                            self.expect_str("}")?;
                            c
                        } else {
                            self.parse_expr_chunk()?
                        };
                        self.expect_str(")")?;
                        chunk.ops.push(Op::ListReduce {
                            init,
                            acc_var,
                            item_var,
                            body,
                        });
                    } else if let Some(kind) = list_transform {
                        self.expect_str("(")?;
                        let param = self.parse_ident()?;
                        self.expect_str("=>")?;
                        let body = if self.consume_str("{") {
                            let c = self.parse_block_chunk()?;
                            self.expect_str("}")?;
                            c
                        } else {
                            self.parse_expr_chunk()?
                        };
                        self.expect_str(")")?;
                        chunk.ops.push(Op::ListTransform { kind, param, body });
                    } else {
                        self.expect_str("(")?;
                        let mut arg_count = 0usize;
                        loop {
                            self.skip_ws();
                            if self.consume_str(")") {
                                break;
                            }
                            self.compile_ternary(chunk)?;
                            arg_count += 1;
                            if !self.consume_str(",") {
                                self.expect_str(")")?;
                                break;
                            }
                        }
                        chunk.ops.push(Op::CallMethod {
                            name: member,
                            arg_count,
                        });
                    }
                } else {
                    chunk.ops.push(Op::GetField(member));
                }
            } else if self.consume_str("[") {
                self.compile_ternary(chunk)?;
                self.expect_str("]")?;
                chunk.ops.push(Op::Index);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_primary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.skip_ws();
        if self.consume_str("(") {
            self.compile_ternary(chunk)?;
            self.expect_str(")")?;
            return Ok(());
        }
        if self.consume_str("[") {
            let mut count = 0usize;
            loop {
                self.skip_ws();
                if self.consume_str("]") {
                    break;
                }
                self.compile_ternary(chunk)?;
                count += 1;
                if !self.consume_str(",") {
                    self.expect_str("]")?;
                    break;
                }
            }
            chunk.ops.push(Op::MakeList(count));
            return Ok(());
        }
        if self.peek_str("{") {
            let save_map = (self.pos, self.line, self.col);
            let save_ops_len = chunk.ops.len();
            self.advance();
            self.skip_ws();
            if self.consume_str("}") {
                chunk.ops.push(Op::MakeMap(0));
                return Ok(());
            }
            // Parse `{ key: expr, ... }` map literal (keys may be identifiers or strings)
            let mut count = 0usize;
            let mut valid_map = true;
            loop {
                self.skip_ws();
                if self.consume_str("}") {
                    break;
                }
                let key = if self.peek_str("\"") {
                    match self.parse_raw_string() {
                        Ok(s) => s,
                        Err(_) => {
                            valid_map = false;
                            break;
                        }
                    }
                } else {
                    match self.parse_ident() {
                        Ok(id) => id,
                        Err(_) => {
                            valid_map = false;
                            break;
                        }
                    }
                };
                if !self.consume_str(":") {
                    valid_map = false;
                    break;
                }
                chunk.ops.push(Op::PushConst(Value::String(key)));
                self.compile_ternary(chunk)?;
                count += 1;
                if !self.consume_str(",") {
                    self.expect_str("}")?;
                    break;
                }
            }
            if valid_map {
                chunk.ops.push(Op::MakeMap(count));
                return Ok(());
            }
            chunk.ops.truncate(save_ops_len);
            self.pos = save_map.0;
            self.line = save_map.1;
            self.col = save_map.2;
        }
        if self.peek_str("\"") {
            let mut str_chunk = self.parse_string_expr_chunk()?;
            let offset = chunk.ops.len();
            for op in &mut str_chunk.ops {
                match op {
                    Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                    _ => {}
                }
            }
            chunk.ops.append(&mut str_chunk.ops);
            return Ok(());
        }
        if let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                let val = self.parse_number_literal()?;
                chunk.ops.push(Op::PushConst(val));
                return Ok(());
            }
        }
        let ident = self.parse_ident()?;
        match ident.as_str() {
            "true" => chunk.ops.push(Op::PushConst(Value::Bool(true))),
            "false" => chunk.ops.push(Op::PushConst(Value::Bool(false))),
            "null" => chunk.ops.push(Op::PushConst(Value::Null)),
            "if" => self.compile_if_expr(chunk)?,
            "when" => self.compile_when_expr(chunk)?,
            _ => {
                if self.peek_ws_char() == Some('(') {
                    self.expect_str("(")?;
                    let mut arg_count = 0usize;
                    loop {
                        self.skip_ws();
                        if self.consume_str(")") {
                            break;
                        }
                        self.compile_ternary(chunk)?;
                        arg_count += 1;
                        if !self.consume_str(",") {
                            self.expect_str(")")?;
                            break;
                        }
                    }
                    chunk.ops.push(Op::CallFun {
                        name: ident,
                        arg_count,
                    });
                } else {
                    chunk.ops.push(Op::LoadVar(ident));
                }
            }
        }
        Ok(())
    }

    fn parse_literal_value(&mut self) -> Result<Value, CompileError> {
        self.skip_ws();
        if self.peek_str("\"") {
            let s = self.parse_raw_string()?;
            Ok(Value::String(s))
        } else if let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '-' {
                self.parse_number_literal()
            } else {
                let ident = self.parse_ident()?;
                match ident.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "null" => Ok(Value::Null),
                    _ => self.err(format!("expected literal value, got '{}'", ident)),
                }
            }
        } else {
            self.err("expected literal value")
        }
    }

    fn parse_number_literal(&mut self) -> Result<Value, CompileError> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some('-') {
            self.advance();
        }
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.advance();
            } else if c == '.' && !is_float {
                is_float = true;
                self.advance();
            } else {
                break;
            }
        }
        let s = &self.src[start..self.pos];
        if is_float {
            s.parse::<f64>()
                .map(Value::Float)
                .map_err(|_| CompileError {
                    message: format!("invalid float '{}'", s),
                    line: self.line,
                    col: self.col,
                })
        } else {
            s.parse::<i64>()
                .map(Value::Int)
                .map_err(|_| CompileError {
                    message: format!("invalid int '{}'", s),
                    line: self.line,
                    col: self.col,
                })
        }
    }

    fn parse_raw_string(&mut self) -> Result<String, CompileError> {
        self.expect_str("\"")?;
        let mut out = String::new();
        while let Some(c) = self.advance() {
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let esc = self.advance().ok_or_else(|| CompileError {
                        message: "unterminated string escape".into(),
                        line: self.line,
                        col: self.col,
                    })?;
                    match esc {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        self.err("unterminated string literal")
    }

    fn parse_string_expr_chunk(&mut self) -> Result<Chunk, CompileError> {
        let raw = self.parse_raw_string()?;
        self.compile_interpolated_string(&raw)
    }

    fn compile_interpolated_string(&self, raw: &str) -> Result<Chunk, CompileError> {
        let mut chunk = Chunk::default();
        if !raw.contains("#{") {
            chunk.ops.push(Op::PushConst(Value::String(raw.to_string())));
            return Ok(chunk);
        }

        let mut parts = 0usize;
        let mut rest = raw;
        while let Some(start) = rest.find("#{") {
            if start > 0 {
                chunk
                    .ops
                    .push(Op::PushConst(Value::String(rest[..start].to_string())));
                parts += 1;
            }
            let after = &rest[start + 2..];
            let end = after.find('}').ok_or_else(|| CompileError {
                message: "unterminated string interpolation '#{...}'".into(),
                line: self.line,
                col: self.col,
            })?;
            let expr_src = &after[..end];
            let mut sub = Parser::new(expr_src);
            let mut sub_chunk = sub.parse_expr_chunk()?;
            let offset = chunk.ops.len();
            for op in &mut sub_chunk.ops {
                match op {
                    Op::Jump(target) | Op::JumpIfFalse(target) => *target += offset,
                    _ => {}
                }
            }
            chunk.ops.append(&mut sub_chunk.ops);
            parts += 1;
            rest = &after[end + 1..];
        }
        if !rest.is_empty() {
            chunk
                .ops
                .push(Op::PushConst(Value::String(rest.to_string())));
            parts += 1;
        }
        if parts > 1 {
            chunk.ops.push(Op::Concat(parts));
        } else if parts == 0 {
            chunk.ops.push(Op::PushConst(Value::String(String::new())));
        }
        Ok(chunk)
    }
}
