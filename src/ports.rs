use crate::compiler;
use crate::ir::{
    Availability, Bundle, BundleRequires, PortDef, StyleDef, StyleValue, StyleValueSchema,
    TargetDef, TargetPredicate, Version, PORTABLE_PRIMITIVES,
};
use crate::protocol::Target;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Capability set provided by an output port driver (built-in or user-defined),
/// optionally extended with 0..N compatible add-on packs.
#[derive(Debug, Clone, Default)]
pub struct PortCapabilities {
    pub name: String,
    pub sample_target: Target,
    pub packs: Vec<String>,
    pub protocols: BTreeSet<String>,
    pub primitives: BTreeSet<String>,
    pub widgets: BTreeSet<String>,
    pub styles: BTreeSet<String>,
    pub style_types: BTreeMap<String, StyleValueSchema>,
    pub style_groups: BTreeMap<String, BTreeMap<String, StyleValueSchema>>,
    /// Per-component allowed style map (`"web::img"` -> `{ "object-fit": Enum([...]), ... }`).
    pub component_styles: BTreeMap<String, BTreeMap<String, StyleValueSchema>>,
    pub events: BTreeSet<String>,
    pub normalizes: BTreeMap<String, String>,
    /// Manifest's default deployment floor version (when no project/build-file version is configured).
    pub default_version: Option<Version>,
    /// Effective deployment floor version (resolved from CLI > yuai.toml > native build files > manifest default,
    /// and flow-sensitively narrowed inside `when target { ios >= 17.0 => ... }`).
    pub active_version: Option<Version>,
    /// Effective versions for attached packs (e.g. `{"adwaita": 1.4}`).
    pub active_pack_versions: BTreeMap<String, Version>,
    /// Component-level availability (`"ios::NavigationStack"` -> `Availability`).
    pub component_availability: BTreeMap<String, Availability>,
    /// Property-level availability (`"ios::ScrollView::scrollTargetBehavior"` or `"ios::*::globalProp"`).
    pub prop_availability: BTreeMap<String, Availability>,
    /// Event-level availability (`"ios::ScrollView::scrollGeometryChange"` or `"ios::*::globalEvent"`).
    pub event_availability: BTreeMap<String, Availability>,
    /// Style-property-level availability (`"ios::ScrollView::prop"` or `"prop"`).
    pub style_availability: BTreeMap<String, Availability>,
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

    pub fn provides_pack(&self, pack_name: &str) -> bool {
        self.packs.iter().any(|p| p.eq_ignore_ascii_case(pack_name))
    }

    /// Look up the per-component allowed style schema map, if the target/pack defines one for `comp_name`.
    pub fn allowed_styles_for(&self, comp_name: &str) -> Option<&BTreeMap<String, StyleValueSchema>> {
        if let Some(m) = self.component_styles.get(comp_name) {
            return Some(m);
        }
        if let Some((ns, short)) = comp_name.rsplit_once("::") {
            if ns.eq_ignore_ascii_case(&self.name) {
                return self.component_styles.get(short);
            }
        }
        None
    }

