use crate::value::Value;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const BUNDLE_VERSION: u16 = 5;

/// Built-in portable UI primitive names (rendered natively by each Output Driver).
pub const PORTABLE_PRIMITIVES: &[&str] = &[
    "Box", "Column", "Row", "Heading", "Text", "Span", "Code", "Link", "Button", "Input", "Form",
    "List", "Item",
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
    pub sources: Vec<SourceDef>,
    pub components: Vec<ComponentDef>,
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

    pub fn find_style(&self, class_name: &str) -> Option<&StyleDef> {
        for c in &self.components {
            if let Some(s) = c.styles.iter().find(|s| s.class_name == class_name) {
                return Some(s);
            }
        }
        None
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
    StoreState(String),
    GetField(String),
    Add,
    Sub,
    Eq,
    Neq,
    Not,
    And,
    Or,
    Concat(usize),
    JumpIfFalse(usize),
    Jump(usize),
    InvokeCommand {
        source: String,
        command: String,
        arg_names: Vec<String>,
    },
    Pop,
}

/// Compiled UI template tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UiNode {
    TextStatic(String),
    TextExpr(Chunk),
    Element {
        tag: String,
        style_ref: Option<StyleRef>,
        attrs: Vec<AttrBinding>,
        events: Vec<EventBinding>,
        children: Vec<UiNode>,
    },
    When {
        source: String,
        query: String,
        args: Vec<(String, Chunk)>,
        pending: Vec<UiNode>,
        failed_var: Option<String>,
        failed: Vec<UiNode>,
        stale_var: Option<String>,
        stale: Vec<UiNode>,
        ready_var: Option<String>,
        ready: Vec<UiNode>,
    },
    WhenTarget {
        arms: Vec<(TargetPredicate, Vec<UiNode>)>,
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
        props: Vec<(String, Chunk)>,
        children: Vec<UiNode>,
    },
    /// Renders children passed into a component (`<slot />`).
    Slot,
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
    pub param: Option<String>,
    pub handler: Chunk,
}
