use crate::ir::{TargetDef, TargetPredicate, Version};
use crate::value::{CommandState, QueryState, Value};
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
    /// Active add-on library/UI framework packs attached to this target (e.g. `["adwaita"]`, `["shoelace", "chartjs"]`).
    #[serde(default)]
    pub packs: Vec<String>,
    /// Host-reported target platform version (e.g. `"17.4"` for iOS, `"4.14"` for GTK4, `"34"` for Android).
    #[serde(default)]
    pub version: Option<String>,
    /// Host-reported versions for active packs (e.g. `{"adwaita": "1.5"}`).
    #[serde(default)]
    pub pack_versions: BTreeMap<String, String>,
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
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        }
    }

    pub fn tui() -> Self {
        Self {
            port: "tui".into(),
            form: "terminal".into(),
            scheme: "dark".into(),
            width: 80,
            capabilities: vec!["keyboard".into(), "text_only".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        }
    }

    pub fn ios() -> Self {
        Self {
            port: "ios".into(),
            form: "mobile".into(),
            scheme: "light".into(),
            width: 393,
            capabilities: vec!["touch".into(), "safe_area".into(), "rich_layout".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        }
    }

    pub fn macos() -> Self {
        Self {
            port: "macos".into(),
            form: "desktop".into(),
            scheme: "light".into(),
            width: 1200,
            capabilities: vec!["hover".into(), "pointer".into(), "rich_layout".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        }
    }

    pub fn matches(&self, pred: &TargetPredicate, named: &[TargetDef]) -> bool {
        match pred {
            TargetPredicate::Any => true,
            TargetPredicate::Port(p) => self.port.eq_ignore_ascii_case(p),
            TargetPredicate::Pack(p) => self.packs.iter().any(|k| k.eq_ignore_ascii_case(p)),
            TargetPredicate::Form(f) => self.form.eq_ignore_ascii_case(f),
            TargetPredicate::Scheme(s) => self.scheme.eq_ignore_ascii_case(s),
            TargetPredicate::Supports(cap) => self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case(cap)),
            TargetPredicate::WidthLt(w) => self.width < *w,
            TargetPredicate::WidthGte(w) => self.width >= *w,
            TargetPredicate::VersionGte(req) => self
                .version
                .as_deref()
                .and_then(Version::parse)
                .is_some_and(|v| v >= *req),
            TargetPredicate::VersionLt(req) => self
                .version
                .as_deref()
                .and_then(Version::parse)
                .is_some_and(|v| v < *req),
            TargetPredicate::PackVersionGte(pack, req) => self
                .pack_versions
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(pack))
                .and_then(|(_, v)| Version::parse(v))
                .is_some_and(|v| v >= *req),
            TargetPredicate::PackVersionLt(pack, req) => self
                .pack_versions
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(pack))
                .and_then(|(_, v)| Version::parse(v))
                .is_some_and(|v| v < *req),
            TargetPredicate::Named(name) => named
                .iter()
                .find(|t| t.name == *name)
                .map(|t| self.matches(&t.predicate, named))
                .unwrap_or_else(|| self.port.eq_ignore_ascii_case(name)),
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

/// Stream delivery mode for incremental `StreamDelta` / `DataResult` updates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamDeliveryOp {
    #[default]
    Replace,
    Append,
    Patch,
    Delta,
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
    HostEvent {
        listener_id: String,
        #[serde(default = "default_null")]
        payload: Value,
    },
    DataResult {
        demand_id: String,
        ok: bool,
        value: Value,
    },
    DataResultSeq {
        demand_id: String,
        ok: bool,
        value: Value,
        seq: u64,
    },
    StreamDelta {
        demand_id: String,
        #[serde(default)]
        op: StreamDeliveryOp,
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
    HostEvent {
        listener_id: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
    DataResult {
        demand_id: String,
        ok: bool,
        value: serde_json::Value,
        #[serde(default)]
        op: Option<StreamDeliveryOp>,
        #[serde(default)]
        seq: Option<u64>,
    },
    StreamDelta {
        demand_id: String,
        #[serde(default)]
        op: StreamDeliveryOp,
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
            JsonInputEvent::HostEvent {
                listener_id,
                payload,
            } => InputEvent::HostEvent {
                listener_id,
                payload: Value::from_json(&payload),
            },
            JsonInputEvent::DataResult {
                demand_id,
                ok,
                value,
                op,
                seq,
            } => {
                if ok && matches!(op, Some(StreamDeliveryOp::Append | StreamDeliveryOp::Patch | StreamDeliveryOp::Delta)) {
                    InputEvent::StreamDelta {
                        demand_id,
                        op: op.unwrap(),
                        value: Value::from_json(&value),
                    }
                } else if let Some(s) = seq {
                    InputEvent::DataResultSeq {
                        demand_id,
                        ok,
                        value: Value::from_json(&value),
                        seq: s,
                    }
                } else {
                    InputEvent::DataResult {
                        demand_id,
                        ok,
                        value: Value::from_json(&value),
                    }
                }
            }
            JsonInputEvent::StreamDelta {
                demand_id,
                op,
                value,
            } => InputEvent::StreamDelta {
                demand_id,
                op,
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

/// Ambient host-level listener registration emitted by `<Host onShortcut(...)={...} />`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ListenerOp {
    Register {
        listener_id: String,
        kind: String,
        spec: Option<String>,
    },
    Unregister {
        listener_id: String,
    },
}

impl ListenerOp {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            ListenerOp::Register {
                listener_id,
                kind,
                spec,
            } => serde_json::json!({
                "op": "register",
                "listener_id": listener_id,
                "kind": kind,
                "spec": spec,
            }),
            ListenerOp::Unregister { listener_id } => serde_json::json!({
                "op": "unregister",
                "listener_id": listener_id,
            }),
        }
    }
}

/// Navigation intent emitted by `Route.go(...)` / `Route.replace(...)` so hosts sync URL/tabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RouteOp {
    Navigate {
        path: String,
        replace: bool,
    },
}

impl RouteOp {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            RouteOp::Navigate { path, replace } => serde_json::json!({
                "op": "navigate",
                "path": path,
                "replace": replace,
            }),
        }
    }
}

