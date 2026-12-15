use crate::value::Value;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const BUNDLE_VERSION: u16 = 10;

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
    "Select",
    "Option",
    "Checkbox",
    "Toggle",
    "Form",
    "List",
    "Item",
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
    pub name: String,
    pub steps: Vec<TestStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TestStep {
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
}

/// Typed event schema for a target-provided component.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortComponentEvent {
    pub name: String,
    #[serde(default)]
    pub params: Vec<ParamDef>,
    #[serde(default)]
    pub doc: Option<String>,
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

/// Typed component schema shipped by an output port (`.port.json` or `port foo { provides component Bar { ... } }`).
/// Auto-wrapped by the compiler into a module named after the port (`<port::Component />` or `use port::Component`).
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
    /// If auto-synthesized from a port manifest (e.g. `gtk4::HeaderBar`), names the owning port (`"gtk4"`).
    #[serde(default)]
    pub provider_port: Option<String>,
    /// Optional slot contract (default children + allowed named `<Slot name="..." />`).
    #[serde(default)]
    pub slots: Option<PortComponentSlots>,
    #[serde(default)]
    pub doc: Option<String>,
}

/// Open-ended output port manifest (`port garnet { ... }` or `.port.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortDef {
    pub name: String,
    #[serde(default = "default_port_form")]
    pub form: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub primitives: BTreeSet<String>,
    #[serde(default)]
    pub widgets: BTreeSet<String>,
    #[serde(default)]
    pub components: Vec<PortComponentDef>,
    #[serde(default)]
    pub enums: Vec<EnumDef>,
    #[serde(default)]
    pub styles: BTreeSet<String>,
    #[serde(default)]
    pub events: BTreeSet<String>,
    #[serde(default)]
    pub normalizes: BTreeMap<String, String>,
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
    Form(String),
    Scheme(String),
    Supports(String),
    WidthLt(u32),
    WidthGte(u32),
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
    /// First-class reactive query/stream demand signal (`Source.query(...)` / `Source.stream(...).window(N)`).
    CreateDemand {
        source: String,
        query: String,
        arg_names: Vec<String>,
        #[serde(default)]
        stream_ops: Vec<StreamOp>,
    },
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
