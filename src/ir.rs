use crate::value::Value;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const BUNDLE_VERSION: u16 = 13;

/// Language-owned semantic attributes (`yuai:*`) valid on any component across any target.
/// Targets translate these to native accessibility, testing, tooltip, and focus APIs.
pub const YUAI_PROTOCOL_ATTRS: &[&str] = &[
    "yuai:key",
    "yuai:test-id",
    "yuai:role",
    "yuai:label",
    "yuai:hint",
    "yuai:live",
    "yuai:expanded",
    "yuai:selected",
    "yuai:disabled",
    "yuai:tooltip",
    "yuai:autofocus",
    "yuai:focus-trap",
];

pub fn is_yuai_protocol_attr(name: &str) -> bool {
    YUAI_PROTOCOL_ATTRS.contains(&name)
}

/// Built-in portable UI primitive names (rendered natively by each Output Driver).
pub const PORTABLE_PRIMITIVES: &[&str] = &[
    "Box",
    "Column",
    "Row",
    "Spacer",
    "Heading",
    "Text",
    "Span",
    "Code",
    "Link",
    "Button",
    "Input",
    "Textarea",
    "Select",
    "Option",
    "Checkbox",
    "Toggle",
    "Form",
    "List",
    "Item",
    "Divider",
    "Layer",
    "Host",
    "ScrollView",
    "VirtualList",
];

pub fn is_portable_primitive(tag: &str) -> bool {
    PORTABLE_PRIMITIVES.contains(&tag)
}

/// Minimal inferred port capabilities required unconditionally by a compiled bundle.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BundleRequires {
    pub tags: BTreeSet<String>,
    pub styles: BTreeSet<String>,
    pub events: BTreeSet<String>,
}

/// Compiled immutable Yuai bytecode bundle (.ybc) — 100% renderer-agnostic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bundle {
    pub version: u16,
    pub entry: String,
    pub targets: Vec<TargetDef>,
    pub requires: BundleRequires,
    pub schemas: Vec<SchemaDef>,
    #[serde(default)]
    pub enums: Vec<EnumDef>,
    #[serde(default)]
    pub themes: Vec<ThemeDef>,
    #[serde(default)]
    pub styles: Vec<StyleDef>,
    #[serde(default)]
    pub stores: Vec<StoreDef>,
    #[serde(default)]
    pub functions: Vec<FunDef>,
    #[serde(default)]
    pub widgets: Vec<WidgetDef>,
    #[serde(default)]
    pub ports: Vec<PortDef>,
    pub sources: Vec<SourceDef>,
    pub components: Vec<ComponentDef>,
    #[serde(default)]
    pub tests: Vec<TestDef>,
}

impl Bundle {
    pub fn to_bytes(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_allocvec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }

    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn get_component(&self, name: &str) -> Option<&ComponentDef> {
        self.components.iter().find(|c| c.name == name)
    }

    pub fn get_widget(&self, name: &str) -> Option<&WidgetDef> {
        self.widgets.iter().find(|w| w.name == name)
    }

    pub fn get_function(&self, name: &str) -> Option<&FunDef> {
        self.functions.iter().find(|f| f.name == name)
    }

