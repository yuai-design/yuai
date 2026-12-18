//! Manifest-to-driver conformance checking and typed driver dispatch codegen.
//!
//! Ensures every `.port.yuai` / `.pack.yuai` / `.port.json` declaration stays aligned
//! with its runtime target driver (SwiftUI, Jetpack Compose, GTK4, WinUI, GPUI, Ratatui, Web).

use crate::ir::PortDef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Supported target driver languages for `yuai gen-driver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverLang {
    Swift,
    Kotlin,
    Rust,
    CSharp,
    Js,
}

impl DriverLang {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "swift" | "swiftui" => Ok(Self::Swift),
            "kotlin" | "kt" | "compose" => Ok(Self::Kotlin),
            "rust" | "rs" | "gtk4" | "gpui" | "ratatui" => Ok(Self::Rust),
            "csharp" | "cs" | "winui" | "dotnet" => Ok(Self::CSharp),
            "js" | "mjs" | "ts" | "web" => Ok(Self::Js),
            other => Err(format!(
                "unsupported driver language `{other}` (expected swift, kotlin, rust, csharp, or js)"
            )),
        }
    }
}

/// Anti-pattern detected inside a target driver (e.g. app-specific `data-ui` sniffing).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverAntiPattern {
    pub file: String,
    pub line: usize,
    pub rule: String,
    pub snippet: String,
}

/// Structured manifest-to-driver conformance report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConformanceReport {
    pub port: String,
    pub kind: String,
    pub total_components: usize,
    pub handled_components: Vec<String>,
    pub missing_components: Vec<String>,
    pub component_coverage_pct: f64,
    pub total_styles: usize,
    pub handled_styles: Vec<String>,
    pub missing_styles: Vec<String>,
    pub style_coverage_pct: f64,
    pub anti_patterns: Vec<DriverAntiPattern>,
}

impl ConformanceReport {
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Conformance report for {} `{}`:\n",
            self.kind, self.port
        ));
        out.push_str(&format!(
            "  Components: {}/{} ({:.1}%)\n",
            self.handled_components.len(),
            self.total_components,
            self.component_coverage_pct
        ));
        if !self.missing_components.is_empty() {
            let preview: Vec<&str> = self
                .missing_components
                .iter()
                .take(15)
                .map(|s| s.as_str())
                .collect();
            let suffix = if self.missing_components.len() > 15 {
                format!(" (+{} more)", self.missing_components.len() - 15)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "  Missing components: {}{}\n",
                preview.join(", "),
                suffix
            ));
        }
        out.push_str(&format!(
            "  Style keys: {}/{} ({:.1}%)\n",
            self.handled_styles.len(),
            self.total_styles,
            self.style_coverage_pct
        ));
        if !self.anti_patterns.is_empty() {
            out.push_str(&format!("  Anti-patterns ({}):\n", self.anti_patterns.len()));
            for ap in &self.anti_patterns {
                out.push_str(&format!(
                    "    - {}:{}: [{}] {}\n",
                    ap.file, ap.line, ap.rule, ap.snippet
                ));
            }
        }
        out
    }
}

/// Check a `PortDef` (or pack) against one or more runtime driver source files.
pub fn check_conformance(port: &PortDef, driver_sources: &[(&str, &str)]) -> ConformanceReport {
    let mut combined = String::new();
    let mut anti_patterns = Vec::new();

    for (file, src) in driver_sources {
        combined.push_str(src);
        combined.push('\n');

        // Detect app-specific `data-ui` sniffing inside target drivers (violates 1-to-1 purity).
        for (idx, line) in src.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || trimmed.starts_with("*") || trimmed.starts_with("///") {
                continue;
            }
            if trimmed.contains("\"data-ui\"") || trimmed.contains("'data-ui'") {
                anti_patterns.push(DriverAntiPattern {
                    file: (*file).to_string(),
                    line: idx + 1,
                    rule: "no-app-specific-data-ui".to_string(),
                    snippet: trimmed.to_string(),
                });
            }
        }
    }

    // Collect every declared component name in the manifest.
    let mut handled_components = Vec::new();
    let mut missing_components = Vec::new();
    for comp in &port.components {
        let bare = format!("\"{}\"", comp.name);
        let bare_single = format!("'{}'", comp.name);
        let qualified = format!("\"{}::{}\"", port.name, comp.name);
        let qualified_single = format!("'{}::{}'", port.name, comp.name);
        // For web/HTML drivers that pass lowercase tag names straight to `createElement(tag)`
        // or match `document.createElement` dynamically, treat dynamic tag passthrough as handled
        // if the driver explicitly handles `createElement(tag)` or lists the component.
        let is_handled = combined.contains(&bare)
            || combined.contains(&bare_single)
            || combined.contains(&qualified)
            || combined.contains(&qualified_single)
            || (port.name == "web" && combined.contains("createElement(htmlTag"));
        if is_handled {
            handled_components.push(comp.name.clone());
        } else {
            missing_components.push(comp.name.clone());
        }
    }

    // Collect unique style keys across all `style_groups` and per-component `styles`.
    let mut all_styles = BTreeSet::new();
    for props in port.style_groups.values() {
        for k in props.keys() {
            all_styles.insert(k.clone());
        }
    }
    for comp in &port.components {
        for k in comp.styles.keys() {
            all_styles.insert(k.clone());
        }
    }

    let mut handled_styles = Vec::new();
    let mut missing_styles = Vec::new();
    for key in &all_styles {
        let double_q = format!("\"{}\"", key);
        let single_q = format!("'{}'", key);
        // Web/GTK CSS passthrough drivers apply CSS rules directly via stylesheet/setProperty.
        let is_handled = combined.contains(&double_q)
            || combined.contains(&single_q)
            || (port.name == "web" && combined.contains("setProperty("));
        if is_handled {
            handled_styles.push(key.clone());
        } else {
            missing_styles.push(key.clone());
        }
    }

    let total_components = port.components.len();
    let component_coverage_pct = if total_components == 0 {
        100.0
    } else {
        (handled_components.len() as f64 / total_components as f64) * 100.0
    };

    let total_styles = all_styles.len();
    let style_coverage_pct = if total_styles == 0 {
        100.0
    } else {
        (handled_styles.len() as f64 / total_styles as f64) * 100.0
    };

    ConformanceReport {
        port: port.name.clone(),
        kind: port.kind.clone(),
        total_components,
        handled_components,
        missing_components,
        component_coverage_pct,
        total_styles,
        handled_styles,
        missing_styles,
        style_coverage_pct,
        anti_patterns,
    }
}

/// Generate a typed, manifest-driven dispatch table / scaffold for a target driver.
pub fn generate_driver_scaffold(port: &PortDef, lang: DriverLang) -> String {
    let mut out = String::new();
    let port_name = &port.name;
    let count = port.components.len();

    match lang {
        DriverLang::Swift => {
            out.push_str(&format!(
                "// Generated by `yuai gen-driver --lang swift` from `{port_name}` ({count} components).\n"
            ));
            out.push_str("// Strict 1-to-1 manifest tag registry for SwiftUI conformance.\n\n");
            out.push_str("public enum YuaiManifestTag: String, CaseIterable {\n");
            for c in &port.components {
                let ident = sanitize_ident(&c.name);
                out.push_str(&format!("    case {ident} = \"{}\"\n", c.name));
            }
            out.push_str("\n    public static func resolve(_ rawTag: String) -> YuaiManifestTag? {\n");
            out.push_str(&format!(
                "        let stripped = rawTag.hasPrefix(\"{port_name}::\") ? String(rawTag.dropFirst({})) : rawTag\n",
                port_name.len() + 2
            ));
            out.push_str("        return YuaiManifestTag(rawValue: stripped)\n");
            out.push_str("    }\n");
            out.push_str("}\n");
        }
        DriverLang::Kotlin => {
            out.push_str(&format!(
                "// Generated by `yuai gen-driver --lang kotlin` from `{port_name}` ({count} components).\n"
            ));
            out.push_str("// Strict 1-to-1 manifest tag registry for Jetpack Compose conformance.\n\n");
            out.push_str("enum class YuaiManifestTag(val wireTag: String) {\n");
            for (i, c) in port.components.iter().enumerate() {
                let ident = sanitize_ident(&c.name);
                let sep = if i + 1 == count { ";" } else { "," };
                out.push_str(&format!("    {ident}(\"{}\"){sep}\n", c.name));
            }
            out.push_str("\n    companion object {\n");
            out.push_str("        private val byTag = entries.associateBy { it.wireTag }\n");
            out.push_str("        fun resolve(rawTag: String): YuaiManifestTag? {\n");
            out.push_str(&format!(
                "            val stripped = rawTag.removePrefix(\"{port_name}::\")\n"
            ));
            out.push_str("            return byTag[stripped]\n");
            out.push_str("        }\n");
            out.push_str("    }\n");
            out.push_str("}\n");
        }
        DriverLang::Rust => {
            out.push_str(&format!(
                "// Generated by `yuai gen-driver --lang rust` from `{port_name}` ({count} components).\n"
            ));
            out.push_str("// Strict 1-to-1 manifest tag registry for Rust native target conformance.\n\n");
            out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\n");
            out.push_str("pub enum ManifestTag {\n");
            for c in &port.components {
                let ident = sanitize_pascal(&c.name);
                out.push_str(&format!("    {ident},\n"));
            }
            out.push_str("}\n\nimpl ManifestTag {\n");
            out.push_str("    pub fn parse(raw: &str) -> Option<Self> {\n");
            out.push_str(&format!(
                "        let stripped = raw.strip_prefix(\"{port_name}::\").unwrap_or(raw);\n"
            ));
            out.push_str("        match stripped {\n");
            for c in &port.components {
                let ident = sanitize_pascal(&c.name);
                out.push_str(&format!("            \"{}\" => Some(Self::{ident}),\n", c.name));
            }
            out.push_str("            _ => None,\n");
            out.push_str("        }\n");
            out.push_str("    }\n");
            out.push_str("}\n");
        }
        DriverLang::CSharp => {
            out.push_str(&format!(
                "// Generated by `yuai gen-driver --lang csharp` from `{port_name}` ({count} components).\n"
            ));
            out.push_str("// Strict 1-to-1 manifest tag registry for WinUI 3 conformance.\n\n");
            out.push_str("public static class YuaiManifestTags\n{\n");
            out.push_str("    public static readonly string[] All = new[]\n    {\n");
            for c in &port.components {
                out.push_str(&format!("        \"{}\",\n", c.name));
            }
            out.push_str("    };\n");
            out.push_str("}\n");
        }
        DriverLang::Js => {
            out.push_str(&format!(
                "// Generated by `yuai gen-driver --lang js` from `{port_name}` ({count} components).\n"
            ));
            out.push_str("export const MANIFEST_COMPONENTS = Object.freeze([\n");
            for c in &port.components {
                out.push_str(&format!("  \"{}\",\n", c.name));
            }
            out.push_str("]);\n");
        }
    }

    out
}

fn sanitize_ident(name: &str) -> String {
    let mut s = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else {
            s.push('_');
        }
    }
    if s.is_empty() || s.chars().next().unwrap().is_ascii_digit() {
        s.insert(0, '_');
    }
    match s.as_str() {
        "Switch" | "Repeat" | "Return" | "Class" | "Struct" | "Enum" | "Protocol" | "For"
        | "In" | "If" | "Else" | "While" | "Var" | "Let" | "Func" | "Default" => {
            format!("_{s}")
        }
        _ => s,
    }
}

fn sanitize_pascal(name: &str) -> String {
    let mut out = String::new();
    let mut upper_next = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if upper_next {
                out.push(ch.to_ascii_uppercase());
                upper_next = false;
            } else {
                out.push(ch);
            }
        } else {
            upper_next = true;
        }
    }
    if out.is_empty() || out.chars().next().unwrap().is_ascii_digit() {
        out.insert(0, 'T');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{PortComponentDef, PortComponentSlots};
    use std::collections::BTreeMap;

    fn sample_port() -> PortDef {
        let mut style_groups = BTreeMap::new();
        let mut layout = BTreeMap::new();
        layout.insert("padding".into(), crate::ir::StyleValueSchema::Any);
        layout.insert("gap".into(), crate::ir::StyleValueSchema::Any);
        style_groups.insert("layout".into(), layout);

        PortDef {
            name: "ios".into(),
            kind: "target".into(),
            for_target: None,
            compatible_targets: vec![],
            form: "mobile".into(),
            capabilities: vec![],
            protocols: vec![],
            global_props: vec![],
            global_events: vec![],
            style_types: BTreeMap::new(),
            style_groups,
            primitives: BTreeSet::new(),
            widgets: BTreeSet::new(),
            components: vec![
                PortComponentDef {
                    name: "NavigationStack".into(),
                    doc: None,
                    properties: vec![],
                    events: vec![],
                    slots: PortComponentSlots::default(),
                    style_groups: vec!["layout".into()],
                    styles: BTreeMap::new(),
                    omit_styles: vec![],
                    ..Default::default()
                },
                PortComponentDef {
                    name: "Sheet".into(),
                    doc: None,
                    properties: vec![],
                    events: vec![],
                    slots: PortComponentSlots::default(),
                    style_groups: vec!["layout".into()],
                    styles: BTreeMap::new(),
                    omit_styles: vec![],
                    ..Default::default()
                },
            ],
            enums: vec![],
            styles: BTreeSet::new(),
            events: BTreeSet::new(),
            normalizes: BTreeMap::new(),
            ..Default::default()
        }
    }

    #[test]
    fn conformance_reports_coverage_and_detects_data_ui_antipattern() {
        let port = sample_port();
        let driver = r#"
            switch tag {
            case "NavigationStack":
                let gap = style["gap"]
                if attrs["data-ui"] == "primary" {}
            }
        "#;
        let report = check_conformance(&port, &[("YuaiView.swift", driver)]);
        assert_eq!(report.total_components, 2);
        assert_eq!(report.handled_components, vec!["NavigationStack"]);
        assert_eq!(report.missing_components, vec!["Sheet"]);
        assert_eq!(report.handled_styles, vec!["gap"]);
        assert_eq!(report.missing_styles, vec!["padding"]);
        assert_eq!(report.anti_patterns.len(), 1);
        assert_eq!(report.anti_patterns[0].rule, "no-app-specific-data-ui");
    }

    #[test]
    fn gen_driver_emits_swift_and_kotlin_registries() {
        let port = sample_port();
        let swift = generate_driver_scaffold(&port, DriverLang::Swift);
        assert!(swift.contains("case NavigationStack = \"NavigationStack\""));
        assert!(swift.contains("case Sheet = \"Sheet\""));
        let kt = generate_driver_scaffold(&port, DriverLang::Kotlin);
        assert!(kt.contains("NavigationStack(\"NavigationStack\")"));
        assert!(kt.contains("Sheet(\"Sheet\")"));
    }
}
