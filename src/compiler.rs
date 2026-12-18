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

/// Compile a `.yuai` source string with external `.port.yuai` / `.port.json` manifests auto-wrapped into modules
/// named after each port/pack (e.g. `use web::img` or `<web::img />`, `use adwaita::HeaderBar`).
pub fn compile_with_ports(source: &str, extra_ports: &[PortDef]) -> Result<Bundle, CompileError> {
    compile_with_options(source, extra_ports, &[], None)
}

/// Compile a `.yuai` source string with external manifests, optional precompiled manifest bundles
/// (e.g. `module generic` adapters shipped inside `.port.yuai` files), and optional active target filtering
/// (which prunes inactive `when target` arms so unloaded platform manifests are not required).
pub fn compile_with_options(
    source: &str,
    extra_ports: &[PortDef],
    manifest_bundles: &[Bundle],
    active_targets: Option<&[crate::protocol::Target]>,
) -> Result<Bundle, CompileError> {
    let mut parser = Parser::new(source);
    let parsed_mods = parser.parse_module_items("")?;
    compile_parsed_modules(parsed_mods, Some(0), extra_ports, manifest_bundles, active_targets)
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
    signals: Vec<StateDecl>,
    derived_signals: Vec<StateDecl>,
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

/// Compile a `.yuai` project with explicit manifests plus any discovered in `yuai.toml`.
pub fn compile_file_with_ports(path: &Path, extra_ports: &[PortDef]) -> Result<Bundle, CompileError> {
    compile_file_with_options(path, extra_ports, &[], None)
}

/// Compile a `.yuai` project with explicit manifests, manifest bundles (`module generic`), and optional active targets.
pub fn compile_file_with_options(
    path: &Path,
    extra_ports: &[PortDef],
    manifest_bundles: &[Bundle],
    active_targets: Option<&[crate::protocol::Target]>,
) -> Result<Bundle, CompileError> {
    let root_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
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

    let discovered = crate::ports::discover_project_config(path);
    let mut combined_ports: Vec<PortDef> = extra_ports.to_vec();
    for dp in discovered.ports {
        if !combined_ports
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&dp.name))
        {
            combined_ports.push(dp);
        }
    }
    let mut combined_bundles: Vec<Bundle> = manifest_bundles.to_vec();
    combined_bundles.extend(discovered.manifest_bundles);

    compile_parsed_modules(
        all_mods,
        entry_mod_idx,
        &combined_ports,
        &combined_bundles,
        active_targets,
    )
}

fn synthesize_port_widget(
    port: &PortDef,
    comp: &PortComponentDef,
    all_ports: &[PortDef],
) -> WidgetDef {
    let base_port = if port.is_pack() {
        port.for_target
            .as_deref()
            .and_then(|ft| all_ports.iter().find(|p| p.name.eq_ignore_ascii_case(ft)))
    } else {
        None
    };

    let mut seen_props = BTreeSet::new();
    let mut properties = Vec::new();
    let mut push_prop = |p: &PortComponentProp| {
        if !seen_props.insert(p.name.clone()) {
            return;
        }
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
        properties.push(StateDecl {
            name: p.name.clone(),
            ty: p.ty.clone(),
            default,
        });
    };
    for p in &comp.properties {
        push_prop(p);
    }
    for p in &port.global_props {
        push_prop(p);
    }
    if let Some(bp) = base_port {
        for p in &bp.global_props {
            push_prop(p);
        }
    }

    let mut seen_events = BTreeSet::new();
    let mut events = Vec::new();
    let mut push_event = |e: &PortComponentEvent| {
        if !seen_events.insert(e.name.clone()) {
            return;
        }
        events.push(EventDecl {
            name: e.name.clone(),
            params: e.params.clone(),
        });
    };
    for e in &comp.events {
        push_event(e);
    }
    for e in &port.global_events {
        push_event(e);
    }
    if let Some(bp) = base_port {
        for e in &bp.global_events {
            push_event(e);
        }
    }

    let allowed_styles = port.effective_component_styles(comp, base_port.map(|bp| &bp.style_groups));
    let (provider_port, provider_pack) = if port.is_pack() {
        (
            port.for_target
                .clone()
                .or_else(|| port.compatible_targets.first().cloned()),
            Some(port.name.clone()),
        )
    } else {
        (Some(port.name.clone()), None)
    };

    WidgetDef {
        name: format!("{}::{}", port.name, comp.name),
        properties,
        events,
        fallback: Vec::new(),
        provider_port,
        provider_pack,
        slots: Some(comp.slots.clone()),
        doc: comp.doc.clone(),
        style_groups: comp.style_groups.clone(),
        allowed_styles,
    }
}

fn pred_can_match_any_active(
    pred: &TargetPredicate,
    active_targets: &[crate::protocol::Target],
    named: &[TargetDef],
) -> bool {
    active_targets.iter().any(|t| match pred {
        TargetPredicate::Port(p) => t.port.eq_ignore_ascii_case(p),
        TargetPredicate::Pack(p) => t.packs.iter().any(|k| k.eq_ignore_ascii_case(p)),
        TargetPredicate::Named(name) => named
            .iter()
            .find(|td| td.name == *name)
            .map(|td| pred_can_match_any_active(&td.predicate, std::slice::from_ref(t), named))
            .unwrap_or(true),
        TargetPredicate::And(a, b) => {
            pred_can_match_any_active(a, std::slice::from_ref(t), named)
                && pred_can_match_any_active(b, std::slice::from_ref(t), named)
        }
        TargetPredicate::Or(a, b) => {
            pred_can_match_any_active(a, std::slice::from_ref(t), named)
                || pred_can_match_any_active(b, std::slice::from_ref(t), named)
        }
        TargetPredicate::Not(inner) => match inner.as_ref() {
            TargetPredicate::Port(p) => !t.port.eq_ignore_ascii_case(p),
            TargetPredicate::Pack(p) => !t.packs.iter().any(|k| k.eq_ignore_ascii_case(p)),
            _ => true,
        },
        // Width/form/scheme/supports/Any may vary dynamically at runtime on any active target
        _ => true,
    })
}

fn prune_inactive_target_arms(
    nodes: &mut Vec<UiNode>,
    active_targets: &[crate::protocol::Target],
    named: &[TargetDef],
) {
    for node in nodes.iter_mut() {
        match node {
            UiNode::WhenTarget { arms } => {
                let mut kept = Vec::new();
                for (pred, mut body) in std::mem::take(arms) {
                    if pred_can_match_any_active(&pred, active_targets, named) {
                        prune_inactive_target_arms(&mut body, active_targets, named);
                        kept.push((pred, body));
                    }
                }
                *arms = kept;
            }
            UiNode::Element { children, .. }
            | UiNode::ComponentRef { children, .. }
            | UiNode::SlotFill { children, .. } => {
                prune_inactive_target_arms(children, active_targets, named);
            }
            UiNode::WhenValue { arms, .. } => {
                for (_, body) in arms {
                    prune_inactive_target_arms(body, active_targets, named);
                }
            }
            UiNode::Let { body, .. } | UiNode::For { body, .. } => {
                prune_inactive_target_arms(body, active_targets, named);
            }
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                prune_inactive_target_arms(then_branch, active_targets, named);
                prune_inactive_target_arms(else_branch, active_targets, named);
            }
            _ => {}
        }
    }
}