    pub fn get_port(&self, name: &str) -> Option<&PortDef> {
        self.ports
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn get_store(&self, name: &str) -> Option<&StoreDef> {
        self.stores.iter().find(|s| s.name == name)
    }

    pub fn find_style(&self, class_name: &str) -> Option<&StyleDef> {
        if let Some(s) = self.styles.iter().find(|s| s.class_name == class_name) {
            return Some(s);
        }
        for c in &self.components {
            if let Some(s) = c.styles.iter().find(|s| s.class_name == class_name) {
                return Some(s);
            }
        }
        None
    }

    pub fn resolve_style<'a>(&'a self, comp: &'a ComponentDef, name: &str) -> Option<&'a StyleDef> {
        comp.styles
            .iter()
            .find(|s| s.name == name)
            .or_else(|| self.styles.iter().find(|s| s.name == name))
    }

    pub fn manifest_json(&self) -> serde_json::Value {
        serde_json::json!({
            "version": self.version,
            "entry": self.entry,
            "targets": self.targets.iter().map(|t| &t.name).collect::<Vec<_>>(),
            "requires": self.requires,
            "schemas": self.schemas,
            "sources": self.sources,
            "components": self.components.iter().map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "properties": c.properties.iter().map(|p| &p.name).collect::<Vec<_>>(),
                    "states": c.states.iter().map(|s| &s.name).collect::<Vec<_>>(),
                    "styles": c.styles.iter().map(|s| &s.class_name).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaDef {
    pub name: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub name: String,
    pub ty: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<String>,
    #[serde(default)]
    pub variant_payloads: BTreeMap<String, Vec<FieldDef>>,
}

/// Design system theme tokens with optional `when target` overrides (e.g. `scheme(dark)`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThemeDef {
    pub tokens: BTreeMap<String, String>,
    #[serde(default)]
    pub rules: Vec<ThemeRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeRule {
    pub predicate: TargetPredicate,
    pub tokens: BTreeMap<String, String>,
}

/// Shared UI reactive store (`store Workspace { signal ...; fun ... }`), deterministic and serializable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreDef {
    pub name: String,
    pub signals: Vec<StateDecl>,
    #[serde(default)]
    pub derived: Vec<StateDecl>,
    #[serde(default)]
    pub actions: Vec<FunDef>,
}

/// Declarative first-class test block (`test "name" { ... }`) executed by `yuai test`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDef {
    #[serde(default)]
    pub subject: Option<String>,
    pub name: String,
    pub steps: Vec<TestStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestPattern {
    pub name: String,
    pub styles: Vec<String>,
    pub props: BTreeMap<String, Value>,
    pub children: Vec<TestPattern>,
    pub text: Option<String>,
}

#[cfg(feature = "compiler")]
impl TestPattern {
    pub(crate) fn component(name: &str) -> Self {
        Self {
            name: name.into(),
            styles: vec![],
            props: BTreeMap::new(),
            children: vec![],
            text: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCall {
    pub source: String,
    pub op: String,
    pub args: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TestObservation {
    Pattern(TestPattern, Option<usize>),
    Request(TestCall),
    Event(String, Vec<Value>),
    Function(String, Vec<Value>, Value),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TestStep {
    Mount {
        root: TestPattern,
        target: Option<String>,
        packs: Vec<String>,
        route: Option<String>,
    },
    Within(TestPattern, Vec<TestStep>),
    Send(String, Vec<Value>, TestPattern),
    SetTarget(String, Vec<String>),
    Check {
        observation: TestObservation,
        negative: bool,
    },
    Deliver {
        call: TestCall,
        value: Value,
        ok: bool,
        delivery: Option<crate::protocol::StreamDeliveryOp>,
    },
    Render {
        component: String,
        route: Option<String>,
        target: Option<String>,
    },
    Expect {
        text: String,
    },
    ExpectNot {
        text: String,
    },
    ExpectRendersLte {
        max: usize,
    },
    Click {
        label: String,
    },
    Input {
        label: String,
        value: String,
    },
    Submit,
    Shortcut {
        spec: String,
    },
    Provide {
        source: String,
        query: String,
        args: BTreeMap<String, Value>,
        ok: bool,
        value: Value,
    },
    Stream {
        source: String,
        stream: String,
        args: BTreeMap<String, Value>,
        value: Value,
    },
    Reply {
        source: String,
        command: String,
        ok: bool,
        value: Value,
    },
    Navigate {
        path: String,
    },
}

/// Higher-order pure list transformation kind (`.filter`, `.map`, `.flatMap`, `.sortBy`, `.sortByDesc`, `.find`, `.any`, `.all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListTransformKind {
    Filter,
    Map,
    FlatMap,
    SortBy,
    SortByDesc,
    Find,
    Any,
    All,
}

/// Pure helper function (guaranteed side-effect free).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunDef {
    pub name: String,
    pub params: Vec<ParamDef>,
    pub return_ty: String,
    pub body: Chunk,
}

/// Typed component or widget event declaration: `event select(id: ID)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventDecl {
    pub name: String,
    pub params: Vec<ParamDef>,
}

/// Serde helper that serializes/deserializes `Option<Value>` as natural JSON literals
/// (`true`, `280`, `"hello"`) in human-readable formats (`.port.json`) while keeping
/// compact native `Option<Value>` encoding in binary formats (`postcard` `.ybc`).
mod opt_value_json_friendly {
    use crate::value::Value;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(val: &Option<Value>, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            let jv = val.as_ref().map(|v| v.to_json());
            jv.serialize(s)
        } else {
            val.serialize(s)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
        if d.is_human_readable() {
            let opt = Option::<serde_json::Value>::deserialize(d)?;
            Ok(opt.map(|jv| Value::from_json(&jv)))
        } else {
            Option::<Value>::deserialize(d)
        }
    }
}

/// Numeric dot-separated target/pack version (e.g. `17.0`, `4.10`, `34`, `1.2.3`).
/// Compares numerically per segment with trailing zeros normalized (`17 == 17.0`, `4.9 < 4.10`).
#[derive(Debug, Clone)]
pub struct Version {
    pub segments: Vec<u32>,
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        if trimmed.is_empty() {
            return None;
        }
        let mut segments = Vec::new();
        for part in trimmed.split('.') {
            if part.is_empty() {
                return None;
            }
            segments.push(part.parse::<u32>().ok()?);
        }
        if segments.is_empty() {
            None
        } else {
            Some(Self { segments })
        }
    }

    fn normalized(&self) -> &[u32] {
        let mut end = self.segments.len();
        while end > 1 && self.segments[end - 1] == 0 {
            end -= 1;
        }
        &self.segments[..end]
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, seg) in self.segments.iter().enumerate() {
            if i > 0 {
                write!(f, ".")?;
            }
            write!(f, "{}", seg)?;
        }
        Ok(())
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.normalized() == other.normalized()
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let a = self.normalized();
        let b = other.normalized();
        let len = a.len().max(b.len());
        for i in 0..len {
            let av = a.get(i).copied().unwrap_or(0);
            let bv = b.get(i).copied().unwrap_or(0);
            match av.cmp(&bv) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        }
        std::cmp::Ordering::Equal
    }
}

impl Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Version::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid version '{}'", raw)))
    }
}

/// Version availability window for a target/pack component, property, event, style, or enum variant.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    /// Inclusive minimum version where this item was introduced.
    #[serde(default)]
    pub since: Option<Version>,
    /// Inclusive version from which this item is deprecated (warning).
    #[serde(default)]
    pub deprecated: Option<Version>,
    /// Exclusive upper bound: hard error at `version >= removed`.
    #[serde(default)]
    pub removed: Option<Version>,
    /// Optional deprecation/migration note.
    #[serde(default)]
    pub note: Option<String>,
}

impl Availability {
    pub fn is_unbounded(&self) -> bool {
        self.since.is_none()
            && self.deprecated.is_none()
            && self.removed.is_none()
            && self.note.is_none()
    }

