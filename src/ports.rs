use crate::compiler;
use crate::ir::{Bundle, BundleRequires, PortDef, TargetDef, TargetPredicate, PORTABLE_PRIMITIVES};
use crate::protocol::Target;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Capability set provided by an output port driver (built-in or user-defined).
#[derive(Debug, Clone)]
pub struct PortCapabilities {
    pub name: String,
    pub sample_target: Target,
    pub primitives: BTreeSet<String>,
    pub widgets: BTreeSet<String>,
    pub styles: BTreeSet<String>,
    pub events: BTreeSet<String>,
    pub normalizes: BTreeMap<String, String>,
}

impl PortCapabilities {
    pub fn provides_style(&self, prop: &str) -> bool {
        self.styles.contains(prop)
            || (prop.starts_with("--")
                && (self.name.eq_ignore_ascii_case("web")
                    || self
                        .sample_target
                        .capabilities
                        .iter()
                        .any(|c| c == "css_custom_properties")))
    }

    pub fn provides_event(&self, ev: &str) -> bool {
        self.events.contains(ev)
    }

    pub fn provides_widget(&self, name: &str) -> bool {
        if self.widgets.contains(name) {
            return true;
        }
        if let Some((ns, short)) = name.rsplit_once("::") {
            if ns.eq_ignore_ascii_case(&self.name) && self.widgets.contains(short) {
                return true;
            }
        }
        false
    }

    pub fn provides_primitive(&self, name: &str) -> bool {
        self.primitives.contains(name) || self.normalizes.contains_key(name)
    }

    /// Construct open-ended `PortCapabilities` from a `.yuai` `port` declaration or `.port.json` manifest.
    pub fn from_port_def(def: &PortDef) -> Self {
        let primitives = if def.primitives.is_empty() {
            PORTABLE_PRIMITIVES.iter().map(|s| s.to_string()).collect()
        } else {
            def.primitives.clone()
        };
        let mut widgets = def.widgets.clone();
        for c in &def.components {
            widgets.insert(c.name.clone());
        }
        Self {
            name: def.name.clone(),
            sample_target: Target {
                port: def.name.clone(),
                form: def.form.clone(),
                scheme: "light".into(),
                width: 1280,
                capabilities: def.capabilities.clone(),
            },
            primitives,
            widgets,
            styles: def.styles.clone(),
            events: def.events.clone(),
            normalizes: def.normalizes.clone(),
        }
    }

    /// Export to a serializable `PortDef` (for `.port.json` or `.yuai` codegen).
    pub fn to_port_def(&self) -> PortDef {
        PortDef {
            name: self.name.clone(),
            form: self.sample_target.form.clone(),
            capabilities: self.sample_target.capabilities.clone(),
            primitives: self.primitives.clone(),
            widgets: self.widgets.clone(),
            components: Vec::new(),
            enums: Vec::new(),
            styles: self.styles.clone(),
            events: self.events.clone(),
            normalizes: self.normalizes.clone(),
        }
    }
}

/// Generate a `.yuai` `port` declaration from any `PortDef` (e.g. converted from `.port.json`).
pub fn port_def_to_yuai(def: &PortDef) -> String {
    let mut out = format!("port {} {{\n", def.name);
    out.push_str(&format!("  form: {}\n", def.form));
    if !def.capabilities.is_empty() {
        out.push_str(&format!("  capabilities: [{}]\n", def.capabilities.join(", ")));
    }
    if !def.primitives.is_empty() {
        let items: Vec<&str> = def.primitives.iter().map(String::as_str).collect();
        out.push_str(&format!("  provides primitives {{ {} }}\n", items.join(", ")));
    }
    if !def.widgets.is_empty() {
        let items: Vec<&str> = def.widgets.iter().map(String::as_str).collect();
        out.push_str(&format!("  provides widgets {{ {} }}\n", items.join(", ")));
    }
    for en in &def.enums {
        out.push_str(&format!(
            "  provides enum {} {{ {} }}\n",
            en.name,
            en.variants.join(", ")
        ));
    }
    for comp in &def.components {
        out.push_str(&format!("  provides component {} {{\n", comp.name));
        for p in &comp.properties {
            if let Some(d) = &p.default {
                out.push_str(&format!("    property {} : {} = {}\n", p.name, p.ty, d.to_json()));
            } else if p.required {
                out.push_str(&format!("    property {} : {}\n", p.name, p.ty));
            } else {
                out.push_str(&format!("    property {} : {} = null\n", p.name, p.ty));
            }
        }
        for ev in &comp.events {
            let ps: Vec<String> = ev
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, p.ty))
                .collect();
            out.push_str(&format!("    event {}({})\n", ev.name, ps.join(", ")));
        }
        if comp.slots.default && !comp.slots.named.is_empty() {
            out.push_str("    slot default\n");
        }
        for s in &comp.slots.named {
            out.push_str(&format!("    slot {}\n", s));
        }
        out.push_str("  }\n");
    }
    if !def.styles.is_empty() {
        let items: Vec<&str> = def.styles.iter().map(String::as_str).collect();
        out.push_str(&format!("  provides styles {{ {} }}\n", items.join(", ")));
    }
    if !def.events.is_empty() {
        let items: Vec<&str> = def.events.iter().map(String::as_str).collect();
        out.push_str(&format!("  provides events {{ {} }}\n", items.join(", ")));
    }
    if !def.normalizes.is_empty() {
        out.push_str("  normalizes {\n");
        for (k, v) in &def.normalizes {
            out.push_str(&format!("    {} => {}\n", k, v));
        }
        out.push_str("  }\n");
    }
    out.push_str("}\n");
    out
}