    /// Attach a compatible add-on pack (e.g. `adwaita` onto `gtk4`, `shoelace` onto `web`).
    pub fn attach_pack(&mut self, pack: &PortDef) -> Result<(), String> {
        if !pack.is_compatible_with(&self.name) {
            let expected = pack
                .for_target
                .as_deref()
                .map(|s| s.to_string())
                .unwrap_or_else(|| pack.compatible_targets.join(", "));
            return Err(format!(
                "pack '{}' requires target '{}' and cannot be attached to target '{}'",
                pack.name, expected, self.name
            ));
        }
        if !self.provides_pack(&pack.name) {
            self.packs.push(pack.name.clone());
            self.sample_target.packs.push(pack.name.clone());
        }
        if let Some(dv) = &pack.default_version {
            self.active_pack_versions
                .entry(pack.name.clone())
                .or_insert_with(|| dv.clone());
            self.sample_target
                .pack_versions
                .entry(pack.name.clone())
                .or_insert_with(|| dv.to_string());
        }
        for cap in &pack.capabilities {
            if !self
                .sample_target
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case(cap))
            {
                self.sample_target.capabilities.push(cap.clone());
            }
        }
        for proto in &pack.protocols {
            self.protocols.insert(proto.clone());
        }
        for (k, v) in &pack.style_types {
            self.style_types.insert(k.clone(), v.clone());
        }
        for (gname, props) in &pack.style_groups {
            let entry = self.style_groups.entry(gname.clone()).or_default();
            for (k, v) in props {
                entry.insert(k.clone(), v.clone());
            }
        }
        for s in pack.all_known_styles() {
            self.styles.insert(s);
        }
        for e in &pack.events {
            self.events.insert(e.clone());
        }
        for e in &pack.global_events {
            self.events.insert(e.name.clone());
            if !e.availability.is_unbounded() {
                self.event_availability
                    .insert(format!("{}::*::{}", pack.name, e.name), e.availability.clone());
            }
        }
        for p in &pack.global_props {
            if !p.availability.is_unbounded() {
                self.prop_availability
                    .insert(format!("{}::*::{}", pack.name, p.name), p.availability.clone());
            }
        }
        for (k, av) in &pack.style_availability {
            if !av.is_unbounded() && !k.contains("::") {
                self.style_availability.insert(k.clone(), av.clone());
            }
        }
        for w in &pack.widgets {
            self.widgets.insert(format!("{}::{}", pack.name, w));
        }
        for c in &pack.components {
            let qname = format!("{}::{}", pack.name, c.name);
            self.widgets.insert(qname.clone());
            if let Some(allowed) = pack.effective_component_styles(c, Some(&self.style_groups)) {
                self.component_styles.insert(qname.clone(), allowed);
            }
            if !c.availability.is_unbounded() {
                self.component_availability
                    .insert(qname.clone(), c.availability.clone());
            }
            for prop in &c.properties {
                if !prop.availability.is_unbounded() {
                    self.prop_availability
                        .insert(format!("{}::{}", qname, prop.name), prop.availability.clone());
                }
            }
            for ev in &c.events {
                if !ev.availability.is_unbounded() {
                    self.event_availability
                        .insert(format!("{}::{}", qname, ev.name), ev.availability.clone());
                }
            }
            for (sname, av) in &c.style_availability {
                if !av.is_unbounded() {
                    self.style_availability
                        .insert(format!("{}::{}", qname, sname), av.clone());
                }
            }
            for gname in &c.style_groups {
                if let Some(gav) = pack.style_group_availability.get(gname) {
                    if let Some(gprops) = pack.style_groups.get(gname) {
                        for prop_name in gprops.keys() {
                            let key = format!("{}::{}", qname, prop_name);
                            let combined = match self.style_availability.get(&key) {
                                Some(existing) => existing.intersect(gav),
                                None => gav.clone(),
                            };
                            self.style_availability.insert(key, combined);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Construct open-ended `PortCapabilities` from a `.yuai` `port` declaration or `.port.json` manifest.
    pub fn from_port_def(def: &PortDef) -> Self {
        let primitives = if def.primitives.is_empty() {
            PORTABLE_PRIMITIVES.iter().map(|s| s.to_string()).collect()
        } else {
            def.primitives.clone()
        };
        let mut widgets = def.widgets.clone();
        let mut component_styles = BTreeMap::new();
        let mut component_availability = BTreeMap::new();
        let mut prop_availability = BTreeMap::new();
        let mut event_availability = BTreeMap::new();
        let mut style_availability = BTreeMap::new();
        for (k, av) in &def.style_availability {
            if !av.is_unbounded() && !k.contains("::") {
                style_availability.insert(k.clone(), av.clone());
            }
        }
        for p in &def.global_props {
            if !p.availability.is_unbounded() {
                prop_availability
                    .insert(format!("{}::*::{}", def.name, p.name), p.availability.clone());
            }
        }
        for c in &def.components {
            widgets.insert(c.name.clone());
            let qname = format!("{}::{}", def.name, c.name);
            widgets.insert(qname.clone());
            if let Some(allowed) = def.effective_component_styles(c, None) {
                component_styles.insert(qname.clone(), allowed.clone());
                component_styles.insert(c.name.clone(), allowed);
            }
            if !c.availability.is_unbounded() {
                component_availability.insert(qname.clone(), c.availability.clone());
                component_availability.insert(c.name.clone(), c.availability.clone());
            }
            for prop in &c.properties {
                if !prop.availability.is_unbounded() {
                    prop_availability
                        .insert(format!("{}::{}", qname, prop.name), prop.availability.clone());
                }
            }
            for ev in &c.events {
                if !ev.availability.is_unbounded() {
                    event_availability
                        .insert(format!("{}::{}", qname, ev.name), ev.availability.clone());
                }
            }
            for (sname, av) in &c.style_availability {
                if !av.is_unbounded() {
                    style_availability.insert(format!("{}::{}", qname, sname), av.clone());
                }
            }
            for gname in &c.style_groups {
                if let Some(gprops) = def.style_groups.get(gname) {
                    let gav = def.style_group_availability.get(gname);
                    for prop_name in gprops.keys() {
                        let group_prop_key = format!("{}::{}", gname, prop_name);
                        let prop_av = def.style_availability.get(&group_prop_key);
                        let merged = match (gav, prop_av) {
                            (Some(a), Some(b)) => Some(a.intersect(b)),
                            (Some(a), None) => Some(a.clone()),
                            (None, Some(b)) => Some(b.clone()),
                            (None, None) => None,
                        };
                        if let Some(av) = merged {
                            if !av.is_unbounded() {
                                let key = format!("{}::{}", qname, prop_name);
                                let combined = match style_availability.get(&key) {
                                    Some(existing) => existing.intersect(&av),
                                    None => av,
                                };
                                style_availability.insert(key, combined);
                            }
                        }
                    }
                }
            }
        }
        let mut events = def.events.clone();
        for e in &def.global_events {
            events.insert(e.name.clone());
            if !e.availability.is_unbounded() {
                event_availability
                    .insert(format!("{}::*::{}", def.name, e.name), e.availability.clone());
            }
        }
        Self {
            name: def.name.clone(),
            sample_target: Target {
                port: def.name.clone(),
                form: def.form.clone(),
                scheme: "light".into(),
                width: 1280,
                capabilities: def.capabilities.clone(),
                packs: Vec::new(),
                version: def.default_version.as_ref().map(|v| v.to_string()),
                pack_versions: BTreeMap::new(),
            },
            packs: Vec::new(),
            protocols: def.protocols.iter().cloned().collect(),
            primitives,
            widgets,
            styles: def.all_known_styles(),
            style_types: def.style_types.clone(),
            style_groups: def.style_groups.clone(),
            component_styles,
            events,
            normalizes: def.normalizes.clone(),
            default_version: def.default_version.clone(),
            active_version: def.default_version.clone(),
            active_pack_versions: BTreeMap::new(),
            component_availability,
            prop_availability,
            event_availability,
            style_availability,
        }
    }

    /// Return a cloned `PortCapabilities` with its effective version narrowed by `pred` (e.g. `ios >= 17.0`).
    pub fn narrowed_for_predicate(&self, pred: &TargetPredicate, named: &[TargetDef]) -> Self {
        let mut out = self.clone();
        out.apply_version_guard(pred, named);
        out
    }

    fn apply_version_guard(&mut self, pred: &TargetPredicate, named: &[TargetDef]) {
        match pred {
            TargetPredicate::VersionGte(v) => {
                let next = match &self.active_version {
                    Some(cur) if cur >= v => cur.clone(),
                    _ => v.clone(),
                };
                self.sample_target.version = Some(next.to_string());
                self.active_version = Some(next);
            }
            TargetPredicate::PackVersionGte(pack, v) => {
                let next = match self.active_pack_versions.get(pack) {
                    Some(cur) if cur >= v => cur.clone(),
                    _ => v.clone(),
                };
                self.sample_target
                    .pack_versions
                    .insert(pack.clone(), next.to_string());
                self.active_pack_versions.insert(pack.clone(), next);
            }
            TargetPredicate::And(a, b) => {
                self.apply_version_guard(a, named);
                self.apply_version_guard(b, named);
            }
            TargetPredicate::Named(name) => {
                if let Some(def) = named.iter().find(|t| t.name == *name) {
                    self.apply_version_guard(&def.predicate, named);
                }
            }
            _ => {}
        }
    }

    /// Return the owning namespace and effective version for a component (pack version if pack-owned, else port version).
    pub fn effective_version_for(&self, comp_name: &str) -> (String, Option<&Version>) {
        if let Some((ns, _)) = comp_name.rsplit_once("::") {
            if !ns.eq_ignore_ascii_case(&self.name) {
                if let Some(v) = self
                    .active_pack_versions
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(ns))
                    .map(|(_, v)| v)
                {
                    return (ns.to_string(), Some(v));
                }
                if self.provides_pack(ns) {
                    return (ns.to_string(), None);
                }
            }
        }
        (self.name.clone(), self.active_version.as_ref())
    }

    pub fn lookup_prop_availability(&self, comp_name: &str, prop_name: &str) -> Option<&Availability> {
        let exact = format!("{}::{}", comp_name, prop_name);
        if let Some(av) = self.prop_availability.get(&exact) {
            return Some(av);
        }
        let owner = comp_name
            .rsplit_once("::")
            .map(|(ns, _)| ns)
            .unwrap_or(&self.name);
        let global_key = format!("{}::*::{}", owner, prop_name);
        self.prop_availability.get(&global_key)
    }

    pub fn lookup_event_availability(&self, comp_name: &str, event_name: &str) -> Option<&Availability> {
        let exact = format!("{}::{}", comp_name, event_name);
        if let Some(av) = self.event_availability.get(&exact) {
            return Some(av);
        }
        if let Some((_, av)) = self
            .event_availability
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&exact))
        {
            return Some(av);
        }
        let owner = comp_name
            .rsplit_once("::")
            .map(|(ns, _)| ns)
            .unwrap_or(&self.name);
        let global_key = format!("{}::*::{}", owner, event_name);
        self.event_availability
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&global_key))
            .map(|(_, av)| av)
    }

    pub fn lookup_style_availability(&self, comp_name: &str, style_prop: &str) -> Option<&Availability> {
        let exact = format!("{}::{}", comp_name, style_prop);
        if let Some(av) = self.style_availability.get(&exact) {
            return Some(av);
        }
        self.style_availability.get(style_prop)
    }