    /// Combine two availability constraints (e.g. inherited group + specific property).
    pub fn intersect(&self, other: &Availability) -> Availability {
        let since = match (&self.since, &other.since) {
            (Some(a), Some(b)) => Some(if a >= b { a.clone() } else { b.clone() }),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let deprecated = match (&self.deprecated, &other.deprecated) {
            (Some(a), Some(b)) => Some(if a <= b { a.clone() } else { b.clone() }),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let removed = match (&self.removed, &other.removed) {
            (Some(a), Some(b)) => Some(if a <= b { a.clone() } else { b.clone() }),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let note = other.note.clone().or_else(|| self.note.clone());
        Availability {
            since,
            deprecated,
            removed,
            note,
        }
    }
}

/// Typed property schema for a target-provided component inside `.port.json` or inline `port`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortComponentProp {
    pub name: String,
    #[serde(default = "default_any_ty")]
    pub ty: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, with = "opt_value_json_friendly")]
    pub default: Option<Value>,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub availability: Availability,
}

/// Typed event schema for a target-provided component.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortComponentEvent {
    pub name: String,
    #[serde(default)]
    pub params: Vec<ParamDef>,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub availability: Availability,
}

/// Slot contract for a target-provided component (`default` children + named `<Slot name="..." />`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortComponentSlots {
    #[serde(default = "default_true")]
    pub default: bool,
    #[serde(default)]
    pub named: Vec<String>,
}

impl Default for PortComponentSlots {
    fn default() -> Self {
        Self {
            default: true,
            named: Vec::new(),
        }
    }
}

/// Typed value grammar for a target style property.
/// Serializes ergonomically in JSON (`"color"`, `["solid", "dashed"]`, `{"kind": "dimension", "units": ["px", "rem"]}`)
/// and compactly via a tagged wire enum in binary formats (`postcard` `.ybc`).
#[derive(Debug, Clone, PartialEq)]
pub enum StyleValueSchema {
    Any,
    Color,
    String,
    Dimension {
        units: Vec<String>,
    },
    Number {
        min: Option<f64>,
        max: Option<f64>,
    },
    Enum(Vec<String>),
    Named(String),
}

impl Default for StyleValueSchema {
    fn default() -> Self {
        Self::Any
    }
}

#[derive(Serialize, Deserialize)]
enum WireStyleValueSchema {
    Any,
    Color,
    String,
    Dimension(Vec<String>),
    Number(Option<f64>, Option<f64>),
    Enum(Vec<String>),
    Named(String),
}

impl From<&StyleValueSchema> for WireStyleValueSchema {
    fn from(s: &StyleValueSchema) -> Self {
        match s {
            StyleValueSchema::Any => Self::Any,
            StyleValueSchema::Color => Self::Color,
            StyleValueSchema::String => Self::String,
            StyleValueSchema::Dimension { units } => Self::Dimension(units.clone()),
            StyleValueSchema::Number { min, max } => Self::Number(*min, *max),
            StyleValueSchema::Enum(v) => Self::Enum(v.clone()),
            StyleValueSchema::Named(n) => Self::Named(n.clone()),
        }
    }
}

impl From<WireStyleValueSchema> for StyleValueSchema {
    fn from(w: WireStyleValueSchema) -> Self {
        match w {
            WireStyleValueSchema::Any => Self::Any,
            WireStyleValueSchema::Color => Self::Color,
            WireStyleValueSchema::String => Self::String,
            WireStyleValueSchema::Dimension(units) => Self::Dimension { units },
            WireStyleValueSchema::Number(min, max) => Self::Number { min, max },
            WireStyleValueSchema::Enum(v) => Self::Enum(v),
            WireStyleValueSchema::Named(n) => Self::Named(n),
        }
    }
}