/// Parse a `.port.json` manifest into a `PortDef`.
pub fn port_def_from_json(json: &str) -> Result<PortDef, String> {
    serde_json::from_str(json).map_err(|e| format!("invalid port manifest JSON: {}", e))
}

/// Load external `.port.json` manifests (e.g. shipped by `yuai-target-garnet` or `yuai-target-web`).
pub fn load_port_manifests(paths: &[std::path::PathBuf]) -> Result<Vec<PortDef>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let raw = std::fs::read_to_string(p)
            .map_err(|e| format!("failed to read port manifest '{}': {}", p.display(), e))?;
        out.push(port_def_from_json(&raw)?);
    }
    Ok(out)
}

/// Minimal project config loaded from `yuai.toml` (zero external TOML dependency).
#[derive(Debug, Clone, Default)]
pub struct ProjectConfig {
    pub targets: Vec<String>,
    pub ports: Vec<PortDef>,
}

/// Walk up from `start_path` looking for `yuai.toml` and load its `targets = [...]` and `ports = [...]` manifests.
pub fn discover_project_config(start_path: &std::path::Path) -> ProjectConfig {
    let mut dir = if start_path.is_dir() {
        Some(start_path)
    } else {
        start_path.parent()
    };
    while let Some(d) = dir {
        let cfg_path = d.join("yuai.toml");
        if cfg_path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
                let targets = parse_toml_string_array(&raw, "targets");
                let port_paths: Vec<std::path::PathBuf> = parse_toml_string_array(&raw, "ports")
                    .into_iter()
                    .map(|rel| d.join(rel))
                    .collect();
                let ports = load_port_manifests(&port_paths).unwrap_or_default();
                return ProjectConfig { targets, ports };
            }
        }
        dir = d.parent();
    }
    ProjectConfig::default()
}

fn parse_toml_string_array(raw: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_array = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if !in_array {
            if let Some(rest) = trimmed.strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(after_eq) = rest.strip_prefix('=') {
                    let after_eq = after_eq.trim_start();
                    if let Some(after_br) = after_eq.strip_prefix('[') {
                        in_array = true;
                        extract_quoted_items(after_br, &mut out);
                        if after_br.contains(']') {
                            break;
                        }
                    }
                }
            }
        } else {
            extract_quoted_items(trimmed, &mut out);
            if trimmed.contains(']') {
                break;
            }
        }
    }
    out
}

fn extract_quoted_items(s: &str, out: &mut Vec<String>) {
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == ']' {
            break;
        }
        if c == '"' {
            let mut item = String::new();
            for nc in chars.by_ref() {
                if nc == '"' {
                    break;
                }
                item.push(nc);
            }
            if !item.is_empty() {
                out.push(item);
            }
        }
    }
}