/// Output produced by every VM step (init or dispatch).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputBatch {
    pub patches: Vec<Patch>,
    pub demands: Vec<DemandOp>,
    pub commands: Vec<CommandInvoke>,
    #[serde(default)]
    pub listeners: Vec<ListenerOp>,
    #[serde(default)]
    pub routes: Vec<RouteOp>,
}

impl OutputBatch {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "patches": self.patches.iter().map(Patch::to_json).collect::<Vec<_>>(),
            "demands": self.demands.iter().map(DemandOp::to_json).collect::<Vec<_>>(),
            "commands": self.commands.iter().map(CommandInvoke::to_json).collect::<Vec<_>>(),
            "listeners": self.listeners.iter().map(ListenerOp::to_json).collect::<Vec<_>>(),
            "routes": self.routes.iter().map(RouteOp::to_json).collect::<Vec<_>>(),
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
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
                seq,
            } => {
                let mut json_args = serde_json::Map::new();
                for (k, v) in args {
                    json_args.insert(k.clone(), v.to_json());
                }
                let mut obj = serde_json::json!({
                    "op": "refresh",
                    "demand_id": demand_id,
                    "source": source,
                    "query": query,
                    "args": json_args,
                });
                if let Some(s) = seq {
                    obj["seq"] = serde_json::json!(s);
                }
                obj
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
        /// Additional composed style identifiers (`<Button::base::primary>`).
        #[serde(default)]
        extra_style_ids: Vec<String>,
        /// Evaluated dynamic style properties (e.g. `{"text-decoration": "line-through"}`).
        style_props: BTreeMap<String, String>,
        /// Stringified attributes for HTML/TUI drivers.
        attrs: BTreeMap<String, String>,
        /// Typed structured/binary/handle props for rich native/GPU/web widgets.
        #[serde(default)]
        props: BTreeMap<String, Value>,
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
                extra_style_ids,
                style_props,
                attrs,
                props,
                events,
                children,
            } => {
                let mut json_props = serde_json::Map::new();
                for (k, v) in props {
                    json_props.insert(k.clone(), v.to_json());
                }
                serde_json::json!({
                    "kind": "element",
                    "id": id,
                    "tag": tag,
                    "style_id": style_id,
                    "extra_style_ids": extra_style_ids,
                    "style_props": style_props,
                    "attrs": attrs,
                    "props": json_props,
                    "events": events,
                    "children": children.iter().map(RenderedNode::to_json).collect::<Vec<_>>(),
                })
            }
            RenderedNode::Text { id, text } => serde_json::json!({
                "kind": "text",
                "id": id,
                "text": text,
            }),
        }
    }
}

/// Minimal UI patch operations consumed by HTML, TUI, Native, Garnet, or Browser DOM drivers.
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
    SetProp {
        node_id: u32,
        name: String,
        value: Value,
    },
    RemoveProp {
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
    InsertChild {
        parent_id: u32,
        index: usize,
        node: RenderedNode,
    },
    MoveChild {
        parent_id: u32,
        node_id: u32,
        to_index: usize,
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
            Patch::SetProp {
                node_id,
                name,
                value,
            } => serde_json::json!({
                "op": "set_prop",
                "node_id": node_id,
                "name": name,
                "value": value.to_json(),
            }),
            Patch::RemoveProp { node_id, name } => serde_json::json!({
                "op": "remove_prop",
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
            Patch::InsertChild {
                parent_id,
                index,
                node,
            } => serde_json::json!({
                "op": "insert_child",
                "parent_id": parent_id,
                "index": index,
                "node": node.to_json(),
            }),
            Patch::MoveChild {
                parent_id,
                node_id,
                to_index,
            } => serde_json::json!({
                "op": "move_child",
                "parent_id": parent_id,
                "node_id": node_id,
                "to_index": to_index,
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
    /// Shared reactive `store` state keyed by store name.
    #[serde(default)]
    pub store_state: BTreeMap<String, BTreeMap<String, Value>>,
    pub source_cache: BTreeMap<String, QueryState>,
    #[serde(default)]
    pub stream_views: BTreeMap<String, QueryState>,
    #[serde(default)]
    pub command_states: BTreeMap<u32, CommandState>,
    pub active_demands: BTreeMap<String, ActiveDemand>,
    #[serde(default)]
    pub active_listeners: BTreeMap<String, ActiveListener>,
    #[serde(default)]
    pub node_ids: BTreeMap<String, u32>,
    #[serde(default = "default_next_node_id")]
    pub next_node_id: u32,
    pub rendered: Vec<RenderedNode>,
    pub next_command_id: u32,
}

fn default_next_node_id() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveListener {
    pub kind: String,
    pub spec: Option<String>,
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