fn compile_parsed_modules(
    parsed_mods: Vec<ParsedModule>,
    entry_mod_idx: Option<usize>,
    extra_ports: &[PortDef],
    manifest_bundles: &[Bundle],
    active_targets: Option<&[crate::protocol::Target]>,
) -> Result<Bundle, CompileError> {
    let mut global_symbols: BTreeSet<String> = BTreeSet::new();
    let mut component_symbols: BTreeSet<String> = BTreeSet::new();
    let mut ns_members: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();

    // Auto-module-wrap every target/pack-provided component & enum under a module named after its port/pack
    let mut all_ports_for_symbols: Vec<PortDef> = extra_ports.to_vec();
    for mb in manifest_bundles {
        for p in &mb.ports {
            if !all_ports_for_symbols
                .iter()
                .any(|ep| ep.name.eq_ignore_ascii_case(&p.name))
            {
                all_ports_for_symbols.push(p.clone());
            }
        }
    }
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
            let q = format!("{}::{}", ns, comp.name);
            global_symbols.insert(q.clone());
            component_symbols.insert(q);
            ns_members.entry(ns.clone()).or_default().push(comp.name.clone());
        }
        for en in &port.enums {
            global_symbols.insert(format!("{}::{}", ns, en.name));
            ns_members.entry(ns.clone()).or_default().push(en.name.clone());
        }
    }

    // Register all portable generic UI primitives under the `generic` namespace
    // so they must be qualified (`<generic.Column>`) or imported (`use generic.{Column, Row}` / `use generic.*`).
    for &prim in crate::ir::PORTABLE_PRIMITIVES {
        let q = format!("generic::{}", prim);
        global_symbols.insert(q);
        let members = ns_members.entry("generic".to_string()).or_default();
        if !members.iter().any(|m| m == prim) {
            members.push(prim.to_string());
        }
    }

    // Register components/styles/enums/functions from loaded manifest bundles (e.g. `module generic` inside `.port.yuai`)
    for mb in manifest_bundles {
        for c in &mb.components {
            global_symbols.insert(c.name.clone());
            component_symbols.insert(c.name.clone());
            if let Some((ns, short)) = c.name.rsplit_once("::") {
                let members = ns_members.entry(ns.to_string()).or_default();
                if !members.iter().any(|m| m == short) {
                    members.push(short.to_string());
                }
            }
        }
        for e in &mb.enums {
            global_symbols.insert(e.name.clone());
            if let Some((ns, short)) = e.name.rsplit_once("::") {
                let members = ns_members.entry(ns.to_string()).or_default();
                if !members.iter().any(|m| m == short) {
                    members.push(short.to_string());
                }
            }
        }
        for st in &mb.styles {
            global_symbols.insert(st.name.clone());
            if let Some((ns, short)) = st.name.rsplit_once("::") {
                let members = ns_members.entry(ns.to_string()).or_default();
                if !members.iter().any(|m| m == short) {
                    members.push(short.to_string());
                }
            }
        }
        for f in &mb.functions {
            global_symbols.insert(f.name.clone());
            if let Some((ns, short)) = f.name.rsplit_once("::") {
                let members = ns_members.entry(ns.to_string()).or_default();
                if !members.iter().any(|m| m == short) {
                    members.push(short.to_string());
                }
            }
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
        if !pm.signals.is_empty() || !pm.derived_signals.is_empty() {
            let store_name = if pm.namespace.is_empty() {
                "App".to_string()
            } else {
                pm.namespace.clone()
            };
            global_symbols.insert(store_name.clone());
            if let Some((parent_ns, short)) = store_name.rsplit_once("::") {
                let members = ns_members.entry(parent_ns.to_string()).or_default();
                if !members.iter().any(|m| m == short) {
                    members.push(short.to_string());
                }
            } else {
                let members = ns_members.entry(String::new()).or_default();
                if !members.iter().any(|m| m == &store_name) {
                    members.push(store_name);
                }
            }
        }
        for f in &pm.functions {
            global_symbols.insert(qualify(&f.name));
            ns_members.entry(pm.namespace.clone()).or_default().push(f.name.clone());
        }
        for w in &pm.widgets {
            let q = qualify(&w.name);
            global_symbols.insert(q.clone());
            component_symbols.insert(q);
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
            let q = qualify(&c.name);
            global_symbols.insert(q.clone());
            component_symbols.insert(q);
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
        if !pm.signals.is_empty() || !pm.derived_signals.is_empty() {
            let store_name = if pm.namespace.is_empty() {
                "App".to_string()
            } else {
                pm.namespace.clone()
            };
            let mut st = StoreDef {
                name: store_name,
                signals: pm.signals,
                derived: pm.derived_signals,
                actions: pm.functions,
            };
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
        } else {
            for mut f in pm.functions {
                f.name = qualify_own(&f.name);
                resolve_chunk_scopes(&mut f.body, &scope);
                merged_functions.push(f);
            }
        }
        for mut w in pm.widgets {
            w.name = qualify_own(&w.name);
            if let Some(at) = active_targets {
                prune_inactive_target_arms(&mut w.fallback, at, &merged_targets);
            }
            resolve_ui_scopes(&mut w.fallback, &scope, &component_symbols)?;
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
            if let Some(at) = active_targets {
                prune_inactive_target_arms(&mut c.render, at, &merged_targets);
            }
            resolve_ui_scopes(&mut c.render, &scope, &component_symbols)?;
            merged_components.push(c);
        }
        for mut t in pm.tests {
            tests_dsl::resolve(&mut t, &scope, &component_symbols);
            merged_tests.push(t);
        }
    }

    // Merge `module generic` (and other module components) shipped inside loaded `.port.yuai` / `.port.json` bundles.
    // When multiple targets define the same component (e.g. `generic::Image`), auto-merge into a `WhenTarget` dispatch!
    if !manifest_bundles.is_empty() {
        let mut per_comp_arms: std::collections::BTreeMap<
            String,
            (ComponentDef, Vec<(TargetPredicate, Vec<UiNode>)>),
        > = std::collections::BTreeMap::new();
        for mb in manifest_bundles {
            let owner_pred = mb.ports.first().map(|p| {
                if p.is_pack() {
                    TargetPredicate::Pack(p.name.clone())
                } else {
                    TargetPredicate::Port(p.name.clone())
                }
            });
            for st in &mb.styles {
                if !merged_styles.iter().any(|s| s.name == st.name) {
                    merged_styles.push(st.clone());
                }
            }
            for en in &mb.enums {
                if !merged_enums.iter().any(|e| e.name == en.name) {
                    merged_enums.push(en.clone());
                }
            }
            for f in &mb.functions {
                if !merged_functions.iter().any(|ef| ef.name == f.name) {
                    merged_functions.push(f.clone());
                }
            }
            for c in &mb.components {
                if merged_components.iter().any(|mc| mc.name == c.name) {
                    continue;
                }
                let pred = owner_pred.clone().unwrap_or(TargetPredicate::Any);
                let entry = per_comp_arms
                    .entry(c.name.clone())
                    .or_insert_with(|| (c.clone(), Vec::new()));
                // Merge any component-local styles, properties, and events from each target's adapter
                for st in &c.styles {
                    if !entry.0.styles.iter().any(|s| s.name == st.name) {
                        entry.0.styles.push(st.clone());
                    }
                }
                for prop in &c.properties {
                    if !entry.0.properties.iter().any(|p| p.name == prop.name) {
                        entry.0.properties.push(prop.clone());
                    }
                }
                for ev in &c.events {
                    if !entry.0.events.iter().any(|e| e.name == ev.name) {
                        entry.0.events.push(ev.clone());
                    }
                }
                entry.1.push((pred, c.render.clone()));
            }
        }
        for (_, (mut comp, mut arms)) in per_comp_arms {
            // If this is a portable `generic::*` primitive with target-specific adapters (e.g. `ios`),
            // synthesize a fallback `TargetPredicate::Any` arm that renders the portable element
            // directly so targets without a custom adapter (e.g. `web`, `tui`) still render it
            // with all props, events, styles, and slotted children intact!
            if let Some(prim) = comp
                .name
                .strip_prefix("generic::")
                .filter(|p| crate::ir::is_portable_primitive(p))
            {
                if !arms.iter().any(|(p, _)| *p == TargetPredicate::Any) {
                    let fallback_attrs: Vec<AttrBinding> = comp
                        .properties
                        .iter()
                        .map(|p| AttrBinding {
                            name: p.name.clone(),
                            value: Chunk {
                                ops: vec![Op::LoadVar(p.name.clone())],
                            },
                        })
                        .collect();
                    let fallback_events: Vec<EventBinding> = comp
                        .events
                        .iter()
                        .map(|ev| {
                            let params: Vec<String> =
                                ev.params.iter().map(|p| p.name.clone()).collect();
                            let mut ops: Vec<Op> =
                                params.iter().map(|n| Op::LoadVar(n.clone())).collect();
                            ops.push(Op::EmitEvent {
                                event: ev.name.clone(),
                                arg_count: params.len(),
                            });
                            EventBinding {
                                event: ev.name.clone(),
                                params,
                                handler: Chunk { ops },
                            }
                        })
                        .collect();
                    arms.push((
                        TargetPredicate::Any,
                        vec![UiNode::Element {
                            tag: prim.to_string(),
                            style_ref: None,
                            extra_styles: Vec::new(),
                            attrs: fallback_attrs,
                            events: fallback_events,
                            children: vec![UiNode::Slot { name: None }],
                        }],
                    ));
                }
            }
            if arms.len() > 1 {
                comp.render = vec![UiNode::WhenTarget { arms }];
            } else if let Some((pred, body)) = arms.into_iter().next() {
                if pred != TargetPredicate::Any {
                    comp.render = vec![UiNode::WhenTarget {
                        arms: vec![(pred, body)],
                    }];
                } else {
                    comp.render = body;
                }
            }
            if let Some(at) = active_targets {
                prune_inactive_target_arms(&mut comp.render, at, &merged_targets);
            }
            merged_components.push(comp);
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

    // Materialize auto-module-wrapped target/pack-provided components & enums into the bundle
    for port in &all_ports_for_symbols {
        for comp in &port.components {
            let synth = synthesize_port_widget(port, comp, &all_ports_for_symbols);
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
    let command_members: BTreeSet<(String, String)> = bundle
        .sources
        .iter()
        .flat_map(|s| s.commands.iter().map(move |c| (s.name.clone(), c.name.clone())))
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
                resolve_chunk_source_calls(
                    ch,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        for d in &mut st.derived {
            if let Some(ch) = &mut d.default {
                resolve_chunk_source_calls(
                    ch,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        for a in &mut st.actions {
            resolve_chunk_source_calls(
                &mut a.body,
                &demand_members,
                &command_members,
                &store_names,
                &store_actions,
            );
        }
    }
    for f in &mut bundle.functions {
        resolve_chunk_source_calls(
            &mut f.body,
            &demand_members,
            &command_members,
            &store_names,
            &store_actions,
        );
    }
    for w in &mut bundle.widgets {
        for p in &mut w.properties {
            if let Some(c) = &mut p.default {
                resolve_chunk_source_calls(
                    c,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        resolve_ui_source_calls(
            &mut w.fallback,
            &demand_members,
            &command_members,
            &store_names,
            &store_actions,
        );
    }
    for c in &mut bundle.components {
        for p in &mut c.properties {
            if let Some(ch) = &mut p.default {
                resolve_chunk_source_calls(
                    ch,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        for s in &mut c.states {
            if let Some(ch) = &mut s.default {
                resolve_chunk_source_calls(
                    ch,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        for d in &mut c.derived {
            if let Some(ch) = &mut d.default {
                resolve_chunk_source_calls(
                    ch,
                    &demand_members,
                    &command_members,
                    &store_names,
                    &store_actions,
                );
            }
        }
        for f in &mut c.functions {
            resolve_chunk_source_calls(
                &mut f.body,
                &demand_members,
                &command_members,
                &store_names,
                &store_actions,
            );
        }
        for st in &mut c.styles {
            for prop in &mut st.props {
                if let StyleValue::Dynamic(ch) = &mut prop.value {
                    resolve_chunk_source_calls(
                        ch,
                        &demand_members,
                        &command_members,
                        &store_names,
                        &store_actions,
                    );
                }
            }
            for r in &mut st.rules {
                for prop in &mut r.props {
                    if let StyleValue::Dynamic(ch) = &mut prop.value {
                        resolve_chunk_source_calls(
                            ch,
                            &demand_members,
                            &command_members,
                            &store_names,
                            &store_actions,
                        );
                    }
                }
            }
            for r in &mut st.state_rules {
                for prop in &mut r.props {
                    if let StyleValue::Dynamic(ch) = &mut prop.value {
                        resolve_chunk_source_calls(
                            ch,
                            &demand_members,
                            &command_members,
                            &store_names,
                            &store_actions,
                        );
                    }
                }
            }
        }
        resolve_ui_source_calls(
            &mut c.render,
            &demand_members,
            &command_members,
            &store_names,
            &store_actions,
        );
    }
}

fn resolve_chunk_source_calls(
    chunk: &mut Chunk,
    demand_members: &BTreeSet<(String, String)>,
    command_members: &BTreeSet<(String, String)>,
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
                    resolve_chunk_source_calls(
                        c,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                if let Some(c) = err_chunk {
                    resolve_chunk_source_calls(
                        c,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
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
                        resolve_chunk_source_calls(
                            init,
                            demand_members,
                            command_members,
                            store_names,
                            store_actions,
                        );
                        resolve_chunk_source_calls(
                            reducer,
                            demand_members,
                            command_members,
                            store_names,
                            store_actions,
                        );
                    }
                }
            }
            Op::ListTransform { body, .. } => {
                resolve_chunk_source_calls(
                    body,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            Op::ListReduce { init, body, .. } => {
                resolve_chunk_source_calls(
                    init,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                resolve_chunk_source_calls(
                    body,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            _ => {}
        }
    }

    // Second pass: peephole `[LoadVar(Store), GetField(f)]` -> `LoadStoreSignal`,
    // `[LoadVar(Source), GetField(cmd)]` -> `BindCommand`,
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
            (Op::LoadVar(name), Op::GetField(field))
                if command_members.contains(&(name.clone(), field.clone())) =>
            {
                Some(Op::BindCommand {
                    source: name.clone(),
                    command: field.clone(),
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
    command_members: &BTreeSet<(String, String)>,
    store_names: &BTreeSet<String>,
    store_actions: &BTreeSet<(String, String)>,
) {
    for node in nodes {
        match node {
            UiNode::TextExpr(ch) => {
                resolve_chunk_source_calls(
                    ch,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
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
                        resolve_chunk_source_calls(
                            arg,
                            demand_members,
                            command_members,
                            store_names,
                            store_actions,
                        );
                    }
                }
                for a in attrs {
                    resolve_chunk_source_calls(
                        &mut a.value,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                for ev in events {
                    resolve_chunk_source_calls(
                        &mut ev.handler,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                resolve_ui_source_calls(
                    children,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            UiNode::WhenValue { expr, arms } => {
                resolve_chunk_source_calls(
                    expr,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                for (_, body) in arms {
                    resolve_ui_source_calls(
                        body,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    resolve_ui_source_calls(
                        body,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
            }
            UiNode::Let { value, body, .. } => {
                resolve_chunk_source_calls(
                    value,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                resolve_ui_source_calls(
                    body,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            UiNode::For {
                list_expr,
                key_expr,
                body,
                ..
            } => {
                resolve_chunk_source_calls(
                    list_expr,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                if let Some(k) = key_expr {
                    resolve_chunk_source_calls(
                        k,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                resolve_ui_source_calls(
                    body,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                resolve_chunk_source_calls(
                    cond,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                resolve_ui_source_calls(
                    then_branch,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
                resolve_ui_source_calls(
                    else_branch,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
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
                        resolve_chunk_source_calls(
                            arg,
                            demand_members,
                            command_members,
                            store_names,
                            store_actions,
                        );
                    }
                }
                for (_, p) in props {
                    resolve_chunk_source_calls(
                        p,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                for ev in events {
                    resolve_chunk_source_calls(
                        &mut ev.handler,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
                resolve_ui_source_calls(
                    children,
                    demand_members,
                    command_members,
                    store_names,
                    store_actions,
                );
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    resolve_chunk_source_calls(
                        &mut ev.handler,
                        demand_members,
                        command_members,
                        store_names,
                        store_actions,
                    );
                }
            }
            UiNode::SlotFill { children, .. } => resolve_ui_source_calls(
                children,
                demand_members,
                command_members,
                store_names,
                store_actions,
            ),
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
            Op::BindCommand { source, .. } => {
                *source = resolve_name(source, scope);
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

fn resolve_ui_scopes(
    nodes: &mut [UiNode],
    scope: &std::collections::BTreeMap<String, String>,
    component_symbols: &BTreeSet<String>,
) -> Result<(), CompileError> {
    for node in nodes {
        match node {
            UiNode::TextExpr(chunk) => resolve_chunk_scopes(chunk, scope),
            UiNode::Element {
                tag,
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
            } => {
                // Check if a lowercase/qualified tag resolves to a target/pack/module component:
                // 1) `<web.img::cover />` or `<web::img::cover />`
                // 2) `<web.div::card>...</web.div>`
                // 3) `use web.img; <img::cover />`
                let mut promoted_name: Option<String> = None;
                let mut consumed_first_style = false;

                if component_symbols.contains(tag.as_str()) {
                    promoted_name = Some(tag.clone());
                } else if let Some(sref) = style_ref.as_ref() {
                    if sref.args.is_empty() {
                        let candidate = format!("{}::{}", tag, sref.name);
                        if component_symbols.contains(&candidate) {
                            promoted_name = Some(candidate);
                            consumed_first_style = true;
                        }
                    }
                }
                if promoted_name.is_none() && !tag.contains("::") {
                    if let Some(resolved) = scope.get(tag.as_str()) {
                        if component_symbols.contains(resolved.as_str()) {
                            promoted_name = Some(resolved.clone());
                        }
                    }
                }

                if let Some(comp_name) = promoted_name {
                    let (mut new_style_ref, mut new_extra_styles) = if consumed_first_style {
                        let mut ex = std::mem::take(extra_styles);
                        let first = if !ex.is_empty() {
                            Some(ex.remove(0))
                        } else {
                            None
                        };
                        (first, ex)
                    } else {
                        (style_ref.take(), std::mem::take(extra_styles))
                    };
                    for sref in new_style_ref.iter_mut().chain(new_extra_styles.iter_mut()) {
                        if let Some(resolved) = scope.get(sref.name.as_str()) {
                            sref.name = resolved.clone();
                        }
                        for arg in &mut sref.args {
                            resolve_chunk_scopes(arg, scope);
                        }
                    }
                    let mut props: Vec<(String, Chunk)> = std::mem::take(attrs)
                        .into_iter()
                        .map(|mut a| {
                            resolve_chunk_scopes(&mut a.value, scope);
                            (a.name, a.value)
                        })
                        .collect();
                    let mut evs = std::mem::take(events);
                    for ev in &mut evs {
                        resolve_chunk_scopes(&mut ev.handler, scope);
                    }
                    let mut kids = std::mem::take(children);
                    resolve_ui_scopes(&mut kids, scope, component_symbols)?;
                    let _ = &mut props;
                    *node = UiNode::ComponentRef {
                        name: comp_name,
                        style_ref: new_style_ref,
                        extra_styles: new_extra_styles,
                        props,
                        events: evs,
                        children: kids,
                    };
                    continue;
                }

                // Enforce explicit namespace or `use` import: zero implicit global components.
                if let Some(prim) = tag.strip_prefix("generic::").map(str::to_string) {
                    if is_portable_primitive(&prim) {
                        *tag = prim;
                    } else {
                        return Err(CompileError {
                            message: format!("undefined component `<generic.{prim}>`"),
                            line: 1,
                            col: 1,
                        });
                    }
                } else if !tag.contains("::") {
                    if let Some(resolved) = scope.get(tag.as_str()) {
                        if let Some(prim) = resolved.strip_prefix("generic::") {
                            if is_portable_primitive(prim) {
                                *tag = prim.to_string();
                            }
                        } else {
                            *tag = resolved.clone();
                        }
                    } else if is_portable_primitive(tag) {
                        return Err(CompileError {
                            message: format!(
                                "undefined component `<{tag}>`; qualify it as `<generic.{tag}>` or import it with `use generic.{tag}` (or `use generic.*`)"
                            ),
                            line: 1,
                            col: 1,
                        });
                    } else {
                        return Err(CompileError {
                            message: format!(
                                "undefined component `<{tag}>`; qualify it with its target namespace (e.g. `<web.{tag}>`, `<ios.{tag}>`) or import it with `use`"
                            ),
                            line: 1,
                            col: 1,
                        });
                    }
                }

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
                resolve_ui_scopes(children, scope, component_symbols)?;
            }
            UiNode::WhenValue { expr, arms } => {
                resolve_chunk_scopes(expr, scope);
                for (_, body) in arms {
                    resolve_ui_scopes(body, scope, component_symbols)?;
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    resolve_ui_scopes(body, scope, component_symbols)?;
                }
            }
            UiNode::Let { value, body, .. } => {
                resolve_chunk_scopes(value, scope);
                resolve_ui_scopes(body, scope, component_symbols)?;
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
                resolve_ui_scopes(body, scope, component_symbols)?;
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                resolve_chunk_scopes(cond, scope);
                resolve_ui_scopes(then_branch, scope, component_symbols)?;
                resolve_ui_scopes(else_branch, scope, component_symbols)?;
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
                // Support aliased generic imports like `use generic.{Button as Btn}; <Btn>`
                if let Some(prim) = name.strip_prefix("generic::").map(str::to_string) {
                    if is_portable_primitive(&prim) {
                        for sref in style_ref.iter_mut().chain(extra_styles.iter_mut()) {
                            if let Some(resolved) = scope.get(sref.name.as_str()) {
                                sref.name = resolved.clone();
                            }
                            for arg in &mut sref.args {
                                resolve_chunk_scopes(arg, scope);
                            }
                        }
                        let attrs = std::mem::take(props)
                            .into_iter()
                            .map(|(k, mut v)| {
                                resolve_chunk_scopes(&mut v, scope);
                                AttrBinding { name: k, value: v }
                            })
                            .collect();
                        let mut evs = std::mem::take(events);
                        for ev in &mut evs {
                            resolve_chunk_scopes(&mut ev.handler, scope);
                        }
                        let mut kids = std::mem::take(children);
                        resolve_ui_scopes(&mut kids, scope, component_symbols)?;
                        *node = UiNode::Element {
                            tag: prim,
                            style_ref: style_ref.take(),
                            extra_styles: std::mem::take(extra_styles),
                            attrs,
                            events: evs,
                            children: kids,
                        };
                        continue;
                    }
                }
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
                resolve_ui_scopes(children, scope, component_symbols)?;
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    resolve_chunk_scopes(&mut ev.handler, scope);
                }
            }
            UiNode::SlotFill { children, .. } => {
                resolve_ui_scopes(children, scope, component_symbols)?;
            }
            _ => {}
        }
    }
    Ok(())
}

mod tests_dsl;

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

    fn consume_keyword(&mut self, kw: &str) -> bool {
        self.skip_ws();
        if self.peek_str(kw) {
            let after = self.pos + kw.len();
            let boundary = self.src[after..]
                .chars()
                .next()
                .map(|c| !c.is_alphanumeric() && c != '_' && c != '-')
                .unwrap_or(true);
            if boundary {
                for _ in kw.chars() {
                    self.advance();
                }
                return true;
            }
        }
        false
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
        let mut signals = Vec::new();
        let mut derived_signals = Vec::new();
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
                "type" => match self.parse_type_def()? {
                    Ok(schema) => schemas.push(schema),
                    Err(en) => enums.push(en),
                },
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
                "signal" => {
                    let (decl, is_derived) = self.parse_signal_decl()?;
                    if is_derived {
                        derived_signals.push(decl);
                    } else {
                        signals.push(decl);
                    }
                }
                "fun" => functions.push(self.parse_fun_def()?),
                "widget" => widgets.push(self.parse_widget_def()?),
                "port" => ports.push(self.parse_port_def(false)?),
                "pack" => ports.push(self.parse_port_def(true)?),
                "source" => sources.push(self.parse_source()?),
                "component" => components.push(self.parse_component(&mut tests)?),
                "test" => tests.push(self.parse_test_def(None)?),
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
            signals,
            derived_signals,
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
            if map.insert(k.clone(), v).is_some() {
                return self.err(format!("duplicate test argument or field `{k}`"));
            }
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
                if map.insert(k.clone(), v).is_some() {
                    return self.err(format!("duplicate test argument or field `{k}`"));
                }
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
        Ok(EnumDef {
            name,
            variants,
            variant_payloads: std::collections::BTreeMap::new(),
        })
    }

    /// Unified `type` declaration:
    /// - Record: `type Todo { id: ID, title: String }` -> `Ok(SchemaDef)`
    /// - Union / Enum: `type LoadError = Offline | Unauthorized(reason: String)` -> `Err(EnumDef)`
    fn parse_type_def(&mut self) -> Result<Result<SchemaDef, EnumDef>, CompileError> {
        let name = self.parse_ident()?;
        self.skip_ws();
        if self.peek_ws_char() == Some('{') {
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
            return Ok(Ok(SchemaDef { name, fields }));
        }
        self.expect_str("=")?;
        let _ = self.consume_str("|");
        let mut variants = Vec::new();
        let mut variant_payloads = std::collections::BTreeMap::new();
        loop {
            let vname = self.parse_ident()?;
            variants.push(vname.clone());
            if self.consume_str("(") {
                let mut fields = Vec::new();
                let mut idx = 0usize;
                loop {
                    self.skip_ws();
                    if self.consume_str(")") {
                        break;
                    }
                    let save = (self.pos, self.line, self.col);
                    let first = self.parse_ident()?;
                    if self.consume_str(":") {
                        let ty = self.parse_type_expr()?;
                        fields.push(FieldDef { name: first, ty });
                    } else {
                        self.pos = save.0;
                        self.line = save.1;
                        self.col = save.2;
                        let ty = self.parse_type_expr()?;
                        let fname = if idx == 0 {
                            "value".to_string()
                        } else {
                            format!("_{}", idx)
                        };
                        fields.push(FieldDef { name: fname, ty });
                    }
                    idx += 1;
                    if !self.consume_str(",") {
                        self.expect_str(")")?;
                        break;
                    }
                }
                if !fields.is_empty() {
                    variant_payloads.insert(vname, fields);
                }
            }
            if !self.consume_str("|") {
                break;
            }
        }
        Ok(Err(EnumDef {
            name,
            variants,
            variant_payloads,
        }))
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
            provider_pack: None,
            slots: None,
            doc: None,
            style_groups: Vec::new(),
            allowed_styles: None,
        })
    }

    fn parse_version_literal(&mut self) -> Result<Version, CompileError> {
        self.skip_ws();
        let raw = if self.peek() == Some('"') {
            self.parse_raw_string()?
        } else {
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '.' {
                    self.pos += c.len_utf8();
                } else {
                    break;
                }
            }
            self.src[start..self.pos].to_string()
        };
        Version::parse(&raw)
            .ok_or_else(|| self.err_val(format!("invalid version literal '{}'", raw)))
    }

    fn err_val(&self, message: impl Into<String>) -> CompileError {
        let mut line = 1;
        let mut col = 1;
        for ch in self.src[..self.pos.min(self.src.len())].chars() {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        CompileError {
            message: message.into(),
            line,
            col,
        }
    }

    fn parse_optional_availability(&mut self) -> Result<Availability, CompileError> {
        self.skip_ws();
        if !self.consume_str("@available") {
            return Ok(Availability::default());
        }
        self.expect_str("(")?;
        let mut avail = Availability::default();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            // Shorthand: `@available(17.0)` == `@available(since: 17.0)`
            if self.peek().is_some_and(|c| c.is_ascii_digit() || c == '"') {
                avail.since = Some(self.parse_version_literal()?);
                let _ = self.consume_str(",");
                continue;
            }
            let key = self.parse_ident()?;
            self.expect_str(":")?;
            match key.as_str() {
                "since" | "min" | "min_version" => {
                    avail.since = Some(self.parse_version_literal()?);
                }
                "deprecated" => {
                    avail.deprecated = Some(self.parse_version_literal()?);
                }
                "removed" | "max" | "max_version" => {
                    avail.removed = Some(self.parse_version_literal()?);
                }
                "note" | "message" => {
                    avail.note = Some(self.parse_raw_string()?);
                }
                other => {
                    return self.err(format!(
                        "unknown @available field '{}' (expected since, deprecated, removed, or note)",
                        other
                    ));
                }
            }
            let _ = self.consume_str(",");
        }
        Ok(avail)
    }

    fn parse_port_def(&mut self, is_pack: bool) -> Result<PortDef, CompileError> {
        let name = self.parse_ident()?;
        let mut for_target = None;
        let mut compatible_targets = Vec::new();
        if is_pack && self.consume_word("for") {
            self.skip_ws();
            if self.consume_str("[") {
                loop {
                    self.skip_ws();
                    if self.consume_str("]") {
                        break;
                    }
                    compatible_targets.push(self.parse_ident()?);
                    let _ = self.consume_str(",");
                }
                for_target = compatible_targets.first().cloned();
            } else {
                let t = self.parse_ident()?;
                compatible_targets.push(t.clone());
                for_target = Some(t);
            }
        }
        self.expect_str("{")?;
        let mut port = PortDef {
            name,
            kind: if is_pack { "pack".into() } else { "target".into() },
            for_target,
            compatible_targets,
            form: "desktop".into(),
            ..Default::default()
        };
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let avail = self.parse_optional_availability()?;
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "form" => {
                    self.expect_str(":")?;
                    port.form = self.parse_ident()?;
                    let _ = self.consume_str(";");
                }
                "default_version" => {
                    self.expect_str(":")?;
                    port.default_version = Some(self.parse_version_literal()?);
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
                "protocols" => {
                    self.expect_str(":")?;
                    self.expect_str("[")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("]") {
                            break;
                        }
                        port.protocols.push(self.parse_ident()?);
                        let _ = self.consume_str(",");
                    }
                    let _ = self.consume_str(";");
                }
                "global" => {
                    let sub = self.parse_ident()?;
                    match sub.as_str() {
                        "property" => {
                            let decl = self.parse_state_decl()?;
                            let default_val = decl.default.as_ref().and_then(|ch| {
                                if let Some(Op::PushConst(v)) = ch.ops.first() {
                                    Some(v.clone())
                                } else {
                                    None
                                }
                            });
                            port.global_props.push(PortComponentProp {
                                name: decl.name,
                                ty: decl.ty,
                                required: decl.default.is_none(),
                                default: default_val,
                                doc: None,
                                availability: avail,
                            });
                        }
                        "event" => {
                            let ev = self.parse_event_decl()?;
                            port.global_events.push(PortComponentEvent {
                                name: ev.name,
                                params: ev.params,
                                doc: None,
                                availability: avail,
                            });
                        }
                        other => {
                            return self.err(format!(
                                "expected 'property' or 'event' after 'global', got '{}'",
                                other
                            ))
                        }
                    }
                }
                "style_type" => {
                    let tname = self.parse_ident()?;
                    self.expect_str("=")?;
                    let schema = self.parse_style_value_schema()?;
                    let _ = self.consume_str(";");
                    port.style_types.insert(tname, schema);
                }
                "style_group" => {
                    let gname = self.parse_ident()?;
                    if !avail.is_unbounded() {
                        port.style_group_availability
                            .insert(gname.clone(), avail.clone());
                    }
                    self.expect_str("{")?;
                    let mut group = std::collections::BTreeMap::new();
                    loop {
                        self.skip_ws();
                        if self.consume_str("}") {
                            break;
                        }
                        let prop_avail = self.parse_optional_availability()?;
                        let prop = self.parse_ident()?;
                        self.expect_str(":")?;
                        let schema = self.parse_style_value_schema()?;
                        let _ = self.consume_str(";");
                        let _ = self.consume_str(",");
                        if !prop_avail.is_unbounded() {
                            port.style_availability
                                .insert(format!("{}::{}", gname, prop), prop_avail.clone());
                            port.style_availability
                                .entry(prop.clone())
                                .or_insert(prop_avail);
                        }
                        group.insert(prop, schema);
                    }
                    port.style_groups.insert(gname, group);
                }
                "provides" => {
                    let group = self.parse_ident()?;
                    match group.as_str() {
                        "component" => {
                            let mut comp = self.parse_port_component_def()?;
                            if !avail.is_unbounded() {
                                comp.availability = avail.intersect(&comp.availability);
                            }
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

    fn parse_style_unit_token(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        if self.peek_str("\"") {
            return self.parse_raw_string();
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '%' || c == '-' || c == '_' {
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            self.err("expected style unit token")
        } else {
            Ok(self.src[start..self.pos].to_string())
        }
    }

    fn parse_schema_atom(&mut self) -> Result<(String, bool), CompileError> {
        self.skip_ws();
        if self.peek_str("\"") {
            return Ok((self.parse_raw_string()?, true));
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '%' || c == '.' {
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            self.err("expected style value schema")
        } else {
            Ok((self.src[start..self.pos].to_string(), false))
        }
    }

    fn parse_style_value_schema(&mut self) -> Result<StyleValueSchema, CompileError> {
        self.skip_ws();
        if self.consume_str("[") {
            let mut vals = Vec::new();
            loop {
                self.skip_ws();
                if self.consume_str("]") {
                    break;
                }
                let (atom, _) = self.parse_schema_atom()?;
                vals.push(atom);
                let _ = self.consume_str(",");
            }
            return Ok(StyleValueSchema::Enum(vals));
        }

        let (first, was_quoted) = self.parse_schema_atom()?;
        self.skip_ws();

        // Check `dimension(px, rem, %)` or `number(0..1)`
        if !was_quoted && first == "dimension" {
            let mut units = Vec::new();
            if self.consume_str("(") {
                loop {
                    self.skip_ws();
                    if self.consume_str(")") {
                        break;
                    }
                    units.push(self.parse_style_unit_token()?);
                    let _ = self.consume_str(",");
                }
            }
            return Ok(StyleValueSchema::Dimension { units });
        }
        if !was_quoted && first == "number" {
            let mut min = None;
            let mut max = None;
            if self.consume_str("(") {
                self.skip_ws();
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == ')' {
                        break;
                    }
                    self.advance();
                }
                let range_str = self.src[start..self.pos].trim();
                self.expect_str(")")?;
                if let Some((lo, hi)) = range_str.split_once("..") {
                    let lo = lo.trim();
                    let hi = hi.trim();
                    if !lo.is_empty() {
                        min = Some(lo.parse::<f64>().map_err(|_| CompileError {
                            message: format!("invalid number range min '{}'", lo),
                            line: self.line,
                            col: self.col,
                        })?);
                    }
                    if !hi.is_empty() {
                        max = Some(hi.parse::<f64>().map_err(|_| CompileError {
                            message: format!("invalid number range max '{}'", hi),
                            line: self.line,
                            col: self.col,
                        })?);
                    }
                }
            }
            return Ok(StyleValueSchema::Number { min, max });
        }

        // Check enum union: `solid | dashed | dotted`
        if self.peek_str("|") && !self.peek_str("||") {
            let mut vals = vec![first];
            while self.peek_str("|") && !self.peek_str("||") {
                self.advance();
                let (next_atom, _) = self.parse_schema_atom()?;
                vals.push(next_atom);
                self.skip_ws();
            }
            return Ok(StyleValueSchema::Enum(vals));
        }

        if was_quoted {
            return Ok(StyleValueSchema::Enum(vec![first]));
        }

        match first.as_str() {
            "any" => Ok(StyleValueSchema::Any),
            "color" => Ok(StyleValueSchema::Color),
            "string" => Ok(StyleValueSchema::String),
            _ => Ok(StyleValueSchema::Named(first)),
        }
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
        let mut style_groups = Vec::new();
        let mut styles = std::collections::BTreeMap::new();
        let mut style_availability = std::collections::BTreeMap::new();
        let mut omit_styles = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let item_avail = self.parse_optional_availability()?;
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "doc" => {
                    self.expect_str(":")?;
                    doc = Some(self.parse_raw_string()?);
                    let _ = self.consume_str(";");
                }
                "styles" => {
                    self.expect_str(":")?;
                    self.expect_str("[")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("]") {
                            break;
                        }
                        style_groups.push(self.parse_ident()?);
                        let _ = self.consume_str(",");
                    }
                    let _ = self.consume_str(";");
                }
                "style" => {
                    let pname = self.parse_ident()?;
                    self.expect_str(":")?;
                    let schema = self.parse_style_value_schema()?;
                    let _ = self.consume_str(";");
                    if !item_avail.is_unbounded() {
                        style_availability.insert(pname.clone(), item_avail);
                    }
                    styles.insert(pname, schema);
                }
                "omit_styles" => {
                    self.expect_str(":")?;
                    self.expect_str("[")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("]") {
                            break;
                        }
                        omit_styles.push(self.parse_ident()?);
                        let _ = self.consume_str(",");
                    }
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
                        availability: item_avail,
                    });
                }
                "event" => {
                    let ev = self.parse_event_decl()?;
                    events.push(PortComponentEvent {
                        name: ev.name,
                        params: ev.params,
                        doc: None,
                        availability: item_avail,
                    });
                }
                "slot" => {
                    saw_slot_decl = true;
                    let sname = self.parse_ident()?;
                    if sname == "default" {
                        allows_default_slot = true;
                    } else if sname == "none" {
                        allows_default_slot = false;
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
            style_groups,
            styles,
            omit_styles,
            availability: Availability::default(),
            style_availability,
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
            if !(self.consume_str(".") || self.consume_str("::")) {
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
        if ident == "Target" && self.consume_str(".") {
            let member = self.parse_ident()?;
            return match member.as_str() {
                "port" | "pack" | "form" | "scheme" => {
                    let negated = if self.consume_str("==") {
                        false
                    } else if self.consume_str("!=") {
                        true
                    } else {
                        return self.err(format!("expected '==' or '!=' after 'Target.{}'", member));
                    };
                    let val = if self.peek_ws_char() == Some('"') {
                        self.parse_raw_string()?
                    } else {
                        self.parse_ident()?
                    };
                    let pred = match member.as_str() {
                        "port" => TargetPredicate::Port(val),
                        "pack" => TargetPredicate::Pack(val),
                        "form" => TargetPredicate::Form(val),
                        "scheme" => TargetPredicate::Scheme(val),
                        _ => unreachable!(),
                    };
                    Ok(if negated {
                        TargetPredicate::Not(Box::new(pred))
                    } else {
                        pred
                    })
                }
                "supports" => {
                    self.expect_str("(")?;
                    let val = if self.peek_ws_char() == Some('"') {
                        self.parse_raw_string()?
                    } else {
                        self.parse_ident()?
                    };
                    self.expect_str(")")?;
                    Ok(TargetPredicate::Supports(val))
                }
                "width" => {
                    if self.consume_str("<=") {
                        let n = self.parse_u32_px()?;
                        Ok(TargetPredicate::WidthLt(n.saturating_add(1)))
                    } else if self.consume_str("<") {
                        let n = self.parse_u32_px()?;
                        Ok(TargetPredicate::WidthLt(n))
                    } else if self.consume_str(">=") {
                        let n = self.parse_u32_px()?;
                        Ok(TargetPredicate::WidthGte(n))
                    } else if self.consume_str(">") {
                        let n = self.parse_u32_px()?;
                        Ok(TargetPredicate::WidthGte(n.saturating_add(1)))
                    } else {
                        self.err("expected '<', '<=', '>', or '>=' after 'Target.width'")
                    }
                }
                "version" => {
                    if self.consume_str(">=") {
                        let v = self.parse_version_literal()?;
                        Ok(TargetPredicate::VersionGte(v))
                    } else if self.consume_str("<") {
                        let v = self.parse_version_literal()?;
                        Ok(TargetPredicate::VersionLt(v))
                    } else {
                        self.err("expected '>=' or '<' after 'Target.version'")
                    }
                }
                other => self.err(format!(
                    "unknown Target predicate field '{}' (expected port, pack, form, scheme, width, version, or supports(...))",
                    other
                )),
            };
        }
        match ident.as_str() {
            "port" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                let pred = if self.consume_str(">=") {
                    let ver = self.parse_version_literal()?;
                    TargetPredicate::And(
                        Box::new(TargetPredicate::Port(v)),
                        Box::new(TargetPredicate::VersionGte(ver)),
                    )
                } else if self.consume_str("<") {
                    let ver = self.parse_version_literal()?;
                    TargetPredicate::And(
                        Box::new(TargetPredicate::Port(v)),
                        Box::new(TargetPredicate::VersionLt(ver)),
                    )
                } else {
                    TargetPredicate::Port(v)
                };
                self.expect_str(")")?;
                Ok(pred)
            }
            "pack" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                let pred = if self.consume_str(">=") {
                    let ver = self.parse_version_literal()?;
                    TargetPredicate::And(
                        Box::new(TargetPredicate::Pack(v.clone())),
                        Box::new(TargetPredicate::PackVersionGte(v, ver)),
                    )
                } else if self.consume_str("<") {
                    let ver = self.parse_version_literal()?;
                    TargetPredicate::And(
                        Box::new(TargetPredicate::Pack(v.clone())),
                        Box::new(TargetPredicate::PackVersionLt(v, ver)),
                    )
                } else {
                    TargetPredicate::Pack(v)
                };
                self.expect_str(")")?;
                Ok(pred)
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
            "version" => {
                if self.consume_str(">=") {
                    let v = self.parse_version_literal()?;
                    Ok(TargetPredicate::VersionGte(v))
                } else if self.consume_str("<") {
                    let v = self.parse_version_literal()?;
                    Ok(TargetPredicate::VersionLt(v))
                } else {
                    self.err("expected '>=' or '<' after 'version'")
                }
            }
            other => {
                if self.consume_str(">=") {
                    let v = self.parse_version_literal()?;
                    Ok(TargetPredicate::And(
                        Box::new(TargetPredicate::Port(other.to_string())),
                        Box::new(TargetPredicate::VersionGte(v)),
                    ))
                } else if self.consume_str("<") {
                    let v = self.parse_version_literal()?;
                    Ok(TargetPredicate::And(
                        Box::new(TargetPredicate::Port(other.to_string())),
                        Box::new(TargetPredicate::VersionLt(v)),
                    ))
                } else {
                    Ok(TargetPredicate::Named(other.to_string()))
                }
            }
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

    fn parse_component(&mut self, tests: &mut Vec<TestDef>) -> Result<ComponentDef, CompileError> {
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
                "test" => tests.push(self.parse_test_def(Some(&name))?),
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
                "render" => {
                    if self.consume_str("(") {
                        self.expect_str(")")?;
                    }
                    self.expect_str("{")?;
                    render = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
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
            // Support direct pseudo-state shorthand `:hover { ... }`, `:focus { ... }`,
            // `:focus-visible { ... }`, `:active { ... }`, `:disabled { ... }` inside style blocks.
            if self.peek_str(":") && !self.peek_str("::") {
                self.advance();
                let st_name = self.parse_ident()?;
                self.expect_str("{")?;
                let rule_props = self.parse_style_props_until_brace()?;
                state_rules.push(StateStyleRule {
                    state: st_name,
                    props: rule_props,
                });
                continue;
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
            // Support direct `let x = expr;` bindings inside render / for / if / when blocks
            // without requiring an extra `{ ... }` wrapper.
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "let" {
                    if let Ok(var_name) = self.parse_ident() {
                        self.skip_ws();
                        if self.peek_str("=") && !self.peek_str("==") && !self.peek_str("=>") {
                            self.advance();
                            let value = self.parse_expr_chunk()?;
                            let _ = self.consume_str(";");
                            let rest = self.parse_ui_nodes_until(stop)?;
                            nodes.push(UiNode::Let {
                                name: var_name,
                                value,
                                body: rest,
                            });
                            break;
                        }
                    }
                }
            }
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;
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

    fn parse_attr_name(&mut self) -> Result<String, CompileError> {
        let mut name = self.parse_ident()?;
        // Support namespaced attributes like `yuai:label`, `yuai:test-id`, `yuai:focus-trap`
        if self.peek_str(":") && !self.peek_str("::") {
            self.advance();
            let sub = self.parse_ident()?;
            name.push(':');
            name.push_str(&sub);
        }
        Ok(name)
    }

    fn parse_colon_path(&mut self) -> Result<String, CompileError> {
        let mut name = self.parse_ident()?;
        while self.peek_str("::") {
            self.advance();
            self.advance();
            let seg = self.parse_ident()?;
            name.push_str("::");
            name.push_str(&seg);
        }
        Ok(name)
    }

    fn parse_closing_tag_name(&mut self) -> Result<String, CompileError> {
        let mut name = self.parse_ident()?;
        loop {
            if self.peek_str(".") {
                self.advance();
                let seg = self.parse_ident()?;
                name.push_str("::");
                name.push_str(&seg);
            } else if self.peek_str("::") {
                self.advance();
                self.advance();
                let seg = self.parse_ident()?;
                name.push_str("::");
                name.push_str(&seg);
            } else {
                break;
            }
        }
        Ok(name)
    }

    fn parse_element(&mut self) -> Result<UiNode, CompileError> {
        self.expect_str("<")?;
        let first_seg = self.parse_ident()?;
        let mut raw_segs: Vec<(String, Vec<Chunk>, bool)> = vec![(first_seg, Vec::new(), false)];
        let mut dot_seg_count = 1usize;

        // Dot-separated namespace path: `<ios.NavigationStack::shell>`, `<web.div::card>`, `<a.b.Hero>`
        while self.peek_str(".") {
            self.advance();
            let next_seg = self.parse_ident()?;
            raw_segs.push((next_seg, Vec::new(), false));
            dot_seg_count += 1;
        }

        // Parse `::segment[(args)]` style segments (and legacy `::` namespace paths for backwards compatibility).
        while self.peek_str("::") {
            self.advance();
            self.advance();
            let next_seg = self.parse_ident()?;
            let mut args = Vec::new();
            let mut had_parens = false;
            if self.peek_str("(") {
                had_parens = true;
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
            raw_segs.push((next_seg, args, had_parens));
        }

        // Split between tag path and style refs:
        // If dot-separated namespace segments were written (`<ios.NavigationStack::shell>` or `<web.div::card>`),
        // the dot segments are unambiguously the tag name and every `::` segment is a style ref.
        // Otherwise fall back to legacy `::` namespace prefix detection.
        let mut tag_seg_count = dot_seg_count;
        if dot_seg_count == 1
            && raw_segs[0]
                .0
                .chars()
                .next()
                .map(|c| c.is_lowercase())
                .unwrap_or(false)
        {
            while tag_seg_count < raw_segs.len() {
                let (ref seg, _, had_parens) = raw_segs[tag_seg_count];
                if had_parens {
                    break;
                }
                if seg
                    .chars()
                    .next()
                    .map(|c| c.is_uppercase())
                    .unwrap_or(false)
                {
                    tag_seg_count += 1;
                    break;
                }
                // Lookahead: if a later segment is uppercase (e.g. `a::b::Hero`), keep consuming namespace segments
                let later_upper = raw_segs[tag_seg_count + 1..].iter().any(|(s, _, hp)| {
                    !*hp && s.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
                });
                if later_upper {
                    tag_seg_count += 1;
                } else {
                    break;
                }
            }
        }

        let tag = raw_segs[..tag_seg_count]
            .iter()
            .map(|(s, _, _)| s.as_str())
            .collect::<Vec<_>>()
            .join("::");
        let mut style_ref = None;
        let mut extra_styles = Vec::new();
        for (name, args, _) in raw_segs[tag_seg_count..].iter().cloned() {
            let sref = StyleRef { name, args };
            if style_ref.is_none() {
                style_ref = Some(sref);
            } else {
                extra_styles.push(sref);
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
        let generic_base = tag.strip_prefix("generic::").unwrap_or(&tag);
        let is_slot_fill = tag == "Slot";
        let is_component = !is_slot_fill
            && last_seg
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            && !is_portable_primitive(generic_base);

        loop {
            self.skip_ws();
            if self.peek_str("/>") || self.peek_str(">") {
                break;
            }
            let attr_name = self.parse_attr_name()?;
            self.skip_ws();

            if attr_name == "bind" && !is_component {
                self.expect_str("=")?;
                self.expect_str("{")?;
                let var_name = self.parse_ident()?;
                self.expect_str("}")?;
                let is_bool_control = matches!(generic_base, "Checkbox" | "Toggle");
                let value_attr = if is_bool_control { "checked" } else { "value" };
                let event_name = if is_bool_control || generic_base == "Select" {
                    "change"
                } else {
                    "input"
                };
                attrs.push(AttrBinding {
                    name: value_attr.to_string(),
                    value: Chunk {
                        ops: vec![Op::LoadVar(var_name.clone())],
                    },
                });
                events.push(EventBinding {
                    event: event_name.to_string(),
                    params: vec!["event".to_string()],
                    handler: Chunk {
                        ops: vec![Op::LoadVar("event".to_string()), Op::StoreState(var_name)],
                    },
                });
            } else if attr_name.starts_with("on")
                && attr_name.len() > 2
                && attr_name.chars().nth(2).unwrap().is_uppercase()
            {
                self.expect_str("=")?;
                self.skip_ws();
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
                let value = if self.consume_str("=") {
                    self.skip_ws();
                    if self.peek_str("\"") {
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
                    }
                } else {
                    // Boolean shorthand attribute (e.g. `<web::details open>` or `<web::input disabled />`)
                    Chunk {
                        ops: vec![Op::PushConst(Value::Bool(true))],
                    }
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
        let children = self.parse_ui_nodes_until("</")?;
        self.expect_str("</")?;
        let close_name = self.parse_closing_tag_name()?;
        self.expect_str(">")?;

        // Reconcile closing tag with `raw_segs` (e.g. `<web::div::card>...</web::div>` vs `<li::item(x)>...</li>`)
        let close_parts: Vec<&str> = close_name.split("::").collect();
        let close_matches_prefix = close_parts.len() <= raw_segs.len()
            && close_parts
                .iter()
                .enumerate()
                .all(|(i, p)| raw_segs[i].0 == *p && (i == 0 || !raw_segs[i].2));
        if !close_matches_prefix {
            return self.err(format!(
                "mismatched closing tag '</{}>' for opening tag '<{}>'",
                close_name, tag
            ));
        }

        let close_parts_len = close_parts.len();
        let (final_style_ref, final_extra_styles) = if close_parts_len != tag_seg_count {
            let mut sr = None;
            let mut ex = Vec::new();
            for (name, args, _) in raw_segs[close_parts_len..].iter().cloned() {
                let sref = StyleRef { name, args };
                if sr.is_none() {
                    sr = Some(sref);
                } else {
                    ex.push(sref);
                }
            }
            (sr, ex)
        } else {
            (style_ref, extra_styles)
        };
        let final_tag = close_name;

        if final_tag == "slot" {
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
                name: final_tag,
                style_ref: final_style_ref,
                extra_styles: final_extra_styles,
                props,
                events,
                children,
            })
        } else {
            Ok(UiNode::Element {
                tag: final_tag,
                style_ref: final_style_ref,
                extra_styles: final_extra_styles,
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

    /// Compiles `when expr { pat => expr_or_block ... }` and `when target { pred => expr ... }`
    /// in expression position, pure `fun`s, or event handlers.
    fn compile_when_expr(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        let save_target = (self.pos, self.line, self.col);
        if let Ok(kw) = self.parse_ident() {
            if kw == "target" && self.peek_ws_char() == Some('{') {
                self.expect_str("{")?;
                let mut end_jumps = Vec::new();
                loop {
                    self.skip_ws();
                    if self.consume_str("}") {
                        break;
                    }
                    let save_wild = (self.pos, self.line, self.col);
                    let is_wild = self
                        .parse_ident()
                        .map(|id| id == "_")
                        .unwrap_or(false)
                        && self.peek_ws_char() == Some('=');
                    if !is_wild {
                        self.pos = save_wild.0;
                        self.line = save_wild.1;
                        self.col = save_wild.2;
                    }
                    let cond = if is_wild {
                        None
                    } else {
                        Some(self.parse_expr_chunk()?)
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

                    if let Some(cond_chunk) = cond {
                        Self::append_chunk(chunk, cond_chunk);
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
                    } else {
                        if body.ops.is_empty() {
                            chunk.ops.push(Op::PushConst(Value::Null));
                        } else {
                            Self::append_chunk(chunk, body);
                        }
                        end_jumps.push(chunk.ops.len());
                        chunk.ops.push(Op::Jump(0));
                    }
                }
                chunk.ops.push(Op::PushConst(Value::Null));
                let end = chunk.ops.len();
                for j in end_jumps {
                    chunk.ops[j] = Op::Jump(end);
                }
                return Ok(());
            }
        }
        self.pos = save_target.0;
        self.line = save_target.1;
        self.col = save_target.2;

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
                    // Matches enum/string, tagged union map, OR Signal via Op::IsVariant
                    chunk.ops.push(Op::LoadVar(tmp_name.clone()));
                    chunk.ops.push(Op::IsVariant(name.clone()));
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
                    let save_if = (self.pos, self.line, self.col);
                    if let Ok(next_kw) = self.parse_ident() {
                        if next_kw == "if" {
                            vec![self.parse_if_ui()?]
                        } else {
                            self.pos = save_if.0;
                            self.line = save_if.1;
                            self.col = save_if.2;
                            self.expect_str("{")?;
                            let nodes = self.parse_ui_nodes_until("}")?;
                            self.expect_str("}")?;
                            nodes
                        }
                    } else {
                        self.pos = save_if.0;
                        self.line = save_if.1;
                        self.col = save_if.2;
                        self.expect_str("{")?;
                        let nodes = self.parse_ui_nodes_until("}")?;
                        self.expect_str("}")?;
                        nodes
                    }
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
            } else if self.consume_keyword("is") {
                let variant = self.parse_ident()?;
                chunk.ops.push(Op::IsVariant(variant));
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
            } else {
                let save = (self.pos, self.line, self.col);
                self.skip_ws();
                let is_ui_tag = self.peek_str("<")
                    && self
                        .src
                        .as_bytes()
                        .get(self.pos + 1)
                        .map(|b| b.is_ascii_uppercase() || *b == b'/')
                        .unwrap_or(false);
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                if !is_ui_tag && self.consume_str("<") {
                    self.compile_add(chunk)?;
                    chunk.ops.push(Op::Lt);
                } else if self.consume_str(">") {
                    self.compile_add(chunk)?;
                    chunk.ops.push(Op::Gt);
                } else {
                    break;
                }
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
            } else if first == "Target" && self.peek_str(".") {
                self.advance();
                let member = self.parse_ident()?;
                if member == "supports" && self.consume_str("(") {
                    self.compile_ternary(chunk)?;
                    self.expect_str(")")?;
                    chunk.ops.push(Op::TargetSupports);
                    parsed_special = true;
                } else if matches!(member.as_str(), "port" | "form" | "scheme" | "width" | "version") {
                    chunk.ops.push(Op::LoadTargetField(member));
                    parsed_special = true;
                } else {
                    return self.err(format!(
                        "unknown Target property '{}' (expected port, form, scheme, width, version, or supports(...))",
                        member
                    ));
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
            "emit" => {
                let ev_name = self.parse_ident()?;
                let mut arg_count = 0usize;
                if self.consume_str("(") {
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
                }
                chunk.ops.push(Op::EmitEvent {
                    event: ev_name.to_lowercase(),
                    arg_count,
                });
                chunk.ops.push(Op::PushConst(Value::Null));
            }
            _ => {
                if self.peek_ws_char() == Some('(') {
                    let is_upper = ident
                        .chars()
                        .next()
                        .map(|c| c.is_uppercase())
                        .unwrap_or(false);
                    if is_upper {
                        // Tagged union variant constructor: `Unauthorized("expired")` or `Http(code: 500, message: "boom")`
                        let save_args = (self.pos, self.line, self.col);
                        if let Ok(args) = self.parse_named_args() {
                            if !args.is_empty() {
                                chunk.ops.push(Op::PushConst(Value::String("variant".into())));
                                chunk.ops.push(Op::PushConst(Value::String(ident)));
                                chunk.ops.push(Op::PushConst(Value::String("value".into())));
                                let n = args.len();
                                for (k, mut arg_chunk) in args {
                                    chunk.ops.push(Op::PushConst(Value::String(k)));
                                    let offset = chunk.ops.len();
                                    for op in &mut arg_chunk.ops {
                                        match op {
                                            Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                            _ => {}
                                        }
                                    }
                                    chunk.ops.append(&mut arg_chunk.ops);
                                }
                                chunk.ops.push(Op::MakeMap(n));
                                chunk.ops.push(Op::MakeMap(2));
                                return Ok(());
                            }
                        }
                        self.pos = save_args.0;
                        self.line = save_args.1;
                        self.col = save_args.2;
                        self.expect_str("(")?;
                        let mut arg_chunks = Vec::new();
                        loop {
                            self.skip_ws();
                            if self.consume_str(")") {
                                break;
                            }
                            let mut ac = Chunk::default();
                            self.compile_ternary(&mut ac)?;
                            arg_chunks.push(ac);
                            if !self.consume_str(",") {
                                self.expect_str(")")?;
                                break;
                            }
                        }
                        if arg_chunks.is_empty() {
                            chunk.ops.push(Op::PushConst(Value::String(ident)));
                        } else {
                            chunk.ops.push(Op::PushConst(Value::String("variant".into())));
                            chunk.ops.push(Op::PushConst(Value::String(ident)));
                            chunk.ops.push(Op::PushConst(Value::String("value".into())));
                            if arg_chunks.len() == 1 {
                                let mut ac = arg_chunks.remove(0);
                                let offset = chunk.ops.len();
                                for op in &mut ac.ops {
                                    match op {
                                        Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                        _ => {}
                                    }
                                }
                                chunk.ops.append(&mut ac.ops);
                            } else {
                                let n = arg_chunks.len();
                                for mut ac in arg_chunks {
                                    let offset = chunk.ops.len();
                                    for op in &mut ac.ops {
                                        match op {
                                            Op::Jump(t) | Op::JumpIfFalse(t) => *t += offset,
                                            _ => {}
                                        }
                                    }
                                    chunk.ops.append(&mut ac.ops);
                                }
                                chunk.ops.push(Op::MakeList(n));
                            }
                            chunk.ops.push(Op::MakeMap(2));
                        }
                        return Ok(());
                    }
                    let save_args = (self.pos, self.line, self.col);
                    if let Ok(args) = self.parse_named_args() {
                        if !args.is_empty() {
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
                            chunk.ops.push(Op::CallBoundCommand {
                                var: ident,
                                arg_names,
                            });
                            return Ok(());
                        }
                    }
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

    fn parse_interpolated_raw_string(&mut self) -> Result<String, CompileError> {
        self.expect_str("\"")?;
        let mut out = String::new();
        let mut interp_depth = 0usize;
        let mut inner_str = false;
        while let Some(c) = self.advance() {
            if interp_depth > 0 {
                if inner_str {
                    if c == '\\' {
                        if let Some(esc) = self.advance() {
                            if esc == '"' {
                                // Support legacy `\"...\"` inside `#{...}`
                                inner_str = false;
                                out.push('"');
                            } else {
                                out.push('\\');
                                out.push(esc);
                            }
                        }
                    } else {
                        out.push(c);
                        if c == '"' {
                            inner_str = false;
                        }
                    }
                } else {
                    match c {
                        '\\' if self.peek() == Some('"') => {
                            self.advance();
                            inner_str = true;
                            out.push('"');
                        }
                        '"' => {
                            inner_str = true;
                            out.push(c);
                        }
                        '{' => {
                            interp_depth += 1;
                            out.push(c);
                        }
                        '}' => {
                            interp_depth -= 1;
                            out.push(c);
                        }
                        other => out.push(other),
                    }
                }
                continue;
            }
            match c {
                '"' => return Ok(out),
                '#' if self.peek() == Some('{') => {
                    self.advance();
                    interp_depth = 1;
                    out.push_str("#{");
                }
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
        let raw = self.parse_interpolated_raw_string()?;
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
            // Balance nested `{...}` and `"..."` inside `#{...}`
            let mut depth = 1usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut end_idx = None;
            for (idx, ch) in after.char_indices() {
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        in_str = false;
                    }
                } else {
                    match ch {
                        '"' => in_str = true,
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end_idx = Some(idx);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let end = end_idx.ok_or_else(|| CompileError {
                message: "unterminated string interpolation '#{...}'".into(),
                line: self.line,
                col: self.col,
            })?;
            let raw_expr = &after[..end];
            let (expr_src, fmt_spec) = split_interp_format(raw_expr);
            let mut sub = Parser::new(expr_src);
            let mut sub_chunk = sub.parse_expr_chunk()?;
            if let Some(spec) = fmt_spec {
                apply_interp_format(&mut sub_chunk, spec);
            }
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

/// Splits an optional trailing `:spec` format specifier from an interpolation expression
/// (e.g. `secs:02`, `temp:.1`, `label:>10`, `label:<10`) without interfering with ternary
/// `cond ? a : b` or map literals `{ k: v }`.
fn split_interp_format(src: &str) -> (&str, Option<&str>) {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut ternary = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut candidate_colon = None;

    for (idx, ch) in src.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '?' if paren == 0 && bracket == 0 && brace == 0 => ternary += 1,
            ':' if paren == 0 && bracket == 0 && brace == 0 => {
                if ternary > 0 {
                    ternary -= 1;
                } else {
                    candidate_colon = Some(idx);
                }
            }
            _ => {}
        }
    }

    if let Some(idx) = candidate_colon {
        let spec = src[idx + 1..].trim();
        if is_valid_format_spec(spec) {
            return (src[..idx].trim_end(), Some(spec));
        }
    }
    (src, None)
}

fn is_valid_format_spec(spec: &str) -> bool {
    if spec.is_empty() {
        return false;
    }
    if let Some(rest) = spec.strip_prefix('.') {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    if let Some(rest) = spec.strip_prefix('0') {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    if let Some(pos) = spec.find(['>', '<']) {
        let fill = &spec[..pos];
        let width = &spec[pos + 1..];
        return fill.chars().count() <= 1
            && !width.is_empty()
            && width.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn apply_interp_format(chunk: &mut Chunk, spec: &str) {
    if let Some(rest) = spec.strip_prefix('.') {
        if let Ok(digits) = rest.parse::<i64>() {
            chunk.ops.push(Op::PushConst(Value::Int(digits)));
            chunk.ops.push(Op::CallMethod {
                name: "toFixed".into(),
                arg_count: 1,
            });
        }
    } else if let Some(rest) = spec.strip_prefix('0') {
        if let Ok(width) = rest.parse::<i64>() {
            chunk.ops.push(Op::PushConst(Value::Int(width)));
            chunk.ops.push(Op::PushConst(Value::String("0".into())));
            chunk.ops.push(Op::CallMethod {
                name: "padStart".into(),
                arg_count: 2,
            });
        }
    } else if let Some(pos) = spec.find(['>', '<']) {
        let align = spec.as_bytes()[pos] as char;
        let fill = if pos == 0 {
            " ".to_string()
        } else {
            spec[..pos].to_string()
        };
        if let Ok(width) = spec[pos + 1..].parse::<i64>() {
            chunk.ops.push(Op::PushConst(Value::Int(width)));
            chunk.ops.push(Op::PushConst(Value::String(fill)));
            chunk.ops.push(Op::CallMethod {
                name: if align == '>' { "padStart" } else { "padEnd" }.into(),
                arg_count: 2,
            });
        }
    }
}