/// Built-in registry of output port capabilities (`web`, `ios`, `macos`, `tui`).
pub fn builtin_port(name: &str) -> Option<PortCapabilities> {
    let portable_styles: &[&str] = &[
        "padding",
        "gap",
        "border",
        "color",
        "background",
        "font-family",
        "font-weight",
        "font-size",
        "line-height",
        "text-align",
        "text-decoration",
        "white-space",
        "text-overflow",
        "display",
        "flex-direction",
        "flex-grow",
        "flex-shrink",
        "flex-basis",
        "align-items",
        "justify-content",
        "overflow",
        "width",
        "height",
        "min-width",
        "min-height",
        "max-width",
        "max-height",
    ];
    let base_events: &[&str] = &["click", "input", "change", "submit"];

    let mut styles: BTreeSet<String> = portable_styles.iter().map(|s| s.to_string()).collect();
    let mut events: BTreeSet<String> = base_events.iter().map(|s| s.to_string()).collect();

    let primitives: BTreeSet<String> = PORTABLE_PRIMITIVES.iter().map(|s| s.to_string()).collect();

    match name.to_lowercase().as_str() {
        "web" => {
            for s in [
                "padding-top", "padding-right", "padding-bottom", "padding-left",
                "padding-inline", "padding-block",
                "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
                "margin-inline", "margin-block",
                "box-sizing", "aspect-ratio", "object-fit", "object-position",
                "position", "top", "right", "bottom", "left", "inset", "visibility",
                "flex", "flex-wrap", "order", "align-self", "align-content",
                "justify-items", "justify-self", "place-items", "place-content", "row-gap", "column-gap",
                "grid", "grid-template-columns", "grid-template-rows", "grid-template-areas",
                "grid-column", "grid-row", "grid-area",
                "border-width", "border-style", "border-color",
                "border-top", "border-right", "border-bottom", "border-left",
                "corner-radius", "border-radius",
                "border-top-left-radius", "border-top-right-radius",
                "border-bottom-right-radius", "border-bottom-left-radius",
                "outline", "outline-width", "outline-style", "outline-color", "outline-offset",
                "overflow-x", "overflow-y", "scroll-behavior", "scrollbar-width", "scrollbar-color",
                "font-style", "font-variant", "font-variant-numeric", "letter-spacing",
                "text-transform", "text-shadow", "word-break", "overflow-wrap", "line-clamp",
                "background-color", "background-image", "background-size", "background-position", "background-repeat",
                "color-scheme", "accent-color", "caret-color",
                "opacity", "box-shadow", "filter", "backdrop-filter", "mix-blend-mode", "clip-path",
                "transform", "transform-origin", "scale", "rotate", "translate",
                "transition", "animation", "z-index",
                "cursor", "pointer-events", "user-select", "touch-action", "appearance",
            ] {
                styles.insert(s.into());
            }
            for e in ["focus", "blur", "key", "keydown", "hover"] {
                events.insert(e.into());
            }
            Some(PortCapabilities {
                name: "web".into(),
                sample_target: Target::web_desktop(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                events,
                normalizes: BTreeMap::new(),
            })
        }
        "ios" => {
            for s in [
                "padding-top", "padding-right", "padding-bottom", "padding-left",
                "padding-horizontal", "padding-vertical",
                "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
                "row-gap", "column-gap",
                "border-color", "border-width", "border-style",
                "border-top", "border-right", "border-bottom", "border-left",
                "corner-radius", "border-radius", "corner-style", "clip-shape",
                "background-color", "tint", "accent-color", "material", "color-scheme", "blend-mode",
                "font-style", "font-design", "font-variant-numeric", "text-style",
                "line-spacing", "letter-spacing", "kerning", "text-transform",
                "line-limit", "truncation-mode", "text-selection",
                "flex", "flex-wrap", "align-self", "grid-template-columns",
                "overflow-x", "overflow-y", "visibility", "aspect-ratio", "object-fit",
                "opacity", "blur", "shadow", "z-index", "offset", "offset-x", "offset-y",
                "scale", "rotation", "transform", "animation", "transition",
                "pointer-events", "control-size", "button-style", "list-style",
                "safe-area", "ignores-safe-area", "haptic", "keyboard-type",
                "autocapitalization", "status-bar-hidden", "hover-effect", "presentation-detents",
            ] {
                styles.insert(s.into());
            }
            for e in ["focus", "blur"] {
                events.insert(e.into());
            }
            Some(PortCapabilities {
                name: "ios".into(),
                sample_target: Target::ios(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                events,
                normalizes: BTreeMap::new(),
            })
        }
        "macos" => {
            for s in [
                "padding-top", "padding-right", "padding-bottom", "padding-left",
                "padding-horizontal", "padding-vertical",
                "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
                "row-gap", "column-gap",
                "border-color", "border-width", "border-style",
                "border-top", "border-right", "border-bottom", "border-left",
                "corner-radius", "border-radius", "corner-style", "clip-shape",
                "background-color", "tint", "accent-color", "material", "window-material", "color-scheme", "blend-mode",
                "font-style", "font-design", "font-variant-numeric", "text-style",
                "line-spacing", "letter-spacing", "kerning", "text-transform",
                "line-limit", "truncation-mode", "text-selection",
                "flex", "flex-wrap", "align-self", "grid-template-columns",
                "overflow-x", "overflow-y", "visibility", "aspect-ratio", "object-fit",
                "opacity", "blur", "shadow", "z-index", "offset", "offset-x", "offset-y",
                "scale", "rotation", "transform", "animation", "transition",
                "pointer-events", "control-size", "button-style", "list-style",
                "safe-area", "ignores-safe-area", "cursor", "focus-ring", "help-tooltip",
            ] {
                styles.insert(s.into());
            }
            for e in ["focus", "blur", "key", "keydown", "hover"] {
                events.insert(e.into());
            }
            Some(PortCapabilities {
                name: "macos".into(),
                sample_target: Target::macos(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                events,
                normalizes: BTreeMap::new(),
            })
        }
        "tui" => {
            for s in [
                "font-style", "dim", "blink", "reversed", "hidden",
                "border-style", "border-color",
                "border-top", "border-right", "border-bottom", "border-left",
                "title-align", "title-position",
                "padding-top", "padding-right", "padding-bottom", "padding-left",
                "margin",
            ] {
                styles.insert(s.into());
            }
            for e in ["focus", "blur", "key", "keydown"] {
                events.insert(e.into());
            }
            let mut normalizes = BTreeMap::new();
            normalizes.insert("Form".into(), "Column".into());
            normalizes.insert("Layer".into(), "Box".into());
            Some(PortCapabilities {
                name: "tui".into(),
                sample_target: Target::tui(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                events,
                normalizes,
            })
        }
        _ => None,
    }
}

/// Check a precompiled `.ybc` bundle's inferred `requires` against a port's `provides` (zero rebuild!).
#[derive(Debug, Clone, PartialEq)]
pub struct BundleGap {
    pub kind: &'static str,
    pub name: String,
    pub missing_on: String,
}

impl fmt::Display for BundleGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} `{}` is required by bundle but not provided by port `{}`",
            self.kind, self.name, self.missing_on
        )
    }
}

pub fn check_bundle_against_port(bundle: &Bundle, port_name: &str) -> Result<Vec<BundleGap>, String> {
    check_bundle_against_port_with_extras(bundle, port_name, &[])
}