impl Serialize for StyleValueSchema {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if !s.is_human_readable() {
            return WireStyleValueSchema::from(self).serialize(s);
        }
        match self {
            StyleValueSchema::Any => "any".serialize(s),
            StyleValueSchema::Color => "color".serialize(s),
            StyleValueSchema::String => "string".serialize(s),
            StyleValueSchema::Named(name) => name.serialize(s),
            StyleValueSchema::Enum(vals) => vals.serialize(s),
            StyleValueSchema::Dimension { units } => {
                let mut m = serde_json::Map::new();
                m.insert("kind".into(), serde_json::Value::String("dimension".into()));
                if !units.is_empty() {
                    m.insert(
                        "units".into(),
                        serde_json::Value::Array(
                            units
                                .iter()
                                .map(|u| serde_json::Value::String(u.clone()))
                                .collect(),
                        ),
                    );
                }
                serde_json::Value::Object(m).serialize(s)
            }
            StyleValueSchema::Number { min, max } => {
                let mut m = serde_json::Map::new();
                m.insert("kind".into(), serde_json::Value::String("number".into()));
                if let Some(lo) = min {
                    if let Some(n) = serde_json::Number::from_f64(*lo) {
                        m.insert("min".into(), serde_json::Value::Number(n));
                    }
                }
                if let Some(hi) = max {
                    if let Some(n) = serde_json::Number::from_f64(*hi) {
                        m.insert("max".into(), serde_json::Value::Number(n));
                    }
                }
                serde_json::Value::Object(m).serialize(s)
            }
        }
    }
}

impl<'de> Deserialize<'de> for StyleValueSchema {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if !d.is_human_readable() {
            return WireStyleValueSchema::deserialize(d).map(Into::into);
        }
        let jv = serde_json::Value::deserialize(d)?;
        match jv {
            serde_json::Value::String(s) => match s.as_str() {
                "any" => Ok(StyleValueSchema::Any),
                "color" => Ok(StyleValueSchema::Color),
                "string" => Ok(StyleValueSchema::String),
                "number" => Ok(StyleValueSchema::Number {
                    min: None,
                    max: None,
                }),
                "dimension" => Ok(StyleValueSchema::Dimension { units: Vec::new() }),
                other => Ok(StyleValueSchema::Named(other.to_string())),
            },
            serde_json::Value::Array(arr) => {
                let mut vals = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(st) = item.as_str() {
                        vals.push(st.to_string());
                    } else {
                        return Err(serde::de::Error::custom(
                            "style enum schema array entries must be strings",
                        ));
                    }
                }
                Ok(StyleValueSchema::Enum(vals))
            }
            serde_json::Value::Object(map) => {
                let kind = map
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("any");
                match kind {
                    "dimension" => {
                        let units = map
                            .get("units")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(ToString::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        Ok(StyleValueSchema::Dimension { units })
                    }
                    "number" => {
                        let min = map.get("min").and_then(|v| v.as_f64());
                        let max = map.get("max").and_then(|v| v.as_f64());
                        Ok(StyleValueSchema::Number { min, max })
                    }
                    "enum" => {
                        let vals = map
                            .get("values")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(ToString::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        Ok(StyleValueSchema::Enum(vals))
                    }
                    "color" => Ok(StyleValueSchema::Color),
                    "string" => Ok(StyleValueSchema::String),
                    "named" => {
                        let name = map
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("any")
                            .to_string();
                        Ok(StyleValueSchema::Named(name))
                    }
                    _ => Ok(StyleValueSchema::Any),
                }
            }
            _ => Err(serde::de::Error::custom(
                "invalid style value schema (expected string, string array, or schema object)",
            )),
        }
    }
}

impl StyleValueSchema {
    /// Format this schema back to Yuai `port` syntax.
    pub fn to_yuai(&self) -> String {
        match self {
            StyleValueSchema::Any => "any".into(),
            StyleValueSchema::Color => "color".into(),
            StyleValueSchema::String => "string".into(),
            StyleValueSchema::Named(n) => n.clone(),
            StyleValueSchema::Dimension { units } => {
                if units.is_empty() {
                    "dimension".into()
                } else {
                    format!("dimension({})", units.join(", "))
                }
            }
            StyleValueSchema::Number { min, max } => match (min, max) {
                (Some(lo), Some(hi)) => format!("number({}..{})", lo, hi),
                (Some(lo), None) => format!("number({}..)", lo),
                (None, Some(hi)) => format!("number(..{})", hi),
                (None, None) => "number".into(),
            },
            StyleValueSchema::Enum(vals) => vals.join(" | "),
        }
    }

    /// Validate a static style property value against this schema.
    pub fn validate(
        &self,
        raw: &str,
        style_types: &BTreeMap<String, StyleValueSchema>,
    ) -> Result<(), String> {
        self.validate_depth(raw, style_types, 0)
    }

