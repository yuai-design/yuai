use crate::ir::{TargetDef, TargetPredicate};
use crate::value::{QueryState, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Output port target descriptor provided by the host (Web, iOS, macOS, TUI, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub port: String,
    pub form: String,
    pub scheme: String,
    pub width: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl Default for Target {
    fn default() -> Self {
        Self::web_desktop()
    }
}

impl Target {
    pub fn web_desktop() -> Self {
        Self {
            port: "web".into(),
            form: "desktop".into(),
            scheme: "light".into(),
            width: 1280,
            capabilities: vec!["hover".into(), "pointer".into(), "rich_layout".into()],
        }
    }

    pub fn tui() -> Self {
        Self {
            port: "tui".into(),
            form: "terminal".into(),
            scheme: "dark".into(),
            width: 80,
            capabilities: vec!["keyboard".into(), "text_only".into()],
        }
    }

    pub fn ios() -> Self {
        Self {
            port: "ios".into(),
            form: "mobile".into(),
            scheme: "light".into(),
            width: 393,
            capabilities: vec!["touch".into(), "safe_area".into(), "rich_layout".into()],
        }
    }

    pub fn macos() -> Self {
        Self {
            port: "macos".into(),
            form: "desktop".into(),
            scheme: "light".into(),
            width: 1200,
            capabilities: vec!["hover".into(), "pointer".into(), "rich_layout".into()],
        }
    }

    pub fn matches(&self, pred: &TargetPredicate, named: &[TargetDef]) -> bool {
        match pred {
            TargetPredicate::Any => true,
            TargetPredicate::Port(p) => self.port.eq_ignore_ascii_case(p),
            TargetPredicate::Form(f) => self.form.eq_ignore_ascii_case(f),
            TargetPredicate::Scheme(s) => self.scheme.eq_ignore_ascii_case(s),
            TargetPredicate::Supports(cap) => self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case(cap)),
            TargetPredicate::WidthLt(w) => self.width < *w,
            TargetPredicate::WidthGte(w) => self.width >= *w,
            TargetPredicate::Named(name) => named
                .iter()
                .find(|t| t.name == *name)
                .map(|t| self.matches(&t.predicate, named))
                .unwrap_or(false),
            TargetPredicate::Not(inner) => !self.matches(inner, named),
            TargetPredicate::And(a, b) => self.matches(a, named) && self.matches(b, named),
            TargetPredicate::Or(a, b) => self.matches(a, named) || self.matches(b, named),
        }
    }
}

/// Route context provided by the host (server HTTP request or browser URL).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub path: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

/// Input events fed into the Yuai VM through its Input Port.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    UserEvent {
        node_id: u32,
        event: String,
        #[serde(default = "default_null")]
        payload: Value,
    },
    DataResult {
        demand_id: String,
        ok: bool,
        value: Value,
    },
    CommandResult {
        command_id: u32,
        ok: bool,
        value: Value,
    },
    RouteChanged {
        route: Route,
    },
    TargetChanged {
        target: Target,
    },
}

fn default_null() -> Value {
    Value::Null
}

/// JSON-friendly InputEvent used across Wasm / Node.js / HTTP boundaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JsonInputEvent {
    UserEvent {
        node_id: u32,
        event: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
    DataResult {
        demand_id: String,
        ok: bool,
        value: serde_json::Value,
    },
    CommandResult {
        command_id: u32,
        ok: bool,
        value: serde_json::Value,
    },
    RouteChanged {
        route: Route,
    },
    TargetChanged {
        target: Target,
    },
}

impl From<JsonInputEvent> for InputEvent {
    fn from(e: JsonInputEvent) -> Self {
        match e {
            JsonInputEvent::UserEvent {
                node_id,
                event,
                payload,
            } => InputEvent::UserEvent {
                node_id,
                event,
                payload: Value::from_json(&payload),
            },
            JsonInputEvent::DataResult {
                demand_id,
                ok,
                value,
            } => InputEvent::DataResult {
                demand_id,
                ok,
                value: Value::from_json(&value),
            },
            JsonInputEvent::CommandResult {
                command_id,
                ok,
                value,
            } => InputEvent::CommandResult {
                command_id,
                ok,
                value: Value::from_json(&value),
            },
            JsonInputEvent::RouteChanged { route } => InputEvent::RouteChanged { route },
            JsonInputEvent::TargetChanged { target } => InputEvent::TargetChanged { target },
        }
    }
}

/// Output produced by every VM step (init or dispatch).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputBatch {
    pub patches: Vec<Patch>,
    pub demands: Vec<DemandOp>,
    pub commands: Vec<CommandInvoke>,
}