    /// Export to a serializable `PortDef` (for `.port.json` or `.yuai` codegen).
    pub fn to_port_def(&self) -> PortDef {
        PortDef {
            name: self.name.clone(),
            kind: "target".into(),
            for_target: None,
            compatible_targets: Vec::new(),
            form: self.sample_target.form.clone(),
            default_version: self.default_version.clone(),
            capabilities: self.sample_target.capabilities.clone(),
            protocols: self.protocols.iter().cloned().collect(),
            global_props: Vec::new(),
            global_events: Vec::new(),
            style_types: self.style_types.clone(),
            style_groups: self.style_groups.clone(),
            style_group_availability: BTreeMap::new(),
            style_availability: BTreeMap::new(),
            variant_availability: BTreeMap::new(),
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

/// Generate a `.yuai` `port` or `pack` declaration from any `PortDef`.
pub fn port_def_to_yuai(def: &PortDef) -> String {
    let mut out = if def.is_pack() {
        if def.compatible_targets.len() > 1 {
            format!(
                "pack {} for [{}] {{\n",
                def.name,
                def.compatible_targets.join(", ")
            )
        } else if let Some(ft) = &def.for_target {
            format!("pack {} for {} {{\n", def.name, ft)
        } else {
            format!("pack {} {{\n", def.name)
        }
    } else {
        format!("port {} {{\n", def.name)
    };
    if !def.is_pack() {
        out.push_str(&format!("  form: {}\n", def.form));
    }
    if !def.capabilities.is_empty() {
        out.push_str(&format!("  capabilities: [{}]\n", def.capabilities.join(", ")));
    }
    if !def.protocols.is_empty() {
        out.push_str(&format!("  protocols: [{}]\n", def.protocols.join(", ")));
    }
    for p in &def.global_props {
        if let Some(d) = &p.default {
            out.push_str(&format!("  global property {}: {} = {}\n", p.name, p.ty, d.to_json()));
        } else if p.required {
            out.push_str(&format!("  global property {}: {}\n", p.name, p.ty));
        } else {
            out.push_str(&format!("  global property {}: {} = null\n", p.name, p.ty));
        }
    }
    for ev in &def.global_events {
        let ps: Vec<String> = ev.params.iter().map(|p| format!("{}: {}", p.name, p.ty)).collect();
        out.push_str(&format!("  global event {}({})\n", ev.name, ps.join(", ")));
    }
    for (tname, schema) in &def.style_types {
        out.push_str(&format!("  style_type {} = {}\n", tname, schema.to_yuai()));
    }
    for (gname, props) in &def.style_groups {
        out.push_str(&format!("  style_group {} {{\n", gname));
        for (k, v) in props {
            out.push_str(&format!("    {}: {};\n", k, v.to_yuai()));
        }
        out.push_str("  }\n");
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
        if !comp.style_groups.is_empty() {
            out.push_str(&format!("    styles: [{}]\n", comp.style_groups.join(", ")));
        }
        for (k, v) in &comp.styles {
            out.push_str(&format!("    style {}: {};\n", k, v.to_yuai()));
        }
        if !comp.omit_styles.is_empty() {
            out.push_str(&format!("    omit_styles: [{}]\n", comp.omit_styles.join(", ")));
        }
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
        if !comp.slots.default && comp.slots.named.is_empty() {
            out.push_str("    slot none\n");
        } else if comp.slots.default && !comp.slots.named.is_empty() {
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

/// Result of loading a target/pack manifest file (`.port.yuai`, `.pack.yuai`, `.port.json`, `.pack.json`, or `.yuai.json`).
#[derive(Debug, Clone)]
pub struct LoadedManifest {
    pub ports: Vec<PortDef>,
    pub bundle: Option<Bundle>,
}

/// Parse a `.port.json` or full `.yuai.json` `Bundle` JSON into `LoadedManifest`.
pub fn load_manifest_from_json(json: &str) -> Result<LoadedManifest, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("invalid manifest JSON: {}", e))?;
    // Full Yuai Bundle JSON (generated by `yuai to-json`) has `"version"` and `"ports"` + `"components"`
    if val.get("version").is_some() && val.get("ports").is_some() && val.get("entry").is_some() {
        let bundle: Bundle = serde_json::from_value(val)
            .map_err(|e| format!("invalid Yuai bundle JSON: {}", e))?;
        let ports = bundle.ports.clone();
        return Ok(LoadedManifest {
            ports,
            bundle: Some(bundle),
        });
    }
    let port: PortDef =
        serde_json::from_value(val).map_err(|e| format!("invalid port manifest JSON: {}", e))?;
    Ok(LoadedManifest {
        ports: vec![port],
        bundle: None,
    })
}

/// Parse a `.port.json` (or single-port `.yuai.json` Bundle) into a `PortDef`.
pub fn port_def_from_json(json: &str) -> Result<PortDef, String> {
    let loaded = load_manifest_from_json(json)?;
    loaded
        .ports
        .into_iter()
        .next()
        .ok_or_else(|| "manifest JSON contains no `port` or `pack` definitions".into())
}

/// Load a single manifest file (`.port.yuai`, `.pack.yuai`, `.port.json`, `.pack.json`, or `.yuai.json`).
pub fn load_manifest_file(
    path: &std::path::Path,
    known_ports: &[PortDef],
) -> Result<LoadedManifest, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read port manifest '{}': {}", path.display(), e))?;
    if path.extension().and_then(|s| s.to_str()) == Some("yuai") {
        let bundle = compiler::compile_with_ports(&raw, known_ports)
            .map_err(|e| format!("failed to compile manifest '{}': {}", path.display(), e))?;
        let ports = bundle.ports.clone();
        Ok(LoadedManifest {
            ports,
            bundle: Some(bundle),
        })
    } else {
        load_manifest_from_json(&raw)
    }
}

/// Load external manifests (`.port.yuai`, `.pack.yuai`, `.port.json`, `.pack.json`, or `.yuai.json`).
pub fn load_port_manifests(paths: &[std::path::PathBuf]) -> Result<Vec<PortDef>, String> {
    let mut out = Vec::new();
    for p in paths {
        let loaded = load_manifest_file(p, &out)?;
        out.extend(loaded.ports);
    }
    Ok(out)
}

/// Load external manifests returning both `PortDef`s AND any compiled `Bundle`s (for `module generic` adapters).
pub fn load_manifest_bundles(
    paths: &[std::path::PathBuf],
) -> Result<(Vec<PortDef>, Vec<Bundle>), String> {
    let mut ports = Vec::new();
    let mut bundles = Vec::new();
    for p in paths {
        let loaded = load_manifest_file(p, &ports)?;
        ports.extend(loaded.ports);
        if let Some(b) = loaded.bundle {
            if !b.components.is_empty()
                || !b.styles.is_empty()
                || !b.enums.is_empty()
                || !b.functions.is_empty()
            {
                bundles.push(b);
            }
        }
    }
    Ok((ports, bundles))
}

/// Multi-pack composed target defined via `[targets.<name>]` in `yuai.toml`.
#[derive(Debug, Clone)]
pub struct ComposedTargetConfig {
    pub alias: String,
    pub base: PortDef,
    pub packs: Vec<PortDef>,
}

/// Minimal project config loaded from `yuai.toml` (zero external TOML dependency).
/// Supports both legacy `targets = [...]` + `ports = [...]` AND `[targets.<name>]` (`base = ...`, `packs = [...]`).
#[derive(Debug, Clone, Default)]
pub struct ProjectConfig {
    pub targets: Vec<String>,
    pub ports: Vec<PortDef>,
    pub manifest_bundles: Vec<Bundle>,
    pub composed_targets: Vec<ComposedTargetConfig>,
    /// Explicit or auto-detected deployment floor versions per target (e.g. `{"ios": 17.0, "gtk4": 4.10}`).
    pub target_versions: BTreeMap<String, Version>,
    /// Explicit or auto-detected minimum versions per pack (e.g. `{"adwaita": 1.4}`).
    pub pack_versions: BTreeMap<String, Version>,
}

impl ProjectConfig {
    /// Parse a `yuai.toml` string rooted at `base_dir` for resolving relative manifest paths.
    pub fn from_toml(raw: &str, base_dir: &std::path::Path) -> Result<Self, String> {
        let mut cfg = Self::default();

        // 1. Legacy top-level `targets = [...]` and `ports = [...]` (only outside `[section]` headers)
        let mut top_level = String::new();
        let mut sections: BTreeMap<String, String> = BTreeMap::new();
        let mut current_section: Option<String> = None;
        for line in raw.lines() {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let sec = trimmed[1..trimmed.len() - 1].trim().to_string();
                current_section = Some(sec);
                continue;
            }
            if let Some(sec) = &current_section {
                let entry = sections.entry(sec.clone()).or_default();
                entry.push_str(line);
                entry.push('\n');
            } else {
                top_level.push_str(line);
                top_level.push('\n');
            }
        }

        cfg.targets = parse_toml_string_array(&top_level, "targets");
        let port_paths: Vec<std::path::PathBuf> = parse_toml_string_array(&top_level, "ports")
            .into_iter()
            .map(|rel| base_dir.join(rel))
            .collect();
        if !port_paths.is_empty() {
            let (ps, bs) = load_manifest_bundles(&port_paths)?;
            cfg.ports.extend(ps);
            cfg.manifest_bundles.extend(bs);
        }

        // 2. Composed `[targets.<name>]` sections (`base = "..."`, `packs = ["...", "..."]`, optional `min_version = "..."`)
        //    and optional `[packs.<name>]` (`min_version = "..."`).
        for (sec_name, body) in &sections {
            if let Some(pack_name) = sec_name.strip_prefix("packs.") {
                let pname = pack_name.trim().to_string();
                if let Some(raw_v) = parse_toml_string_value(body, "min_version") {
                    let v = Version::parse(&raw_v).ok_or_else(|| {
                        format!(
                            "invalid min_version '{}' in [packs.{}] in yuai.toml",
                            raw_v, pname
                        )
                    })?;
                    cfg.pack_versions.insert(pname, v);
                }
                continue;
            }
            if let Some(target_alias) = sec_name.strip_prefix("targets.") {
                let alias = target_alias.trim().to_string();
                if let Some(raw_v) = parse_toml_string_value(body, "min_version") {
                    let v = Version::parse(&raw_v).ok_or_else(|| {
                        format!(
                            "invalid min_version '{}' in [targets.{}] in yuai.toml",
                            raw_v, alias
                        )
                    })?;
                    cfg.target_versions.insert(alias.clone(), v);
                }
                let Some(base_rel) = parse_toml_string_value(body, "base") else {
                    // Version-only `[targets.<name>]` section without custom `base` manifest
                    if !cfg.targets.iter().any(|t| t.eq_ignore_ascii_case(&alias)) {
                        cfg.targets.push(alias);
                    }
                    continue;
                };
                let base_loaded = load_manifest_file(&base_dir.join(&base_rel), &cfg.ports)?;
                let base_port = base_loaded
                    .ports
                    .iter()
                    .find(|p| !p.is_pack())
                    .or_else(|| base_loaded.ports.first())
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "base manifest '{}' for [targets.{}] defines no `port`",
                            base_rel, alias
                        )
                    })?;
                if let Some(b) = base_loaded.bundle {
                    if !b.components.is_empty()
                        || !b.styles.is_empty()
                        || !b.enums.is_empty()
                        || !b.functions.is_empty()
                    {
                        cfg.manifest_bundles.push(b);
                    }
                }
                for p in &base_loaded.ports {
                    if !cfg.ports.iter().any(|ep| ep.name.eq_ignore_ascii_case(&p.name)) {
                        cfg.ports.push(p.clone());
                    }
                }

                let mut attached_packs = Vec::new();
                for pack_rel in parse_toml_string_array(body, "packs") {
                    let pack_loaded = load_manifest_file(&base_dir.join(&pack_rel), &cfg.ports)?;
                    if let Some(b) = pack_loaded.bundle {
                        if !b.components.is_empty()
                            || !b.styles.is_empty()
                            || !b.enums.is_empty()
                            || !b.functions.is_empty()
                        {
                            cfg.manifest_bundles.push(b);
                        }
                    }
                    for pk in pack_loaded.ports {
                        if !pk.is_compatible_with(&base_port.name) {
                            return Err(format!(
                                "pack '{}' in [targets.{}] is not compatible with base target '{}'",
                                pk.name, alias, base_port.name
                            ));
                        }
                        if !cfg.ports.iter().any(|ep| ep.name.eq_ignore_ascii_case(&pk.name)) {
                            cfg.ports.push(pk.clone());
                        }
                        attached_packs.push(pk);
                    }
                }

                if !cfg.targets.iter().any(|t| t.eq_ignore_ascii_case(&alias)) {
                    cfg.targets.push(alias.clone());
                }
                cfg.composed_targets.push(ComposedTargetConfig {
                    alias,
                    base: base_port,
                    packs: attached_packs,
                });
            }
        }