    fn validate_depth(
        &self,
        raw: &str,
        style_types: &BTreeMap<String, StyleValueSchema>,
        depth: usize,
    ) -> Result<(), String> {
        if depth > 8 {
            return Ok(());
        }
        let val = raw.trim();
        if val.is_empty() {
            return Ok(());
        }
        // Theme tokens, CSS variables, template interpolations, and global keywords always pass static validation.
        if val.starts_with('$')
            || val.contains("var(")
            || val.contains("#{")
            || matches!(
                val.to_ascii_lowercase().as_str(),
                "inherit" | "initial" | "unset" | "revert"
            )
        {
            return Ok(());
        }
        match self {
            StyleValueSchema::Any | StyleValueSchema::String => Ok(()),
            StyleValueSchema::Named(name) => {
                if let Some(resolved) = style_types.get(name) {
                    resolved.validate_depth(val, style_types, depth + 1)
                } else {
                    Ok(())
                }
            }
            StyleValueSchema::Enum(opts) => {
                if opts.is_empty()
                    || opts.iter().any(|o| o.eq_ignore_ascii_case(val))
                {
                    Ok(())
                } else {
                    Err(format!(
                        "expected one of [{}], got '{}'",
                        opts.join(", "),
                        val
                    ))
                }
            }
            StyleValueSchema::Number { min, max } => {
                let n: f64 = val.parse().map_err(|_| {
                    format!("expected numeric value, got '{}'", val)
                })?;
                if let Some(lo) = min {
                    if n < *lo {
                        return Err(format!("value {} is below minimum {}", n, lo));
                    }
                }
                if let Some(hi) = max {
                    if n > *hi {
                        return Err(format!("value {} exceeds maximum {}", n, hi));
                    }
                }
                Ok(())
            }
            StyleValueSchema::Dimension { units } => {
                // Support CSS functions (`calc(...)`, `min(...)`, `max(...)`, `clamp(...)`).
                let lower = val.to_ascii_lowercase();
                if lower.starts_with("calc(")
                    || lower.starts_with("min(")
                    || lower.starts_with("max(")
                    || lower.starts_with("clamp(")
                {
                    return Ok(());
                }
                for tok in val.split_whitespace() {
                    let t = tok.trim();
                    if t.is_empty() {
                        continue;
                    }
                    let tl = t.to_ascii_lowercase();
                    if matches!(
                        tl.as_str(),
                        "auto" | "none" | "fit-content" | "min-content" | "max-content" | "full"
                    ) || t.starts_with('$')
                        || t.contains("var(")
                    {
                        continue;
                    }
                    // Parse leading number + unit suffix
                    let bytes = t.as_bytes();
                    let mut idx = 0;
                    if idx < bytes.len() && (bytes[idx] == b'-' || bytes[idx] == b'+') {
                        idx += 1;
                    }
                    let mut saw_digit = false;
                    let mut saw_dot = false;
                    while idx < bytes.len() {
                        if bytes[idx].is_ascii_digit() {
                            saw_digit = true;
                            idx += 1;
                        } else if bytes[idx] == b'.' && !saw_dot {
                            saw_dot = true;
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    if !saw_digit {
                        return Err(format!(
                            "invalid dimension '{}' (expected number with unit [{}])",
                            t,
                            units.join(", ")
                        ));
                    }
                    let num_val: f64 = t[..idx].parse().unwrap_or(0.0);
                    let unit = &t[idx..];
                    if unit.is_empty() {
                        // Unitless `0` is valid everywhere; otherwise check if unitless numbers are allowed or units empty.
                        if num_val == 0.0 || units.is_empty() || units.iter().any(|u| u == "unitless" || u == "px" && units.contains(&"cells".to_string())) {
                            continue;
                        }
                        if !units.is_empty() {
                            return Err(format!(
                                "dimension '{}' requires one of units [{}]",
                                t,
                                units.join(", ")
                            ));
                        }
                    } else if !units.is_empty() && !units.iter().any(|u| u.eq_ignore_ascii_case(unit)) {
                        return Err(format!(
                            "unsupported unit '{}' in '{}' (allowed units: [{}])",
                            unit,
                            t,
                            units.join(", ")
                        ));
                    }
                }
                Ok(())
            }
            StyleValueSchema::Color => {
                let lower = val.to_ascii_lowercase();
                if lower.starts_with('#') {
                    let hex = &lower[1..];
                    if matches!(hex.len(), 3 | 4 | 6 | 8)
                        && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Ok(());
                    }
                    return Err(format!("invalid hex color '{}'", val));
                }
                if lower.starts_with("rgb(")
                    || lower.starts_with("rgba(")
                    || lower.starts_with("hsl(")
                    || lower.starts_with("hsla(")
                    || lower.starts_with("oklch(")
                    || lower.starts_with("oklab(")
                    || lower.starts_with("color-mix(")
                    || lower.starts_with("linear-gradient(")
                    || lower.starts_with("radial-gradient(")
                    || lower == "transparent"
                    || lower == "currentcolor"
                    || lower == "none"
                {
                    return Ok(());
                }
                // Named color identifier (e.g. "red", "white", "rebeccapurple", "light_blue", "ansi-red")
                if val
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
                {
                    return Ok(());
                }
                Err(format!("invalid color value '{}'", val))
            }
        }
    }
}

/// Typed component schema shipped by an output port or pack (`.port.yuai` / `.pack.yuai` / `.port.json`).
/// Auto-wrapped by the compiler into a module named after the port/pack (`<web::img />`, `<adwaita::HeaderBar />`, or `use web::img`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortComponentDef {
    pub name: String,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub properties: Vec<PortComponentProp>,
    #[serde(default)]
    pub events: Vec<PortComponentEvent>,
    #[serde(default)]
    pub slots: PortComponentSlots,
    /// Named style groups inherited by this component (resolved against the owning port/pack & base target).
    #[serde(default)]
    pub style_groups: Vec<String>,
    /// Additional component-specific style properties and their value schemas.
    #[serde(default)]
    pub styles: BTreeMap<String, StyleValueSchema>,
    /// Style properties explicitly omitted from inherited `style_groups`.
    #[serde(default)]
    pub omit_styles: Vec<String>,
    /// Component-level version availability (`@available(since: ..., deprecated: ..., removed: ...)`).
    #[serde(default)]
    pub availability: Availability,
    /// Per-style-property version availability declared directly on this component.
    #[serde(default)]
    pub style_availability: BTreeMap<String, Availability>,
}