impl OutputBatch {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "patches": self.patches.iter().map(Patch::to_json).collect::<Vec<_>>(),
            "demands": self.demands.iter().map(DemandOp::to_json).collect::<Vec<_>>(),
            "commands": self.commands.iter().map(CommandInvoke::to_json).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DemandKind {
    Query,
    Stream,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DemandOp {
    Subscribe {
        demand_id: String,
        kind: DemandKind,
        source: String,
        query: String,
        args: BTreeMap<String, Value>,
    },
    /// Emitted when an active query is invalidated by a command (value moves to `Stale(T)`).
    Refresh {
        demand_id: String,
        source: String,
        query: String,
        args: BTreeMap<String, Value>,
    },
    Unsubscribe {
        demand_id: String,
    },
}

impl DemandOp {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            DemandOp::Subscribe {
                demand_id,
                kind,
                source,
                query,
                args,
            } => {
                let mut json_args = serde_json::Map::new();
                for (k, v) in args {
                    json_args.insert(k.clone(), v.to_json());
                }
                serde_json::json!({
                    "op": "subscribe",
                    "kind": kind,
                    "demand_id": demand_id,
                    "source": source,
                    "query": query,
                    "args": json_args,
                })
            }
            DemandOp::Refresh {
                demand_id,
                source,
                query,
                args,
            } => {
                let mut json_args = serde_json::Map::new();
                for (k, v) in args {
                    json_args.insert(k.clone(), v.to_json());
                }
                serde_json::json!({
                    "op": "refresh",
                    "demand_id": demand_id,
                    "source": source,
                    "query": query,
                    "args": json_args,
                })
            }
            DemandOp::Unsubscribe { demand_id } => serde_json::json!({
                "op": "unsubscribe",
                "demand_id": demand_id,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandInvoke {
    pub command_id: u32,
    pub source: String,
    pub command: String,
    pub args: BTreeMap<String, Value>,
}

impl CommandInvoke {
    pub fn to_json(&self) -> serde_json::Value {
        let mut json_args = serde_json::Map::new();
        for (k, v) in &self.args {
            json_args.insert(k.clone(), v.to_json());
        }
        serde_json::json!({
            "command_id": self.command_id,
            "source": self.source,
            "command": self.command,
            "args": json_args,
        })
    }
}

/// Concrete rendered UI node emitted in patches — renderer-agnostic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RenderedNode {
    Element {
        id: u32,
        tag: String,
        /// Optional structured style identifier (matches `StyleDef.class_name`).
        style_id: Option<String>,
        /// Evaluated dynamic style properties (e.g. `{"text-decoration": "line-through"}`).
        style_props: BTreeMap<String, String>,
        attrs: BTreeMap<String, String>,
        events: Vec<String>,
        children: Vec<RenderedNode>,
    },
    Text {
        id: u32,
        text: String,
    },
}

impl RenderedNode {
    pub fn id(&self) -> u32 {
        match self {
            RenderedNode::Element { id, .. } => *id,
            RenderedNode::Text { id, .. } => *id,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            RenderedNode::Element {
                id,
                tag,
                style_id,
                style_props,
                attrs,
                events,
                children,
            } => serde_json::json!({
                "kind": "element",
                "id": id,
                "tag": tag,
                "style_id": style_id,
                "style_props": style_props,
                "attrs": attrs,
                "events": events,
                "children": children.iter().map(RenderedNode::to_json).collect::<Vec<_>>(),
            }),
            RenderedNode::Text { id, text } => serde_json::json!({
                "kind": "text",
                "id": id,
                "text": text,
            }),
        }
    }
}

/// Minimal UI patch operations consumed by HTML, TUI, Native, or Browser DOM drivers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Patch {
    ReplaceRoot {
        nodes: Vec<RenderedNode>,
    },
    SetText {
        node_id: u32,
        text: String,
    },
    SetAttr {
        node_id: u32,
        name: String,
        value: String,
    },
    RemoveAttr {
        node_id: u32,
        name: String,
    },
    SetStyleProp {
        node_id: u32,
        name: String,
        value: String,
    },
    RemoveStyleProp {
        node_id: u32,
        name: String,
    },
    ReplaceNode {
        node_id: u32,
        node: RenderedNode,
    },
    AppendChild {
        parent_id: u32,
        node: RenderedNode,
    },
    RemoveNode {
        node_id: u32,
    },
}

impl Patch {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Patch::ReplaceRoot { nodes } => serde_json::json!({
                "op": "replace_root",
                "nodes": nodes.iter().map(RenderedNode::to_json).collect::<Vec<_>>(),
            }),
            Patch::SetText { node_id, text } => serde_json::json!({
                "op": "set_text",
                "node_id": node_id,
                "text": text,
            }),
            Patch::SetAttr {
                node_id,
                name,
                value,
            } => serde_json::json!({
                "op": "set_attr",
                "node_id": node_id,
                "name": name,
                "value": value,
            }),
            Patch::RemoveAttr { node_id, name } => serde_json::json!({
                "op": "remove_attr",
                "node_id": node_id,
                "name": name,
            }),
            Patch::SetStyleProp {
                node_id,
                name,
                value,
            } => serde_json::json!({
                "op": "set_style_prop",
                "node_id": node_id,
                "name": name,
                "value": value,
            }),
            Patch::RemoveStyleProp { node_id, name } => serde_json::json!({
                "op": "remove_style_prop",
                "node_id": node_id,
                "name": name,
            }),
            Patch::ReplaceNode { node_id, node } => serde_json::json!({
                "op": "replace_node",
                "node_id": node_id,
                "node": node.to_json(),
            }),
            Patch::AppendChild { parent_id, node } => serde_json::json!({
                "op": "append_child",
                "parent_id": parent_id,
                "node": node.to_json(),
            }),
            Patch::RemoveNode { node_id } => serde_json::json!({
                "op": "remove_node",
                "node_id": node_id,
            }),
        }
    }
}

/// Complete, deterministic, serializable VM snapshot (.ysnap).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub route: Route,
    pub target: Target,
    /// Per-instance component state keyed by hierarchical instance path (e.g. "root", "root/Card#0").
    pub instance_state: BTreeMap<String, BTreeMap<String, Value>>,
    pub source_cache: BTreeMap<String, QueryState>,
    pub active_demands: BTreeMap<String, ActiveDemand>,
    pub rendered: Vec<RenderedNode>,
    pub next_command_id: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveDemand {
    pub kind: DemandKind,
    pub source: String,
    pub query: String,
    pub args: BTreeMap<String, Value>,
}

impl Snapshot {
    pub fn to_bytes(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_allocvec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }
}