        Ok(cfg)
    }

    /// Resolve composed `PortCapabilities` for a target name (alias or base port name).
    pub fn resolve_composed(&self, name: &str) -> Result<Option<PortCapabilities>, String> {
        if let Some(ct) = self.composed_targets.iter().find(|c| {
            c.alias.eq_ignore_ascii_case(name) || c.base.name.eq_ignore_ascii_case(name)
        }) {
            let mut caps = PortCapabilities::from_port_def(&ct.base);
            for pk in &ct.packs {
                caps.attach_pack(pk)?;
            }
            return Ok(Some(caps));
        }
        Ok(None)
    }
}

/// Walk up from `start_path` looking for `yuai.toml` and load its targets, ports, packs, and manifest bundles.
/// Also auto-detects deployment floor versions from surrounding native build files (`Package.swift`, `project.pbxproj`,
/// `Info.plist`, `build.gradle(.kts)`, `Cargo.toml`, `*.csproj`) so users don't have to duplicate version config.
pub fn discover_project_config(start_path: &std::path::Path) -> ProjectConfig {
    let start_dir = if start_path.is_dir() {
        start_path.to_path_buf()
    } else {
        start_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf()
    };
    let mut cfg = ProjectConfig::default();
    let mut project_root = start_dir.clone();
    let mut dir: Option<&std::path::Path> = Some(start_dir.as_path());
    while let Some(d) = dir {
        let cfg_path = d.join("yuai.toml");
        if cfg_path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
                if let Ok(loaded) = ProjectConfig::from_toml(&raw, d) {
                    cfg = loaded;
                    project_root = d.to_path_buf();
                    break;
                }
            }
        }
        dir = d.parent();
    }
    // Auto-detect native build-file target versions (explicit `yuai.toml` entries win).
    for (target, ver) in detect_target_versions(&project_root) {
        cfg.target_versions.entry(target).or_insert(ver);
    }
    cfg
}