fn default_any_ty() -> String {
    "Any".into()
}

fn default_true() -> bool {
    true
}

/// Typed host-provided widget or target-provided component contract.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetDef {
    pub name: String,
    pub properties: Vec<StateDecl>,
    pub events: Vec<EventDecl>,
    pub fallback: Vec<UiNode>,
    /// If auto-synthesized from a port manifest (e.g. `gtk4::Box`), names the owning port (`"gtk4"`).
    #[serde(default)]
    pub provider_port: Option<String>,
    /// If auto-synthesized from an add-on pack (e.g. `adwaita::HeaderBar`), names the owning pack (`"adwaita"`).
    #[serde(default)]
    pub provider_pack: Option<String>,
    /// Optional slot contract (default children + allowed named `<Slot name="..." />`).
    #[serde(default)]
    pub slots: Option<PortComponentSlots>,
    #[serde(default)]
    pub doc: Option<String>,
    /// Resolved style groups declared on this target/pack component.
    #[serde(default)]
    pub style_groups: Vec<String>,
    /// Resolved per-component allowed styles and value schemas (`None` = unconstrained / inherit flat port styles).
    #[serde(default)]
    pub allowed_styles: Option<BTreeMap<String, StyleValueSchema>>,
}

/// Open-ended output target or add-on pack manifest (`port web { ... }`, `pack adwaita for gtk4 { ... }`, or `.port.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortDef {
    pub name: String,
    /// `"target"` (base platform manifest) or `"pack"` (add-on library/framework pack layered onto a target).
    #[serde(default = "default_port_kind")]
    pub kind: String,
    /// For `"pack"` manifests: the primary base target this pack extends (e.g. `"gtk4"`, `"web"`, `"garnet"`).
    #[serde(default)]
    pub for_target: Option<String>,
    /// For `"pack"` manifests compatible with multiple targets (e.g. `["ios", "macos"]`).
    #[serde(default)]
    pub compatible_targets: Vec<String>,
    #[serde(default = "default_port_form")]
    pub form: String,
    /// Default deployment floor version when no project/build-file version is detected (e.g. `17.0`, `4.10`, `26`).
    #[serde(default)]
    pub default_version: Option<Version>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Yuai semantic protocols implemented by this target (e.g. `"a11y"`, `"tooltip"`, `"focus"`, `"shortcuts"`).
    #[serde(default)]
    pub protocols: Vec<String>,
    /// Props valid on every component provided by this target/pack (e.g. HTML global attrs `id`, `class`, `tabindex`).
    #[serde(default)]
    pub global_props: Vec<PortComponentProp>,
    /// Events valid on every component provided by this target/pack (e.g. `click`, `focus`, `blur`, `keydown`).
    #[serde(default)]
    pub global_events: Vec<PortComponentEvent>,
    /// Reusable typed style value definitions (`style_type Length = dimension(px, rem, em, %)`).
    #[serde(default)]
    pub style_types: BTreeMap<String, StyleValueSchema>,
    /// Reusable named style property groups (`style_group box_model { padding: Length; ... }`).
    #[serde(default)]
    pub style_groups: BTreeMap<String, BTreeMap<String, StyleValueSchema>>,
    /// Version availability for entire style groups (`@available(...) style_group ...`).
    #[serde(default)]
    pub style_group_availability: BTreeMap<String, Availability>,
    /// Version availability for individual style properties inside `style_groups` (keyed by style property name or `group::prop`).
    #[serde(default)]
    pub style_availability: BTreeMap<String, Availability>,
    /// Version availability for individual `style_type` or `enum` variants (keyed by `TypeName::variant`).
    #[serde(default)]
    pub variant_availability: BTreeMap<String, Availability>,
    #[serde(default)]
    pub primitives: BTreeSet<String>,
    #[serde(default)]
    pub widgets: BTreeSet<String>,
    #[serde(default)]
    pub components: Vec<PortComponentDef>,
    #[serde(default)]
    pub enums: Vec<EnumDef>,
    /// Flat style set (retained for backward compatibility with manifests that don't declare `style_groups`).
    #[serde(default)]
    pub styles: BTreeSet<String>,
    #[serde(default)]
    pub events: BTreeSet<String>,
    #[serde(default)]
    pub normalizes: BTreeMap<String, String>,
}

impl PortDef {
    pub fn is_pack(&self) -> bool {
        self.kind.eq_ignore_ascii_case("pack")
    }