pub fn check_bundle_against_port_with_extras(
    bundle: &Bundle,
    port_name: &str,
    extra_ports: &[PortDef],
) -> Result<Vec<BundleGap>, String> {
    let port = extra_ports
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(port_name))
        .map(PortCapabilities::from_port_def)
        .or_else(|| bundle.get_port(port_name).map(PortCapabilities::from_port_def))
        .or_else(|| builtin_port(port_name))
        .ok_or_else(|| {
            format!(
                "unknown port '{}' (pass `--port-manifest`, add it to `yuai.toml`, declare `port {} {{ ... }}`, or use built-in: web, ios, macos, tui)",
                port_name, port_name
            )
        })?;
    let mut gaps = Vec::new();
    for s in &bundle.requires.styles {
        if !port.provides_style(s) {
            gaps.push(BundleGap {
                kind: "style",
                name: s.clone(),
                missing_on: port.name.clone(),
            });
        }
    }
    for e in &bundle.requires.events {
        if !port.provides_event(e) {
            gaps.push(BundleGap {
                kind: "event",
                name: e.clone(),
                missing_on: port.name.clone(),
            });
        }
    }
    for t in &bundle.requires.tags {
        if let Some(wdef) = bundle.get_widget(t) {
            if wdef.fallback.is_empty() && !port.provides_widget(t) {
                gaps.push(BundleGap {
                    kind: "widget",
                    name: t.clone(),
                    missing_on: port.name.clone(),
                });
            }
        }
    }
    Ok(gaps)
}

/// Pinpoint source-level compatibility diagnostic.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub code: &'static str,
    pub prop_name: String,
    pub line: usize,
    pub col: usize,
    pub line_text: String,
    pub missing_on: Vec<String>,
    pub supported_on: Vec<String>,
}

impl Diagnostic {
    pub fn format_pretty(&self, path: &str) -> String {
        let missing = self.missing_on.join(", ");
        let supported = if self.supported_on.is_empty() {
            "none of the active targets".to_string()
        } else {
            self.supported_on.join(", ")
        };
        let gutter = format!("{}", self.line);
        let pad = " ".repeat(gutter.len());
        let caret_pad = " ".repeat(self.col.saturating_sub(1));
        let carets = "^".repeat(self.line_text.trim().len().max(1));
        let mut out = if self.code == "E0104" {
            format!(
                "error[{}]: target component `<{}>` is not provided by: {}\n",
                self.code, self.prop_name, missing
            )
        } else {
            format!(
                "error[{}]: style property `{}` is not provided by: {}\n",
                self.code, self.prop_name, missing
            )
        };
        out.push_str(&format!("{}--> {}:{}:{}\n", pad, path, self.line, self.col));
        out.push_str(&format!("{} |\n", pad));
        out.push_str(&format!("{} | {}\n", gutter, self.line_text));
        out.push_str(&format!(
            "{} | {}{} provided by: {}\n",
            pad, caret_pad, carets, supported
        ));
        if !self.supported_on.is_empty() {
            if self.code == "E0104" {
                out.push_str(&format!(
                    "{} = help: wrap `<{}>` in `when target {{ port({}) => ... }}`\n",
                    pad,
                    self.prop_name,
                    self.supported_on.join(" || port(")
                ));
            } else {
                out.push_str(&format!(
                    "{} = help: run `yuai fix {} --targets ...` to automatically scope incompatible rules\n",
                    pad, path
                ));
            }
        }
        out
    }
}

/// Check a `.yuai` source file against target port names (auto-discovering `yuai.toml` port manifests).
pub fn check_file(path: &std::path::Path, target_names: &[String]) -> Result<Vec<Diagnostic>, String> {
    check_file_with_ports(path, target_names, &[])
}

/// Check a `.yuai` source file against target port names with explicit `.port.json` manifests
/// plus automatic `yuai.toml` discovery.
pub fn check_file_with_ports(
    path: &std::path::Path,
    target_names: &[String],
    explicit_ports: &[PortDef],
) -> Result<Vec<Diagnostic>, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    let mut all_extra: Vec<PortDef> = explicit_ports.to_vec();
    all_extra.extend(discover_project_config(path).ports);

    if let Ok(bundle) = compiler::compile_with_ports(&source, &all_extra) {
        if let Ok(diags) = check_source_with_bundle(&source, &bundle, target_names, &all_extra) {
            return Ok(diags);
        }
    }
    let bundle = compiler::compile_file_with_ports(path, &all_extra).map_err(|e| e.to_string())?;
    check_source_with_bundle(&source, &bundle, target_names, &all_extra)
}

/// Check a `.yuai` source string against a list of target port names (supports custom `port` declarations).
pub fn check_source(source: &str, target_names: &[String]) -> Result<Vec<Diagnostic>, String> {
    check_source_with_ports(source, target_names, &[])
}

/// Check a `.yuai` source string against target port names with external `.port.json` manifests.
pub fn check_source_with_ports(
    source: &str,
    target_names: &[String],
    extra_ports: &[PortDef],
) -> Result<Vec<Diagnostic>, String> {
    let bundle = compiler::compile_with_ports(source, extra_ports).map_err(|e| e.to_string())?;
    check_source_with_bundle(source, &bundle, target_names, extra_ports)
}