/// Auto-detect deployment floor versions from native project build files in `project_dir`
/// (and immediate platform subdirectories like `ios/`, `macos/`, `android/`, `gtk/`, `winui/`).
pub fn detect_target_versions(project_dir: &std::path::Path) -> BTreeMap<String, Version> {
    let mut out = BTreeMap::new();
    let mut search_dirs = vec![project_dir.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(project_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if !name.starts_with('.')
                        && !matches!(name, "target" | "node_modules" | "dist" | "build")
                    {
                        search_dirs.push(p);
                    }
                }
            }
        }
    }
    for dir in &search_dirs {
        // 1. SwiftPM `Package.swift`: `.iOS(.v17)` / `.iOS("17.0")` / `.macOS(.v14)`
        let pkg_swift = dir.join("Package.swift");
        if let Ok(raw) = std::fs::read_to_string(&pkg_swift) {
            if let Some(v) = extract_swift_platform_version(&raw, ".iOS(") {
                out.entry("ios".to_string()).or_insert(v);
            }
            if let Some(v) = extract_swift_platform_version(&raw, ".macOS(") {
                out.entry("macos".to_string()).or_insert(v);
            }
        }
        // 2. Xcode `*.xcodeproj/project.pbxproj`
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("xcodeproj") {
                    if let Ok(raw) = std::fs::read_to_string(p.join("project.pbxproj")) {
                        if let Some(v) = extract_pbxproj_version(&raw, "IPHONEOS_DEPLOYMENT_TARGET") {
                            out.entry("ios".to_string()).or_insert(v);
                        }
                        if let Some(v) = extract_pbxproj_version(&raw, "MACOSX_DEPLOYMENT_TARGET") {
                            out.entry("macos".to_string()).or_insert(v);
                        }
                    }
                }
                // 6. .NET / WinUI `*.csproj`: `<TargetPlatformMinVersion>10.0.19041.0</TargetPlatformMinVersion>`
                if p.extension().and_then(|e| e.to_str()) == Some("csproj") {
                    if let Ok(raw) = std::fs::read_to_string(&p) {
                        if let Some(v) = extract_xml_tag_version(&raw, "TargetPlatformMinVersion") {
                            out.entry("winui".to_string()).or_insert(v);
                        }
                    }
                }
            }
        }
        // 3. Apple `Info.plist`: `<key>MinimumOSVersion</key><string>17.0</string>`
        let plist = dir.join("Info.plist");
        if let Ok(raw) = std::fs::read_to_string(&plist) {
            if let Some(idx) = raw.find("<key>MinimumOSVersion</key>") {
                if let Some(v) = extract_xml_tag_version(&raw[idx..], "string") {
                    out.entry("ios".to_string()).or_insert(v);
                }
            }
        }
        // 4. Android `build.gradle.kts` / `build.gradle`: `minSdk = 26` / `minSdkVersion 26`
        for gradle_name in ["build.gradle.kts", "build.gradle"] {
            if let Ok(raw) = std::fs::read_to_string(dir.join(gradle_name)) {
                if let Some(v) = extract_gradle_min_sdk(&raw) {
                    out.entry("android".to_string()).or_insert(v);
                }
            }
        }
        // 5. Rust GTK4 `Cargo.toml`: `gtk4 = { ..., features = ["v4_10"] }`
        if let Ok(raw) = std::fs::read_to_string(dir.join("Cargo.toml")) {
            if let Some(v) = extract_cargo_gtk4_version(&raw) {
                out.entry("gtk4".to_string()).or_insert(v);
            }
        }
    }
    out
}

fn extract_swift_platform_version(raw: &str, marker: &str) -> Option<Version> {
    let idx = raw.find(marker)?;
    let after = raw[idx + marker.len()..].trim_start();
    let end = after.find(')')?;
    let arg = after[..end].trim();
    if let Some(stripped) = arg.strip_prefix(".v") {
        let ver = stripped.replace('_', ".");
        return Version::parse(&ver);
    }
    if let Some(stripped) = arg.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Version::parse(stripped);
    }
    None
}