    pub fn is_compatible_with(&self, target_name: &str) -> bool {
        if !self.is_pack() {
            return self.name.eq_ignore_ascii_case(target_name);
        }
        if let Some(ft) = &self.for_target {
            if ft.eq_ignore_ascii_case(target_name) {
                return true;
            }
        }
        if !self.compatible_targets.is_empty() {
            return self
                .compatible_targets
                .iter()
                .any(|t| t.eq_ignore_ascii_case(target_name));
        }
        self.for_target.is_none()
    }

    /// Resolve the effective map of allowed style properties -> value schemas for a component.
    /// Returns `None` if the component declares neither `style_groups` nor per-component `styles`
    /// (allowing fallback to the port's flat `styles` set).
    pub fn effective_component_styles(
        &self,
        comp: &PortComponentDef,
        extra_groups: Option<&BTreeMap<String, BTreeMap<String, StyleValueSchema>>>,
    ) -> Option<BTreeMap<String, StyleValueSchema>> {
        if comp.style_groups.is_empty() && comp.styles.is_empty() && comp.omit_styles.is_empty() {
            return None;
        }
        let mut out = BTreeMap::new();
        for g in &comp.style_groups {
            if let Some(props) = self.style_groups.get(g) {
                for (k, v) in props {
                    out.insert(k.clone(), v.clone());
                }
            } else if let Some(eg) = extra_groups {
                if let Some(props) = eg.get(g) {
                    for (k, v) in props {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        for (k, v) in &comp.styles {
            out.insert(k.clone(), v.clone());
        }
        for omit in &comp.omit_styles {
            out.remove(omit);
        }
        Some(out)
    }

    /// Union of all style properties known anywhere in this port/pack (flat `styles`, `style_groups`, component `styles`).
    pub fn all_known_styles(&self) -> BTreeSet<String> {
        let mut out = self.styles.clone();
        for group in self.style_groups.values() {
            for k in group.keys() {
                out.insert(k.clone());
            }
        }
        for c in &self.components {
            for k in c.styles.keys() {
                out.insert(k.clone());
            }
        }
        out
    }
}

fn default_port_kind() -> String {
    "target".into()
}

fn default_port_form() -> String {
    "desktop".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDef {
    pub name: String,
    pub queries: Vec<QueryDef>,
    pub streams: Vec<QueryDef>,
    pub commands: Vec<CommandDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDef {
    pub name: String,
    pub params: Vec<ParamDef>,
    pub return_ty: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandDef {
    pub name: String,
    pub params: Vec<ParamDef>,
    pub return_ty: String,
    /// Query/stream names on this source that transition to `Stale(T)` and refresh on success.
    pub invalidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamDef {
    pub name: String,
    pub ty: String,
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentDef {
    pub name: String,
    pub properties: Vec<StateDecl>,
    pub states: Vec<StateDecl>,
    /// Derived reactive signals (`signal name => expr`), recomputed in declaration order per render.
    #[serde(default)]
    pub derived: Vec<StateDecl>,
    #[serde(default)]
    pub events: Vec<EventDecl>,
    #[serde(default)]
    pub functions: Vec<FunDef>,
    pub styles: Vec<StyleDef>,
    pub render: Vec<UiNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateDecl {
    pub name: String,
    pub ty: String,
    pub default: Option<Chunk>,
}

/// Named reusable target predicate: `target compact = form(mobile) || width < 640`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetDef {
    pub name: String,
    pub predicate: TargetPredicate,
}

/// Renderer-agnostic target / media / capability predicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TargetPredicate {
    Any,
    Port(String),
    Pack(String),
    Form(String),
    Scheme(String),
    Supports(String),
    WidthLt(u32),
    WidthGte(u32),
    /// Matches when the active target's reported/effective version is `>= v`.
    VersionGte(Version),
    /// Matches when the active target's reported/effective version is `< v`.
    VersionLt(Version),
    /// Matches when the named pack's reported/effective version is `>= v`.
    PackVersionGte(String, Version),
    /// Matches when the named pack's reported/effective version is `< v`.
    PackVersionLt(String, Version),
    Named(String),
    Not(Box<TargetPredicate>),
    And(Box<TargetPredicate>, Box<TargetPredicate>),
    Or(Box<TargetPredicate>, Box<TargetPredicate>),
}

/// Conditional style rule inside a `style` block (`when target { ... }`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleRule {
    pub predicate: TargetPredicate,
    pub props: Vec<StyleProp>,
}

/// Interactive state style rule inside a `style` block (`when state { hover => { ... } }`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateStyleRule {
    pub state: String,
    pub props: Vec<StyleProp>,
}

/// Renderer-agnostic structured style definition.
/// HTML/CSS lowers this to CSS classes + `@media` + custom properties;
/// TUI/Native drivers evaluate the structured properties and target rules directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleDef {
    pub name: String,
    pub class_name: String,
    pub params: Vec<ParamDef>,
    pub props: Vec<StyleProp>,
    pub rules: Vec<StyleRule>,
    #[serde(default)]
    pub state_rules: Vec<StateStyleRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleProp {
    pub name: String,
    pub value: StyleValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StyleValue {
    Static(String),
    Dynamic(Chunk),
}

/// Stack-based bytecode chunk for expressions and event handlers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Chunk {
    pub ops: Vec<Op>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Op {
    PushConst(Value),
    LoadVar(String),
    StoreLocal(String),
    StoreState(String),
    StoreStateIndex(String),
    GetField(String),
    Index,
    MakeList(usize),
    MakeMap(usize),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Eq,
    Neq,
    IsVariant(String),
    Lt,
    Lte,
    Gt,
    Gte,
    Not,
    And,
    Or,
    Concat(usize),
    JumpIfFalse(usize),
    Jump(usize),
    CallFun {
        name: String,
        arg_count: usize,
    },
    CallMethod {
        name: String,
        arg_count: usize,
    },
    ListTransform {
        kind: ListTransformKind,
        param: String,
        body: Chunk,
    },
    ListReduce {
        init: Chunk,
        acc_var: String,
        item_var: String,
        body: Chunk,
    },
    LoadStoreSignal {
        store: String,
        field: String,
    },
    StoreStoreSignal {
        store: String,
        field: String,
    },
    StoreStoreSignalIndex {
        store: String,
        field: String,
    },
    CallStoreAction {
        store: String,
        action: String,
        arg_count: usize,
    },
    LoadThemeToken(String),
    EmitEvent {
        event: String,
        arg_count: usize,
    },
    InvokeCommand {
        source: String,
        command: String,
        arg_names: Vec<String>,
        #[serde(default)]
        ok_var: Option<String>,
        #[serde(default)]
        ok_chunk: Option<Chunk>,
        #[serde(default)]
        err_var: Option<String>,
        #[serde(default)]
        err_chunk: Option<Chunk>,
    },
    /// Binds a source command into a component-local command signal (`signal toggle = DemoTodos.toggle`).
    BindCommand {
        source: String,
        command: String,
    },
    /// Invokes a bound command signal by variable name (`toggle(id: task.id)`).
    CallBoundCommand {
        var: String,
        arg_names: Vec<String>,
    },
    /// First-class reactive query/stream demand signal (`Source.query(...)` / `Source.stream(...).window(N)`).
    CreateDemand {
        source: String,
        query: String,
        arg_names: Vec<String>,
        #[serde(default)]
        stream_ops: Vec<StreamOp>,
    },
    LoadTargetField(String),
    TargetSupports,
    LoadRoutePath,
    LoadRouteParam(String),
    NavigateRoute {
        replace: bool,
    },
    MatchRoute,
    Pop,
}

/// Consumer-side stream combinator chained onto a `source.stream(...)` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StreamOp {
    Latest,
    Collect,
    Window(usize),
    Keyed(String),
    Fold {
        init: Chunk,
        acc_var: String,
        item_var: String,
        reducer: Chunk,
    },
}

/// Pattern for general value / enum / Signal `when expr { ... }` matching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValuePattern {
    Wildcard,
    Literal(Value),
    Variant {
        name: String,
        #[serde(default)]
        binding: Option<String>,
    },
}

/// Compiled UI template tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UiNode {
    TextStatic(String),
    TextExpr(Chunk),
    Element {
        tag: String,
        style_ref: Option<StyleRef>,
        #[serde(default)]
        extra_styles: Vec<StyleRef>,
        attrs: Vec<AttrBinding>,
        events: Vec<EventBinding>,
        children: Vec<UiNode>,
    },
    WhenValue {
        expr: Chunk,
        arms: Vec<(ValuePattern, Vec<UiNode>)>,
    },
    WhenTarget {
        arms: Vec<(TargetPredicate, Vec<UiNode>)>,
    },
    Let {
        name: String,
        value: Chunk,
        body: Vec<UiNode>,
    },
    For {
        item_var: String,
        list_expr: Chunk,
        key_expr: Option<Chunk>,
        body: Vec<UiNode>,
    },
    If {
        cond: Chunk,
        then_branch: Vec<UiNode>,
        else_branch: Vec<UiNode>,
    },
    ComponentRef {
        name: String,
        #[serde(default)]
        style_ref: Option<StyleRef>,
        #[serde(default)]
        extra_styles: Vec<StyleRef>,
        props: Vec<(String, Chunk)>,
        #[serde(default)]
        events: Vec<EventBinding>,
        children: Vec<UiNode>,
    },
    /// Non-rendering ambient host listener binding (`<Host onShortcut("mod+k")={...} />`).
    HostListener {
        events: Vec<HostEventBinding>,
    },
    /// Renders children passed into a component (`<slot />` or `<slot name="header" />`).
    Slot {
        #[serde(default)]
        name: Option<String>,
    },
    /// Supplies named slot children (`<Slot name="header">...</Slot>`).
    SlotFill {
        name: String,
        children: Vec<UiNode>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEventBinding {
    pub kind: String,
    pub spec: Option<String>,
    #[serde(default)]
    pub params: Vec<String>,
    pub handler: Chunk,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleRef {
    pub name: String,
    pub args: Vec<Chunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttrBinding {
    pub name: String,
    pub value: Chunk,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventBinding {
    pub event: String,
    #[serde(default)]
    pub params: Vec<String>,
    pub handler: Chunk,
}