fn check_source_with_bundle(
    source: &str,
    bundle: &Bundle,
    target_names: &[String],
    extra_ports: &[PortDef],
) -> Result<Vec<Diagnostic>, String> {
    let ports = resolve_ports_with_bundle(target_names, bundle, extra_ports)?;
    let scanned = scan_style_blocks(source);
    let lines: Vec<&str> = source.lines().collect();
    let mut diagnostics = Vec::new();

    for block in &scanned {
        // Check unconditional top-level props against ALL active targets
        for prop in &block.top_props {
            let mut missing = Vec::new();
            let mut supported = Vec::new();
            for p in &ports {
                if p.provides_style(&prop.name) {
                    supported.push(p.name.clone());
                } else {
                    missing.push(p.name.clone());
                }
            }
            if !missing.is_empty() {
                diagnostics.push(Diagnostic {
                    code: "E0102",
                    prop_name: prop.name.clone(),
                    line: prop.line,
                    col: prop.col,
                    line_text: lines.get(prop.line.saturating_sub(1)).copied().unwrap_or("").to_string(),
                    missing_on: missing,
                    supported_on: supported,
                });
            }
        }

        // Check props inside `when target { pred => { ... } }` against the NARROWED target set!
        for arm in &block.when_arms {
            if let Ok(pred) = parse_predicate_snippet(&arm.pred_src) {
                let narrowed: Vec<&PortCapabilities> = ports
                    .iter()
                    .filter(|p| target_matches_port_pred(&p.sample_target, &pred, &bundle.targets))
                    .collect();
                if narrowed.is_empty() {
                    continue;
                }
                for prop in &arm.props {
                    let mut missing = Vec::new();
                    let mut supported = Vec::new();
                    for p in &narrowed {
                        if p.provides_style(&prop.name) {
                            supported.push(p.name.clone());
                        } else {
                            missing.push(p.name.clone());
                        }
                    }
                    if !missing.is_empty() {
                        diagnostics.push(Diagnostic {
                            code: "E0103",
                            prop_name: prop.name.clone(),
                            line: prop.line,
                            col: prop.col,
                            line_text: lines.get(prop.line.saturating_sub(1)).copied().unwrap_or("").to_string(),
                            missing_on: missing,
                            supported_on: supported,
                        });
                    }
                }
            }
        }
    }

    // Check target-provided components (e.g. `<gtk4::HeaderBar />`) are guarded by `when target`
    // whenever checking against targets that do not provide them (`E0104`).
    let port_refs: Vec<&PortCapabilities> = ports.iter().collect();
    for comp in &bundle.components {
        check_target_components_in_nodes(
            bundle,
            &comp.render,
            &port_refs,
            &lines,
            &mut diagnostics,
        );
    }

    Ok(diagnostics)
}

fn check_target_components_in_nodes(
    bundle: &Bundle,
    nodes: &[crate::ir::UiNode],
    active_ports: &[&PortCapabilities],
    lines: &[&str],
    diagnostics: &mut Vec<Diagnostic>,
) {
    use crate::ir::UiNode;
    if active_ports.is_empty() {
        return;
    }
    for node in nodes {
        match node {
            UiNode::WhenTarget { arms } => {
                let mut matched_earlier: BTreeSet<String> = BTreeSet::new();
                for (pred, body) in arms {
                    let narrowed: Vec<&PortCapabilities> = match pred {
                        TargetPredicate::Any => active_ports
                            .iter()
                            .copied()
                            .filter(|p| !matched_earlier.contains(&p.name))
                            .collect(),
                        _ => active_ports
                            .iter()
                            .copied()
                            .filter(|p| {
                                !matched_earlier.contains(&p.name)
                                    && target_matches_port_pred(
                                        &p.sample_target,
                                        pred,
                                        &bundle.targets,
                                    )
                            })
                            .collect(),
                    };
                    for p in &narrowed {
                        matched_earlier.insert(p.name.clone());
                    }
                    check_target_components_in_nodes(bundle, body, &narrowed, lines, diagnostics);
                }
            }
            UiNode::ComponentRef { name, children, .. } => {
                if let Some(wdef) = bundle.get_widget(name) {
                    if wdef.provider_port.is_some() && wdef.fallback.is_empty() {
                        let mut missing = Vec::new();
                        let mut supported = Vec::new();
                        for p in active_ports {
                            if p.provides_widget(name) {
                                supported.push(p.name.clone());
                            } else {
                                missing.push(p.name.clone());
                            }
                        }
                        if !missing.is_empty() {
                            let short = name.rsplit("::").next().unwrap_or(name);
                            let (line_no, col_no, line_text) = find_tag_location(lines, name, short);
                            diagnostics.push(Diagnostic {
                                code: "E0104",
                                prop_name: name.clone(),
                                line: line_no,
                                col: col_no,
                                line_text,
                                missing_on: missing,
                                supported_on: supported,
                            });
                        }
                    }
                }
                check_target_components_in_nodes(bundle, children, active_ports, lines, diagnostics);
            }
            UiNode::Element { children, .. } | UiNode::SlotFill { children, .. } => {
                check_target_components_in_nodes(bundle, children, active_ports, lines, diagnostics);
            }
            UiNode::WhenValue { arms, .. } => {
                for (_, body) in arms {
                    check_target_components_in_nodes(bundle, body, active_ports, lines, diagnostics);
                }
            }
            UiNode::Let { body, .. } | UiNode::For { body, .. } => {
                check_target_components_in_nodes(bundle, body, active_ports, lines, diagnostics);
            }
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                check_target_components_in_nodes(bundle, then_branch, active_ports, lines, diagnostics);
                check_target_components_in_nodes(bundle, else_branch, active_ports, lines, diagnostics);
            }
            UiNode::TextStatic(_)
            | UiNode::TextExpr(_)
            | UiNode::HostListener { .. }
            | UiNode::Slot { .. } => {}
        }
    }
}