fn extract_pbxproj_version(raw: &str, key: &str) -> Option<Version> {
    for line in raw.lines() {
        if let Some(idx) = line.find(key) {
            let after = line[idx + key.len()..].trim_start();
            if let Some(val) = after.strip_prefix('=') {
                let cleaned = val.trim().trim_end_matches(';').trim().trim_matches('"');
                if let Some(v) = Version::parse(cleaned) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn extract_xml_tag_version(raw: &str, tag: &str) -> Option<Version> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = raw.find(&open)? + open.len();
    let end = raw[start..].find(&close)?;
    Version::parse(raw[start..start + end].trim())
}

fn extract_gradle_min_sdk(raw: &str) -> Option<Version> {
    for line in raw.lines() {
        for prefix in ["minSdk =", "minSdk=", "minSdk ", "minSdkVersion "] {
            if let Some(idx) = line.find(prefix) {
                let rest = &line[idx + prefix.len()..];
                let num: String = rest
                    .trim()
                    .trim_matches(['(', ')'])
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if let Some(v) = Version::parse(&num) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn extract_cargo_gtk4_version(raw: &str) -> Option<Version> {
    let mut best: Option<Version> = None;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("gtk4") && t.contains("v4_") {
            let mut rest = t;
            while let Some(idx) = rest.find("v4_") {
                let after = &rest[idx + 1..];
                let token: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '_')
                    .collect();
                let dotted = token.replace('_', ".");
                if let Some(v) = Version::parse(&dotted) {
                    if best.as_ref().is_none_or(|b| &v > b) {
                        best = Some(v);
                    }
                }
                rest = &rest[idx + 3..];
            }
        }
    }
    best
}

fn parse_toml_string_value(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let after_eq = after_eq.trim();
                if let Some(stripped) = after_eq.strip_prefix('"') {
                    if let Some(end) = stripped.find('"') {
                        return Some(stripped[..end].to_string());
                    }
                }
            }
        }
    }
    None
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
                packs: Vec::new(),
                protocols: ["a11y", "tooltip", "focus", "shortcuts"].into_iter().map(String::from).collect(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                style_types: BTreeMap::new(),
                style_groups: BTreeMap::new(),
                component_styles: BTreeMap::new(),
                events,
                normalizes: BTreeMap::new(),
                ..Default::default()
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
                packs: Vec::new(),
                protocols: ["a11y", "focus"].into_iter().map(String::from).collect(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                style_types: BTreeMap::new(),
                style_groups: BTreeMap::new(),
                component_styles: BTreeMap::new(),
                events,
                normalizes: BTreeMap::new(),
                ..Default::default()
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
                packs: Vec::new(),
                protocols: ["a11y", "tooltip", "focus", "shortcuts"].into_iter().map(String::from).collect(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                style_types: BTreeMap::new(),
                style_groups: BTreeMap::new(),
                component_styles: BTreeMap::new(),
                events,
                normalizes: BTreeMap::new(),
                ..Default::default()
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
                packs: Vec::new(),
                protocols: ["focus", "shortcuts"].into_iter().map(String::from).collect(),
                primitives,
                widgets: BTreeSet::new(),
                styles,
                style_types: BTreeMap::new(),
                style_groups: BTreeMap::new(),
                component_styles: BTreeMap::new(),
                events,
                normalizes,
                ..Default::default()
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
    pub detail: Option<String>,
}

impl Diagnostic {
    pub fn is_warning(&self) -> bool {
        self.code.starts_with('W')
    }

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
        let mut out = match self.code {
            "E0104" => format!(
                "error[{}]: target component `<{}>` is not provided by: {}\n",
                self.code, self.prop_name, missing
            ),
            "E0105" => format!(
                "error[{}]: style property `{}` is not valid on component ({})\n",
                self.code,
                self.prop_name,
                self.detail.as_deref().unwrap_or(&missing)
            ),
            "E0106" => format!(
                "error[{}]: invalid style value for `{}` ({})\n",
                self.code,
                self.prop_name,
                self.detail.as_deref().unwrap_or(&missing)
            ),
            "E0107" => format!(
                "error[{}]: `{}` requires a newer target version ({})\n",
                self.code,
                self.prop_name,
                self.detail.as_deref().unwrap_or(&missing)
            ),
            "E0108" => format!(
                "error[{}]: `{}` was removed in this target version ({})\n",
                self.code,
                self.prop_name,
                self.detail.as_deref().unwrap_or(&missing)
            ),
            "W0109" => format!(
                "warning[{}]: `{}` is deprecated ({})\n",
                self.code,
                self.prop_name,
                self.detail.as_deref().unwrap_or(&missing)
            ),
            _ => format!(
                "error[{}]: style property `{}` is not provided by: {}\n",
                self.code, self.prop_name, missing
            ),
        };
        out.push_str(&format!("{}--> {}:{}:{}\n", pad, path, self.line, self.col));
        out.push_str(&format!("{} |\n", pad));
        out.push_str(&format!("{} | {}\n", gutter, self.line_text));
        if matches!(self.code, "E0105" | "E0106" | "E0107" | "E0108" | "W0109") {
            if let Some(ref d) = self.detail {
                out.push_str(&format!("{} | {}{} {}\n", pad, caret_pad, carets, d));
            }
        } else {
            out.push_str(&format!(
                "{} | {}{} provided by: {}\n",
                pad, caret_pad, carets, supported
            ));
        }
        if !self.supported_on.is_empty() {
            if self.code == "E0104" {
                out.push_str(&format!(
                    "{} = help: wrap `<{}>` in `when target {{ port({}) => ... }}`\n",
                    pad,
                    self.prop_name,
                    self.supported_on.join(" || port(")
                ));
            } else if self.code == "E0102" || self.code == "E0103" {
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

/// Check a `.yuai` source file against target port names with explicit `.port.yuai`/`.port.json` manifests
/// plus automatic `yuai.toml` discovery (including multi-pack `[targets.<name>]` compositions).
pub fn check_file_with_ports(
    path: &std::path::Path,
    target_names: &[String],
    explicit_ports: &[PortDef],
) -> Result<Vec<Diagnostic>, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    let cfg = discover_project_config(path);
    let mut all_extra: Vec<PortDef> = explicit_ports.to_vec();
    for dp in &cfg.ports {
        if !all_extra.iter().any(|p| p.name.eq_ignore_ascii_case(&dp.name)) {
            all_extra.push(dp.clone());
        }
    }

    // Pre-resolve active targets so inactive `when target` arms can be pruned during compilation
    let active_sample_targets: Option<Vec<Target>> =
        resolve_ports_with_config(target_names, None, &all_extra, Some(&cfg))
            .ok()
            .map(|ps| ps.into_iter().map(|p| p.sample_target).collect());

    if let Ok(bundle) = compiler::compile_with_options(
        &source,
        &all_extra,
        &cfg.manifest_bundles,
        active_sample_targets.as_deref(),
    ) {
        if let Ok(diags) =
            check_source_with_bundle_and_config(&source, &bundle, target_names, &all_extra, Some(&cfg))
        {
            return Ok(diags);
        }
    }
    let bundle = compiler::compile_file_with_options(
        path,
        &all_extra,
        &cfg.manifest_bundles,
        active_sample_targets.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    check_source_with_bundle_and_config(&source, &bundle, target_names, &all_extra, Some(&cfg))
}

/// Check a `.yuai` source string against a list of target port names (supports custom `port` declarations).
pub fn check_source(source: &str, target_names: &[String]) -> Result<Vec<Diagnostic>, String> {
    check_source_with_ports(source, target_names, &[])
}

/// Check a `.yuai` source string against target port names with external manifests.
pub fn check_source_with_ports(
    source: &str,
    target_names: &[String],
    extra_ports: &[PortDef],
) -> Result<Vec<Diagnostic>, String> {
    check_source_with_config(source, target_names, extra_ports, &[], None)
}

/// Check a `.yuai` source string with explicit ports, manifest bundles (`module generic`), and optional `ProjectConfig`.
pub fn check_source_with_config(
    source: &str,
    target_names: &[String],
    extra_ports: &[PortDef],
    manifest_bundles: &[Bundle],
    cfg: Option<&ProjectConfig>,
) -> Result<Vec<Diagnostic>, String> {
    let active_sample_targets: Option<Vec<Target>> =
        resolve_ports_with_config(target_names, None, extra_ports, cfg)
            .ok()
            .map(|ps| ps.into_iter().map(|p| p.sample_target).collect());
    let bundle = compiler::compile_with_options(
        source,
        extra_ports,
        manifest_bundles,
        active_sample_targets.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    check_source_with_bundle_and_config(source, &bundle, target_names, extra_ports, cfg)
}

fn check_source_with_bundle_and_config(
    source: &str,
    bundle: &Bundle,
    target_names: &[String],
    extra_ports: &[PortDef],
    cfg: Option<&ProjectConfig>,
) -> Result<Vec<Diagnostic>, String> {
    let ports = resolve_ports_with_config(target_names, Some(bundle), extra_ports, cfg)?;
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
                    detail: None,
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
                            detail: None,
                        });
                    }
                }
            }
        }
    }

    // Check target/pack components (`E0104`), per-component style membership (`E0105`),
    // and static style value schemas (`E0106`).
    let port_refs: Vec<&PortCapabilities> = ports.iter().collect();
    for comp in &bundle.components {
        check_target_components_in_nodes(
            bundle,
            comp,
            &comp.render,
            &port_refs,
            &lines,
            &mut diagnostics,
        );
    }

    Ok(diagnostics)
}

fn check_style_on_component(
    bundle: &Bundle,
    comp_name: &str,
    style: &StyleDef,
    active_ports: &[&PortCapabilities],
    lines: &[&str],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let check_props = |props: &[crate::ir::StyleProp],
                       ports_slice: &[&PortCapabilities],
                       diags: &mut Vec<Diagnostic>| {
        for prop in props {
            for p in ports_slice {
                if !p.provides_widget(comp_name) {
                    continue;
                }
                let Some(allowed_map) = p.allowed_styles_for(comp_name) else {
                    continue;
                };
                if prop.name.starts_with("--")
                    && (p.name.eq_ignore_ascii_case("web")
                        || p.sample_target
                            .capabilities
                            .iter()
                            .any(|c| c == "css_custom_properties"))
                {
                    continue;
                }
                let schema_opt = allowed_map.get(&prop.name).or_else(|| {
                    canonical_style_aliases(&prop.name)
                        .iter()
                        .find_map(|alias| allowed_map.get(*alias))
                });
                if let Some(schema) = schema_opt {
                    if let Some(avail) = p.lookup_style_availability(comp_name, &prop.name) {
                        let (owner, active_ver) = p.effective_version_for(comp_name);
                        let (line_no, col_no, line_text) = find_prop_location(lines, &prop.name);
                        emit_availability_diag(
                            avail,
                            &owner,
                            active_ver,
                            &prop.name,
                            &format!("style `{}` on `<{}>`", prop.name, comp_name),
                            line_no,
                            col_no,
                            line_text,
                            diags,
                        );
                    }
                    if let StyleValue::Static(raw_val) = &prop.value {
                        if let Err(reason) = schema.validate(raw_val, &p.style_types) {
                            let (line_no, col_no, line_text) =
                                find_prop_location(lines, &prop.name);
                            diags.push(Diagnostic {
                                code: "E0106",
                                prop_name: prop.name.clone(),
                                line: line_no,
                                col: col_no,
                                line_text,
                                missing_on: vec![p.name.clone()],
                                supported_on: Vec::new(),
                                detail: Some(format!(
                                    "on `<{}>` (target `{}`): {}",
                                    comp_name, p.name, reason
                                )),
                            });
                        }
                    }
                } else {
                    let (line_no, col_no, line_text) = find_prop_location(lines, &prop.name);
                    diags.push(Diagnostic {
                        code: "E0105",
                        prop_name: prop.name.clone(),
                        line: line_no,
                        col: col_no,
                        line_text,
                        missing_on: vec![p.name.clone()],
                        supported_on: Vec::new(),
                        detail: Some(format!(
                            "component `<{}>` on target `{}` does not accept style `{}`",
                            comp_name, p.name, prop.name
                        )),
                    });
                }
            }
        }
    };

    check_props(&style.props, active_ports, diagnostics);
    for rule in &style.rules {
        let narrowed_owned: Vec<PortCapabilities> = active_ports
            .iter()
            .filter(|p| target_matches_port_pred(&p.sample_target, &rule.predicate, &bundle.targets))
            .map(|p| p.narrowed_for_predicate(&rule.predicate, &bundle.targets))
            .collect();
        let narrowed: Vec<&PortCapabilities> = narrowed_owned.iter().collect();
        if !narrowed.is_empty() {
            check_props(&rule.props, &narrowed, diagnostics);
        }
    }
    for srule in &style.state_rules {
        check_props(&srule.props, active_ports, diagnostics);
    }
}

fn find_prop_location(lines: &[&str], prop_name: &str) -> (usize, usize, String) {
    for (idx, line) in lines.iter().enumerate() {
        if let Some(pos) = line.find(prop_name) {
            let after = &line[pos + prop_name.len()..];
            if after.trim_start().starts_with(':') {
                return (idx + 1, pos + 1, (*line).to_string());
            }
        }
    }
    (1, 1, lines.first().copied().unwrap_or("").to_string())
}

fn check_target_components_in_nodes(
    bundle: &Bundle,
    enclosing: &crate::ir::ComponentDef,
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
                    let narrowed_owned: Vec<PortCapabilities> = match pred {
                        TargetPredicate::Any => active_ports
                            .iter()
                            .copied()
                            .filter(|p| !matched_earlier.contains(&p.name))
                            .cloned()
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
                            .map(|p| p.narrowed_for_predicate(pred, &bundle.targets))
                            .collect(),
                    };
                    // Only mark a port as fully consumed by an earlier arm if the predicate has
                    // no version guard (so `ios >= 17.0 => ...; ios => ...` still checks the fallback!).
                    if !predicate_has_version_guard(pred, &bundle.targets) {
                        for p in &narrowed_owned {
                            matched_earlier.insert(p.name.clone());
                        }
                    }
                    let narrowed: Vec<&PortCapabilities> = narrowed_owned.iter().collect();
                    check_target_components_in_nodes(
                        bundle,
                        enclosing,
                        body,
                        &narrowed,
                        lines,
                        diagnostics,
                    );
                }
            }
            UiNode::ComponentRef {
                name,
                style_ref,
                extra_styles,
                props,
                events,
                children,
                ..
            } => {
                if let Some(wdef) = bundle.get_widget(name) {
                    if (wdef.provider_port.is_some() || wdef.provider_pack.is_some())
                        && wdef.fallback.is_empty()
                    {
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
                                detail: None,
                            });
                        }
                    }
                    // Validate version availability for component, props, and events (`E0107`, `E0108`, `W0109`).
                    let short = name.rsplit("::").next().unwrap_or(name);
                    let (line_no, col_no, line_text) = find_tag_location(lines, name, short);
                    for p in active_ports {
                        if !p.provides_widget(name) {
                            continue;
                        }
                        let (owner, active_ver) = p.effective_version_for(name);
                        if let Some(avail) = p.component_availability.get(name) {
                            emit_availability_diag(
                                avail,
                                &owner,
                                active_ver,
                                name,
                                &format!("component `<{}>`", name),
                                line_no,
                                col_no,
                                line_text.clone(),
                                diagnostics,
                            );
                        }
                        for (prop_name, _) in props {
                            if let Some(avail) = p.lookup_prop_availability(name, prop_name) {
                                emit_availability_diag(
                                    avail,
                                    &owner,
                                    active_ver,
                                    prop_name,
                                    &format!("property `{}` on `<{}>`", prop_name, name),
                                    line_no,
                                    col_no,
                                    line_text.clone(),
                                    diagnostics,
                                );
                            }
                        }
                        for ev in events {
                            if let Some(avail) = p.lookup_event_availability(name, &ev.event) {
                                emit_availability_diag(
                                    avail,
                                    &owner,
                                    active_ver,
                                    &ev.event,
                                    &format!("event `{}` on `<{}>`", ev.event, name),
                                    line_no,
                                    col_no,
                                    line_text.clone(),
                                    diagnostics,
                                );
                            }
                        }
                    }
                    // Validate per-component styles (E0105) & static value schemas (E0106)
                    for sref in style_ref.iter().chain(extra_styles.iter()) {
                        if let Some(sdef) = bundle.resolve_style(enclosing, &sref.name) {
                            check_style_on_component(
                                bundle,
                                name,
                                sdef,
                                active_ports,
                                lines,
                                diagnostics,
                            );
                        }
                    }
                }
                check_target_components_in_nodes(
                    bundle,
                    enclosing,
                    children,
                    active_ports,
                    lines,
                    diagnostics,
                );
            }
            UiNode::Element { children, .. } | UiNode::SlotFill { children, .. } => {
                check_target_components_in_nodes(
                    bundle,
                    enclosing,
                    children,
                    active_ports,
                    lines,
                    diagnostics,
                );
            }
            UiNode::WhenValue { arms, .. } => {
                for (_, body) in arms {
                    check_target_components_in_nodes(
                        bundle,
                        enclosing,
                        body,
                        active_ports,
                        lines,
                        diagnostics,
                    );
                }
            }
            UiNode::Let { body, .. } | UiNode::For { body, .. } => {
                check_target_components_in_nodes(
                    bundle,
                    enclosing,
                    body,
                    active_ports,
                    lines,
                    diagnostics,
                );
            }
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                check_target_components_in_nodes(
                    bundle,
                    enclosing,
                    then_branch,
                    active_ports,
                    lines,
                    diagnostics,
                );
                check_target_components_in_nodes(
                    bundle,
                    enclosing,
                    else_branch,
                    active_ports,
                    lines,
                    diagnostics,
                );
            }
            UiNode::TextStatic(_)
            | UiNode::TextExpr(_)
            | UiNode::HostListener { .. }
            | UiNode::Slot { .. } => {}
        }
    }
}