fn find_tag_location(lines: &[&str], full: &str, short: &str) -> (usize, usize, String) {
    let needle_full = format!("<{}", full);
    let needle_short = format!("<{}", short);
    for (idx, line) in lines.iter().enumerate() {
        if let Some(pos) = line.find(&needle_full) {
            return (idx + 1, pos + 1, (*line).to_string());
        }
    }
    for (idx, line) in lines.iter().enumerate() {
        if let Some(pos) = line.find(&needle_short) {
            return (idx + 1, pos + 1, (*line).to_string());
        }
    }
    (1, 1, lines.first().copied().unwrap_or("").to_string())
}

#[derive(Debug, Clone)]
pub struct FixResult {
    pub rewritten: String,
    pub moved_props: usize,
    pub unfixable: Vec<Diagnostic>,
}

/// Automatically rewrite incompatible top-level style rules into `when target { port(...) => { ... } }` blocks!
pub fn fix_source(source: &str, target_names: &[String]) -> Result<FixResult, String> {
    let ports = resolve_ports(target_names)?;
    // Ensure valid syntax first
    let _ = compiler::compile(source).map_err(|e| e.to_string())?;
    let scanned = scan_style_blocks(source);
    let lines: Vec<&str> = source.lines().collect();

    let mut unfixable = Vec::new();
    let mut moved_props = 0usize;

    // Collect text edits as (start_byte, end_byte, replacement)
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    for block in &scanned {
        // Group incompatible-but-fixable props by their exact supporting port subset
        let mut groups: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();

        for prop in &block.top_props {
            let mut missing = Vec::new();
            let mut supported = Vec::new();
            for p in &ports {
                if p.provides_style(&prop.name) {
                    supported.push(p.name.clone());
                } else {
                    missing.push(p.name.clone());
                }
            }
            if missing.is_empty() {
                continue;
            }
            if supported.is_empty() {
                unfixable.push(Diagnostic {
                    code: "E0102",
                    prop_name: prop.name.clone(),
                    line: prop.line,
                    col: prop.col,
                    line_text: lines.get(prop.line.saturating_sub(1)).copied().unwrap_or("").to_string(),
                    missing_on: missing,
                    supported_on: supported,
                });
                continue;
            }

            // Delete the original line from top-level style body
            edits.push((prop.line_start, prop.line_end, String::new()));
            let raw_decl = source[prop.decl_start..prop.decl_end].trim().to_string();
            let decl_with_semi = if raw_decl.ends_with(';') {
                raw_decl
            } else {
                format!("{};", raw_decl)
            };
            groups.entry(supported).or_default().push(decl_with_semi);
            moved_props += 1;
        }

        if !groups.is_empty() {
            let indent = &block.inner_indent;
            let mut snippet = String::new();
            snippet.push_str(&format!("\n{}when target {{\n", indent));
            for (ports_list, decls) in &groups {
                let pred = ports_list
                    .iter()
                    .map(|p| format!("port({})", p))
                    .collect::<Vec<_>>()
                    .join(" || ");
                if decls.len() == 1 {
                    snippet.push_str(&format!("{}  {} => {{ {} }}\n", indent, pred, decls[0]));
                } else {
                    snippet.push_str(&format!("{}  {} => {{\n", indent, pred));
                    for d in decls {
                        snippet.push_str(&format!("{}    {}\n", indent, d));
                    }
                    snippet.push_str(&format!("{}  }}\n", indent));
                }
            }
            snippet.push_str(&format!("{}}}\n", indent));

            // Insert right before the closing brace line of the style block
            let insert_pos = block.close_brace_line_start;
            edits.push((insert_pos, insert_pos, snippet));
        }
    }

    // Apply edits from back to front so byte offsets remain valid
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut rewritten = source.to_string();
    for (start, end, repl) in edits {
        rewritten.replace_range(start..end, &repl);
    }

    Ok(FixResult {
        rewritten,
        moved_props,
        unfixable,
    })
}

fn resolve_ports(names: &[String]) -> Result<Vec<PortCapabilities>, String> {
    let mut out = Vec::new();
    for n in names {
        let p = builtin_port(n)
            .ok_or_else(|| format!("unknown target port '{}' (available: web, ios, macos, tui)", n))?;
        out.push(p);
    }
    Ok(out)
}

fn resolve_ports_with_bundle(
    names: &[String],
    bundle: &Bundle,
    extra_ports: &[PortDef],
) -> Result<Vec<PortCapabilities>, String> {
    let mut out = Vec::new();
    for n in names {
        let p = extra_ports
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(n))
            .map(PortCapabilities::from_port_def)
            .or_else(|| bundle.get_port(n).map(PortCapabilities::from_port_def))
            .or_else(|| builtin_port(n))
            .ok_or_else(|| {
                format!(
                    "unknown target port '{}' (pass `--port-manifest`, add it to `yuai.toml`, declare `port {} {{ ... }}`, or use built-in: web, ios, macos, tui)",
                    n, n
                )
            })?;
        out.push(p);
    }
    Ok(out)
}