fn predicate_has_version_guard(pred: &TargetPredicate, named: &[TargetDef]) -> bool {
    match pred {
        TargetPredicate::VersionGte(_)
        | TargetPredicate::VersionLt(_)
        | TargetPredicate::PackVersionGte(_, _)
        | TargetPredicate::PackVersionLt(_, _) => true,
        TargetPredicate::And(a, b) | TargetPredicate::Or(a, b) => {
            predicate_has_version_guard(a, named) || predicate_has_version_guard(b, named)
        }
        TargetPredicate::Not(inner) => predicate_has_version_guard(inner, named),
        TargetPredicate::Named(name) => named
            .iter()
            .find(|t| t.name == *name)
            .is_some_and(|t| predicate_has_version_guard(&t.predicate, named)),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_availability_diag(
    avail: &Availability,
    owner: &str,
    active_ver: Option<&Version>,
    prop_name: &str,
    subject: &str,
    line: usize,
    col: usize,
    line_text: String,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(floor) = active_ver else {
        return;
    };
    if let Some(rem) = &avail.removed {
        if floor >= rem {
            let note = avail
                .note
                .as_deref()
                .map(|n| format!(" ({})", n))
                .unwrap_or_default();
            diagnostics.push(Diagnostic {
                code: "E0108",
                prop_name: prop_name.to_string(),
                line,
                col,
                line_text,
                missing_on: vec![owner.to_string()],
                supported_on: Vec::new(),
                detail: Some(format!(
                    "{} was removed in {} {} (target floor is {}){}",
                    subject, owner, rem, floor, note
                )),
            });
            return;
        }
    }
    if let Some(req) = &avail.since {
        if floor < req {
            diagnostics.push(Diagnostic {
                code: "E0107",
                prop_name: prop_name.to_string(),
                line,
                col,
                line_text,
                missing_on: vec![owner.to_string()],
                supported_on: Vec::new(),
                detail: Some(format!(
                    "{} requires {} >= {}, but target floor is {} — bump your deployment target or guard with `when target {{ {} >= {} => ... }}`",
                    subject, owner, req, floor, owner, req
                )),
            });
            return;
        }
    }
    if let Some(dep) = &avail.deprecated {
        if floor >= dep {
            let note = avail
                .note
                .as_deref()
                .map(|n| format!(" — {}", n))
                .unwrap_or_default();
            diagnostics.push(Diagnostic {
                code: "W0109",
                prop_name: prop_name.to_string(),
                line,
                col,
                line_text,
                missing_on: vec![owner.to_string()],
                supported_on: Vec::new(),
                detail: Some(format!(
                    "{} was deprecated in {} {}{}",
                    subject, owner, dep, note
                )),
            });
        }
    }
}

fn find_tag_location(lines: &[&str], full: &str, short: &str) -> (usize, usize, String) {
    let needle_dot = format!("<{}", full.replace("::", "."));
    let needle_full = format!("<{}", full);
    let needle_short = format!("<{}", short);
    for needle in [&needle_dot, &needle_full, &needle_short] {
        for (idx, line) in lines.iter().enumerate() {
            if let Some(pos) = line.find(needle.as_str()) {
                return (idx + 1, pos + 1, (*line).to_string());
            }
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
                    detail: None,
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

fn parse_target_spec(raw: &str) -> Result<(String, Option<Version>), String> {
    if let Some((name, ver_str)) = raw.split_once(">=").or_else(|| raw.split_once('@')) {
        let v = Version::parse(ver_str.trim())
            .ok_or_else(|| format!("invalid target version in '{}'", raw))?;
        Ok((name.trim().to_string(), Some(v)))
    } else {
        Ok((raw.trim().to_string(), None))
    }
}

fn resolve_ports_with_config(
    names: &[String],
    bundle: Option<&Bundle>,
    extra_ports: &[PortDef],
    cfg: Option<&ProjectConfig>,
) -> Result<Vec<PortCapabilities>, String> {
    let mut out = Vec::new();
    for raw_spec in names {
        let (n, cli_ver) = parse_target_spec(raw_spec)?;
        let n = n.as_str();
        let mut caps = if let Some(c) = cfg {
            if let Some(composed) = c.resolve_composed(n)? {
                composed
            } else {
                resolve_single_port(n, bundle, extra_ports)?
            }
        } else {
            resolve_single_port(n, bundle, extra_ports)?
        };

        // Apply version precedence: CLI override > yuai.toml / auto-detected native build file > manifest default.
        if let Some(v) = cli_ver {
            caps.sample_target.version = Some(v.to_string());
            caps.active_version = Some(v);
        } else if let Some(c) = cfg {
            if let Some(v) = c
                .target_versions
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&caps.name) || k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.clone())
            {
                caps.sample_target.version = Some(v.to_string());
                caps.active_version = Some(v);
            }
            for (pk, pv) in &c.pack_versions {
                if caps.provides_pack(pk) {
                    caps.sample_target
                        .pack_versions
                        .insert(pk.clone(), pv.to_string());
                    caps.active_pack_versions.insert(pk.clone(), pv.clone());
                }
            }
        }
        out.push(caps);
    }
    Ok(out)
}

fn resolve_single_port(
    n: &str,
    bundle: Option<&Bundle>,
    extra_ports: &[PortDef],
) -> Result<PortCapabilities, String> {
    let mut caps = extra_ports
        .iter()
        .find(|p| !p.is_pack() && p.name.eq_ignore_ascii_case(n))
        .map(PortCapabilities::from_port_def)
        .or_else(|| {
            bundle
                .and_then(|b| b.ports.iter().find(|p| !p.is_pack() && p.name.eq_ignore_ascii_case(n)))
                .map(PortCapabilities::from_port_def)
        })
        .or_else(|| builtin_port(n))
        .ok_or_else(|| {
            format!(
                "unknown target port '{}' (pass `--port-manifest`, add it to `yuai.toml`, declare `port {} {{ ... }}`, or use built-in: web, ios, macos, tui)",
                n, n
            )
        })?;

    // Auto-attach any explicitly supplied or inline-declared packs compatible with this target
    let mut seen_packs: BTreeSet<String> = BTreeSet::new();
    let target_name = caps.name.clone();
    for pk in extra_ports
        .iter()
        .chain(bundle.map(|b| b.ports.as_slice()).unwrap_or(&[]).iter())
        .filter(|p| p.is_pack() && p.is_compatible_with(&target_name))
    {
        if seen_packs.insert(pk.name.to_ascii_lowercase()) {
            caps.attach_pack(pk)?;
        }
    }
    Ok(caps)
}

fn target_matches_port_pred(target: &Target, pred: &TargetPredicate, named: &[TargetDef]) -> bool {
    match pred {
        TargetPredicate::Port(p) => target.port.eq_ignore_ascii_case(p),
        TargetPredicate::Pack(p) => target.packs.iter().any(|k| k.eq_ignore_ascii_case(p)),
        TargetPredicate::Not(inner) => match inner.as_ref() {
            TargetPredicate::Port(p) => !target.port.eq_ignore_ascii_case(p),
            TargetPredicate::Pack(p) => !target.packs.iter().any(|k| k.eq_ignore_ascii_case(p)),
            _ => true,
        },
        TargetPredicate::Named(name) => named
            .iter()
            .find(|t| t.name == *name)
            .map(|t| target_matches_port_pred(target, &t.predicate, named))
            .unwrap_or_else(|| target.port.eq_ignore_ascii_case(name)),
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
        if bytes[i..].starts_with(b"style")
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

        // Direct pseudo-state shorthand `:hover { ... }`, `:focus { ... }`, `:disabled { ... }`
        if src.as_bytes()[i] == b':' {
            i += 1;
            while i < body_end && (is_ident_char(src.as_bytes()[i]) || src.as_bytes()[i] == b'-') {
                i += 1;
            }
            skip_ws_and_comments(src, &mut i, body_end);
            if i < body_end && src.as_bytes()[i] == b'{' {
                if let Some(arm_end) = find_matching_brace(src, i) {
                    top_props.extend(scan_props_in_range(src, i + 1, arm_end));
                    i = arm_end + 1;
                    continue;
                }
            }
        }

        if src.as_bytes()[i..body_end].starts_with(b"when")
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
                            while k + 1 < when_end && &src.as_bytes()[k..k + 2] != b"=>" {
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
                        while k + 1 < when_end && &src.as_bytes()[k..k + 2] != b"=>" {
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

/// Canonical cross-target style property aliases so portable style blocks work cleanly
/// across ports that use platform-native spellings (e.g. `corner-radius` vs `border-radius`).
fn canonical_style_aliases(name: &str) -> &'static [&'static str] {
    match name {
        "border-radius" => &["corner-radius"],
        "corner-radius" => &["border-radius"],
        "max-lines" => &["line-limit"],
        "line-limit" => &["max-lines"],
        "box-shadow" => &["shadow", "shadow-elevation", "elevation"],
        "shadow" => &["box-shadow", "shadow-elevation", "elevation"],
        "shadow-elevation" => &["elevation", "shadow", "box-shadow"],
        "elevation" => &["shadow-elevation", "shadow", "box-shadow"],
        "background" => &["background-color"],
        "background-color" => &["background"],
        _ => &[],
    }
}