fn target_matches_port_pred(target: &Target, pred: &TargetPredicate, named: &[TargetDef]) -> bool {
    match pred {
        TargetPredicate::Port(p) => target.port.eq_ignore_ascii_case(p),
        TargetPredicate::Named(name) => named
            .iter()
            .find(|t| t.name == *name)
            .map(|t| target_matches_port_pred(target, &t.predicate, named))
            .unwrap_or(true),
        TargetPredicate::And(a, b) => {
            target_matches_port_pred(target, a, named) && target_matches_port_pred(target, b, named)
        }
        TargetPredicate::Or(a, b) => {
            target_matches_port_pred(target, a, named) || target_matches_port_pred(target, b, named)
        }
        // Width/form/scheme predicates could match on any port, so keep the port in the narrowed set
        _ => true,
    }
}

fn parse_predicate_snippet(pred_src: &str) -> Result<TargetPredicate, String> {
    let wrapper = format!("target _tmp = {}", pred_src.trim());
    let bundle = compiler::compile(&wrapper).map_err(|e| e.to_string())?;
    bundle
        .targets
        .into_iter()
        .next()
        .map(|t| t.predicate)
        .ok_or_else(|| "empty predicate".into())
}

/// Compute inferred `BundleRequires` from a compiled `Bundle`.
pub fn compute_requires(bundle: &Bundle) -> BundleRequires {
    let mut req = BundleRequires::default();
    for s in &bundle.styles {
        for p in &s.props {
            req.styles.insert(p.name.clone());
        }
    }
    for comp in &bundle.components {
        for s in &comp.styles {
            for p in &s.props {
                req.styles.insert(p.name.clone());
            }
        }
        collect_ui_requires(bundle, &comp.render, &mut req);
    }
    req
}

fn collect_ui_requires(bundle: &Bundle, nodes: &[crate::ir::UiNode], req: &mut BundleRequires) {
    use crate::ir::UiNode;
    for n in nodes {
        match n {
            UiNode::Element {
                tag,
                events,
                children,
                ..
            } => {
                req.tags.insert(tag.clone());
                for ev in events {
                    req.events.insert(ev.event.clone());
                }
                collect_ui_requires(bundle, children, req);
            }
            UiNode::WhenValue { arms, .. } => {
                for (_, body) in arms {
                    collect_ui_requires(bundle, body, req);
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    collect_ui_requires(bundle, body, req);
                }
            }
            UiNode::Let { body, .. } | UiNode::For { body, .. } => {
                collect_ui_requires(bundle, body, req);
            }
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_ui_requires(bundle, then_branch, req);
                collect_ui_requires(bundle, else_branch, req);
            }
            UiNode::ComponentRef {
                name,
                events,
                children,
                ..
            } => {
                if bundle.get_widget(name).is_some() {
                    req.tags.insert(name.clone());
                    for ev in events {
                        req.events.insert(ev.event.clone());
                    }
                }
                collect_ui_requires(bundle, children, req);
            }
            UiNode::SlotFill { children, .. } => collect_ui_requires(bundle, children, req),
            _ => {}
        }
    }
}

// ---- Lightweight Span-Preserving Style Scanner for `check` and `fix` ----

struct ScannedStyleBlock {
    inner_indent: String,
    close_brace_line_start: usize,
    top_props: Vec<ScannedProp>,
    when_arms: Vec<ScannedWhenArm>,
}

struct ScannedWhenArm {
    pred_src: String,
    props: Vec<ScannedProp>,
}

struct ScannedProp {
    name: String,
    line: usize,
    col: usize,
    decl_start: usize,
    decl_end: usize,
    line_start: usize,
    line_end: usize,
}

fn scan_style_blocks(src: &str) -> Vec<ScannedStyleBlock> {
    let mut blocks = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Look for `style <ident>` at word boundary
        if src[i..].starts_with("style")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && i + 5 < bytes.len()
            && bytes[i + 5].is_ascii_whitespace()
        {
            let mut j = i + 5;
            skip_ws_idx(src, &mut j);
            // style name
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            skip_ws_idx(src, &mut j);
            // optional params (...)
            if j < bytes.len() && bytes[j] == b'(' {
                let mut depth = 1;
                j += 1;
                while j < bytes.len() && depth > 0 {
                    if bytes[j] == b'(' {
                        depth += 1;
                    } else if bytes[j] == b')' {
                        depth -= 1;
                    }
                    j += 1;
                }
                skip_ws_idx(src, &mut j);
            }
            if j < bytes.len() && bytes[j] == b'{' {
                let body_start = j + 1;
                if let Some(body_end) = find_matching_brace(src, j) {
                    let block = parse_scanned_style_body(src, body_start, body_end);
                    blocks.push(block);
                    i = body_end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }

    blocks
}

fn parse_scanned_style_body(src: &str, body_start: usize, body_end: usize) -> ScannedStyleBlock {
    let mut top_props = Vec::new();
    let mut when_arms = Vec::new();
    let mut i = body_start;
    let mut inner_indent = "    ".to_string();
    let mut found_indent = false;

    while i < body_end {
        skip_ws_and_comments(src, &mut i, body_end);
        if i >= body_end {
            break;
        }
        if !found_indent {
            let ls = line_start_of(src, i);
            inner_indent = src[ls..i].to_string();
            found_indent = true;
        }

        if src[i..body_end].starts_with("when")
            && i + 4 < body_end
            && src.as_bytes()[i + 4].is_ascii_whitespace()
        {
            i += 4;
            skip_ws_and_comments(src, &mut i, body_end);
            let subj_start = i;
            while i < body_end && is_ident_char(src.as_bytes()[i]) {
                i += 1;
            }
            let subject = &src[subj_start..i];
            skip_ws_and_comments(src, &mut i, body_end);
            if i < body_end && src.as_bytes()[i] == b'{' {
                if let Some(when_end) = find_matching_brace(src, i) {
                    if subject == "state" {
                        // State rules (`hover`, `focus`, etc.) are valid across targets; scan their props as top-level style props
                        let mut k = i + 1;
                        while k < when_end {
                            skip_ws_and_comments(src, &mut k, when_end);
                            if k >= when_end {
                                break;
                            }
                            while k + 1 < when_end && &src[k..k + 2] != "=>" {
                                k += 1;
                            }
                            if k + 2 <= when_end {
                                k += 2;
                            }
                            skip_ws_and_comments(src, &mut k, when_end);
                            if k < when_end && src.as_bytes()[k] == b'{' {
                                if let Some(arm_end) = find_matching_brace(src, k) {
                                    top_props.extend(scan_props_in_range(src, k + 1, arm_end));
                                    k = arm_end + 1;
                                    continue;
                                }
                            }
                            break;
                        }
                        i = when_end + 1;
                        continue;
                    }
                    let mut k = i + 1;
                    while k < when_end {
                        skip_ws_and_comments(src, &mut k, when_end);
                        if k >= when_end {
                            break;
                        }
                        let pred_start = k;
                        while k + 1 < when_end && &src[k..k + 2] != "=>" {
                            k += 1;
                        }
                        let pred_src = src[pred_start..k].trim().to_string();
                        if k + 2 <= when_end {
                            k += 2;
                        }
                        skip_ws_and_comments(src, &mut k, when_end);
                        if k < when_end && src.as_bytes()[k] == b'{' {
                            if let Some(arm_end) = find_matching_brace(src, k) {
                                let props = scan_props_in_range(src, k + 1, arm_end);
                                when_arms.push(ScannedWhenArm { pred_src, props });
                                k = arm_end + 1;
                                continue;
                            }
                        }
                        break;
                    }
                    i = when_end + 1;
                    continue;
                }
            }
        }

        if let Some((prop, next_i)) = scan_one_prop(src, i, body_end) {
            top_props.push(prop);
            i = next_i;
        } else {
            break;
        }
    }

    let close_brace_line_start = line_start_of(src, body_end);
    ScannedStyleBlock {
        inner_indent,
        close_brace_line_start,
        top_props,
        when_arms,
    }
}

fn scan_props_in_range(src: &str, start: usize, end: usize) -> Vec<ScannedProp> {
    let mut props = Vec::new();
    let mut i = start;
    while i < end {
        skip_ws_and_comments(src, &mut i, end);
        if i >= end {
            break;
        }
        if let Some((prop, next_i)) = scan_one_prop(src, i, end) {
            props.push(prop);
            i = next_i;
        } else {
            break;
        }
    }
    props
}

fn scan_one_prop(src: &str, start: usize, limit: usize) -> Option<(ScannedProp, usize)> {
    let bytes = src.as_bytes();
    let mut i = start;
    let name_start = i;
    while i < limit && bytes[i] != b':' && bytes[i] != b'}' {
        i += 1;
    }
    if i >= limit || bytes[i] != b':' {
        return None;
    }
    let name = src[name_start..i].trim().to_string();
    i += 1; // skip ':'

    let mut brace_depth = 0usize;
    while i < limit {
        if bytes[i] == b'{' {
            brace_depth += 1;
        } else if bytes[i] == b'}' {
            if brace_depth == 0 {
                break;
            }
            brace_depth -= 1;
        } else if bytes[i] == b';' && brace_depth == 0 {
            i += 1;
            break;
        }
        i += 1;
    }
    let decl_end = i;
    let (line, col) = line_col_of(src, name_start);
    let line_start = line_start_of(src, name_start);
    let mut line_end = decl_end;
    while line_end < bytes.len() && bytes[line_end] != b'\n' {
        line_end += 1;
    }
    if line_end < bytes.len() && bytes[line_end] == b'\n' {
        line_end += 1;
    }

    Some((
        ScannedProp {
            name,
            line,
            col,
            decl_start: name_start,
            decl_end,
            line_start,
            line_end,
        },
        decl_end,
    ))
}

fn find_matching_brace(src: &str, open_idx: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn skip_ws_idx(src: &str, i: &mut usize) {
    let bytes = src.as_bytes();
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn skip_ws_and_comments(src: &str, i: &mut usize, limit: usize) {
    let bytes = src.as_bytes();
    loop {
        while *i < limit && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
        if *i + 1 < limit && bytes[*i] == b'/' && bytes[*i + 1] == b'/' {
            while *i < limit && bytes[*i] != b'\n' {
                *i += 1;
            }
        } else {
            break;
        }
    }
}

fn line_start_of(src: &str, pos: usize) -> usize {
    src[..pos].rfind('\n').map(|idx| idx + 1).unwrap_or(0)
}

fn line_col_of(src: &str, pos: usize) -> (usize, usize) {
    let prefix = &src[..pos];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = pos - line_start_of(src, pos) + 1;
    (line, col)
}
