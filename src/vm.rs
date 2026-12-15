use crate::ir::*;
use crate::protocol::*;
use crate::signing::{self, VerifyError};
use crate::value::{CommandState, QueryState, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Portable, deterministic Yuai Bytecode VM with stable keyed node IDs,
/// per-instance component state, named slots, consumer stream combinators,
/// command lifecycle + ok/err handlers, ambient `<Host>` listeners, typed widgets,
/// and HMAC-SHA256 signed snapshots.
pub struct Vm {
    pub bundle: Bundle,
    pub route: Route,
    pub target: Target,
    /// Per-instance component state keyed by hierarchical instance path (e.g. "root", "root/Card#0").
    pub instance_state: BTreeMap<String, BTreeMap<String, Value>>,
    pub source_cache: BTreeMap<String, QueryState>,
    /// Per-call-site accumulated stream views (e.g. `.window(300)`, `.collect()`, `.keyed("id")`, `.fold(...)`).
    pub stream_views: BTreeMap<String, QueryState>,
    /// Observable command lifecycle keyed by `"Source.command"`.
    pub command_states: BTreeMap<String, CommandState>,
    pub active_demands: BTreeMap<String, ActiveDemand>,
    pub active_listeners: BTreeMap<String, ActiveListener>,
    /// Stable identity-based node ID table persisted across renders and snapshots.
    pub node_ids: BTreeMap<String, u32>,
    pub next_node_id: u32,
    pub rendered: Vec<RenderedNode>,
    pub next_command_id: u32,
    /// Ephemeral handler registries rebuilt during render.
    handlers: BTreeMap<(u32, String), BoundHandler>,
    host_handlers: BTreeMap<String, BoundHandler>,
    /// Active stream consumers keyed by raw `demand_id`.
    stream_consumers: BTreeMap<String, Vec<StreamConsumer>>,
    /// Tracks in-flight commands so `CommandResult` triggers `ok`/`err` handlers & `invalidates`.
    pending_commands: BTreeMap<u32, PendingCommand>,
}

#[derive(Debug, Clone)]
struct BoundHandler {
    instance_path: String,
    comp_name: String,
    param: Option<String>,
    locals: BTreeMap<String, Value>,
    parent_events: BTreeMap<String, Box<BoundHandler>>,
    chunk: Chunk,
}

#[derive(Debug, Clone)]
struct PendingCommand {
    source: String,
    command: String,
    instance_path: String,
    comp_name: String,
    locals: BTreeMap<String, Value>,
    parent_events: BTreeMap<String, Box<BoundHandler>>,
    ok_var: Option<String>,
    ok_chunk: Option<Chunk>,
    err_var: Option<String>,
    err_chunk: Option<Chunk>,
}

#[derive(Debug, Clone)]
struct StreamConsumer {
    view_key: String,
    instance_path: String,
    comp_name: String,
    locals: BTreeMap<String, Value>,
    ops: Vec<StreamOp>,
}

#[derive(Clone)]
struct SlotContext {
    comp: ComponentDef,
    instance_path: String,
    locals: BTreeMap<String, Value>,
    parent_events: BTreeMap<String, Box<BoundHandler>>,
    default_nodes: Vec<UiNode>,
    named_nodes: BTreeMap<String, Vec<UiNode>>,
}

impl Vm {
    /// Core ABI 1: Initialize a fresh VM from an immutable bundle and route.
    pub fn init(bundle: Bundle, route: Route) -> (Self, OutputBatch) {
        Self::init_with_target(bundle, route, Target::default())
    }

    /// Initialize a fresh VM with an explicit output port `Target` descriptor.
    pub fn init_with_target(bundle: Bundle, route: Route, target: Target) -> (Self, OutputBatch) {
        let mut vm = Self {
            bundle,
            route,
            target,
            instance_state: BTreeMap::new(),
            source_cache: BTreeMap::new(),
            stream_views: BTreeMap::new(),
            command_states: BTreeMap::new(),
            active_demands: BTreeMap::new(),
            active_listeners: BTreeMap::new(),
            node_ids: BTreeMap::new(),
            next_node_id: 1,
            rendered: Vec::new(),
            next_command_id: 1,
            handlers: BTreeMap::new(),
            host_handlers: BTreeMap::new(),
            stream_consumers: BTreeMap::new(),
            pending_commands: BTreeMap::new(),
        };
        let batch = vm.reconcile(Vec::new(), Vec::new());
        (vm, batch)
    }

    /// Core ABI 2: Restore a VM from an immutable bundle and a serialized snapshot (.ysnap).
    pub fn restore(bundle: Bundle, snapshot_bytes: &[u8]) -> Result<Self, postcard::Error> {
        let snap = Snapshot::from_bytes(snapshot_bytes)?;
        let mut vm = Self {
            bundle,
            route: snap.route,
            target: snap.target,
            instance_state: snap.instance_state,
            source_cache: snap.source_cache,
            stream_views: snap.stream_views,
            command_states: snap.command_states,
            active_demands: snap.active_demands,
            active_listeners: snap.active_listeners,
            node_ids: snap.node_ids,
            next_node_id: snap.next_node_id.max(1),
            rendered: snap.rendered,
            next_command_id: snap.next_command_id,
            handlers: BTreeMap::new(),
            host_handlers: BTreeMap::new(),
            stream_consumers: BTreeMap::new(),
            pending_commands: BTreeMap::new(),
        };
        let mut dummy_demands = BTreeMap::new();
        let mut dummy_listeners = BTreeMap::new();
        let _ = vm.render_entry(&mut dummy_demands, &mut dummy_listeners);
        Ok(vm)
    }

    /// Restore a VM from an HMAC-SHA256 signed snapshot, rejecting forged/tampered tokens.
    pub fn restore_signed(
        bundle: Bundle,
        signed_bytes: &[u8],
        secret: &[u8],
    ) -> Result<Self, String> {
        let payload = signing::verify_snapshot(signed_bytes, secret).map_err(|e| e.to_string())?;
        Self::restore(bundle, payload).map_err(|e| e.to_string())
    }

    /// Convenience accessor for root component state.
    pub fn root_state(&self) -> Option<&BTreeMap<String, Value>> {
        self.instance_state.get("root")
    }

    /// Core ABI 3: Dispatch an external InputEvent and produce UI patches, demand diffs,
    /// listener diffs, and commands.
    pub fn dispatch(&mut self, input: InputEvent) -> OutputBatch {
        let mut commands = Vec::new();
        let mut refreshes = Vec::new();

        match input {
            InputEvent::UserEvent {
                node_id,
                event,
                payload,
            } => {
                if let Some(bound) = self.handlers.get(&(node_id, event)).cloned() {
                    self.run_bound_handler(&bound, payload, &mut commands);
                }
            }
            InputEvent::HostEvent {
                listener_id,
                payload,
            } => {
                if let Some(bound) = self.host_handlers.get(&listener_id).cloned() {
                    self.run_bound_handler(&bound, payload, &mut commands);
                }
            }
            InputEvent::DataResult {
                demand_id,
                ok,
                value,
            } => {
                let qstate = if ok {
                    QueryState::Ready(value.clone())
                } else {
                    QueryState::Failed(value.clone())
                };
                self.source_cache.insert(demand_id.clone(), qstate);
                if ok {
                    self.apply_stream_update(&demand_id, StreamDeliveryOp::Replace, &value);
                } else if let Some(consumers) = self.stream_consumers.get(&demand_id).cloned() {
                    for c in consumers {
                        self.stream_views
                            .insert(c.view_key, QueryState::Failed(value.clone()));
                    }
                }
            }
            InputEvent::StreamDelta {
                demand_id,
                op,
                value,
            } => {
                // Keep raw source_cache updated for `.latest()` / plain consumers
                let next_raw = match op {
                    StreamDeliveryOp::Replace | StreamDeliveryOp::Delta => value.clone(),
                    StreamDeliveryOp::Append => {
                        let mut list = match self.source_cache.get(&demand_id) {
                            Some(QueryState::Ready(Value::List(l)))
                            | Some(QueryState::Stale(Value::List(l))) => l.clone(),
                            _ => Vec::new(),
                        };
                        list.push(value.clone());
                        Value::List(list)
                    }
                    StreamDeliveryOp::Patch => value.clone(),
                };
                self.source_cache
                    .insert(demand_id.clone(), QueryState::Ready(next_raw));
                self.apply_stream_update(&demand_id, op, &value);
            }
            InputEvent::CommandResult {
                command_id,
                ok,
                value,
            } => {
                if let Some(pending) = self.pending_commands.remove(&command_id) {
                    let cmd_key = format!("{}.{}", pending.source, pending.command);
                    if ok {
                        self.command_states
                            .insert(cmd_key, CommandState::Succeeded(value.clone()));
                        if let Some(ok_chunk) = &pending.ok_chunk {
                            let mut locals = pending.locals.clone();
                            if let Some(v) = &pending.ok_var {
                                locals.insert(v.clone(), value.clone());
                            }
                            let _ = self.eval_chunk(
                                &pending.instance_path,
                                &pending.comp_name,
                                ok_chunk,
                                &locals,
                                &pending.parent_events,
                                &mut commands,
                            );
                        }

                        let invalidates = self
                            .bundle
                            .sources
                            .iter()
                            .find(|s| s.name == pending.source)
                            .and_then(|s| s.commands.iter().find(|c| c.name == pending.command))
                            .map(|c| c.invalidates.clone())
                            .unwrap_or_default();

                        for (demand_id, active) in &self.active_demands {
                            if active.source == pending.source && invalidates.contains(&active.query)
                            {
                                if let Some(QueryState::Ready(old_val)) =
                                    self.source_cache.get(demand_id).cloned()
                                {
                                    self.source_cache
                                        .insert(demand_id.clone(), QueryState::Stale(old_val));
                                }
                                if let Some(consumers) = self.stream_consumers.get(demand_id) {
                                    for c in consumers {
                                        if let Some(QueryState::Ready(old_val)) =
                                            self.stream_views.get(&c.view_key).cloned()
                                        {
                                            self.stream_views.insert(
                                                c.view_key.clone(),
                                                QueryState::Stale(old_val),
                                            );
                                        }
                                    }
                                }
                                refreshes.push(DemandOp::Refresh {
                                    demand_id: demand_id.clone(),
                                    source: active.source.clone(),
                                    query: active.query.clone(),
                                    args: active.args.clone(),
                                });
                            }
                        }
                    } else {
                        self.command_states
                            .insert(cmd_key, CommandState::Failed(value.clone()));
                        if let Some(err_chunk) = &pending.err_chunk {
                            let mut locals = pending.locals.clone();
                            if let Some(v) = &pending.err_var {
                                locals.insert(v.clone(), value);
                            }
                            let _ = self.eval_chunk(
                                &pending.instance_path,
                                &pending.comp_name,
                                err_chunk,
                                &locals,
                                &pending.parent_events,
                                &mut commands,
                            );
                        }
                    }
                }
            }
            InputEvent::RouteChanged { route } => {
                self.route = route;
            }
            InputEvent::TargetChanged { target } => {
                self.target = target;
            }
        }

        self.reconcile(commands, refreshes)
    }

    fn run_bound_handler(
        &mut self,
        bound: &BoundHandler,
        payload: Value,
        commands: &mut Vec<CommandInvoke>,
    ) {
        let mut locals = bound.locals.clone();
        if let Some(param) = &bound.param {
            locals.insert(param.clone(), payload);
        }
        let _ = self.eval_chunk(
            &bound.instance_path,
            &bound.comp_name,
            &bound.chunk,
            &locals,
            &bound.parent_events,
            commands,
        );
    }

    fn apply_stream_update(&mut self, demand_id: &str, op: StreamDeliveryOp, incoming: &Value) {
        let Some(consumers) = self.stream_consumers.get(demand_id).cloned() else {
            return;
        };
        let empty_events = BTreeMap::new();
        let mut dummy_cmds = Vec::new();
        for c in consumers {
            let current = match self.stream_views.get(&c.view_key) {
                Some(QueryState::Ready(v)) | Some(QueryState::Stale(v)) => Some(v.clone()),
                _ => None,
            };
            let mut acc = current;
            for sop in &c.ops {
                acc = Some(match sop {
                    StreamOp::Latest => incoming.clone(),
                    StreamOp::Collect => {
                        let mut list = match acc {
                            Some(Value::List(l)) => l,
                            _ => Vec::new(),
                        };
                        if matches!(op, StreamDeliveryOp::Replace) && matches!(incoming, Value::List(_))
                        {
                            if let Value::List(new_l) = incoming {
                                list = new_l.clone();
                            }
                        } else {
                            list.push(incoming.clone());
                        }
                        Value::List(list)
                    }
                    StreamOp::Window(limit) => {
                        let mut list = match acc {
                            Some(Value::List(l)) => l,
                            _ => Vec::new(),
                        };
                        if matches!(op, StreamDeliveryOp::Replace) && matches!(incoming, Value::List(_))
                        {
                            if let Value::List(new_l) = incoming {
                                list = new_l.clone();
                            }
                        } else {
                            list.push(incoming.clone());
                        }
                        if list.len() > *limit {
                            let excess = list.len() - *limit;
                            list.drain(0..excess);
                        }
                        Value::List(list)
                    }
                    StreamOp::Keyed(key_field) => {
                        let mut list = match acc {
                            Some(Value::List(l)) => l,
                            _ => Vec::new(),
                        };
                        if let Value::Map(patch_map) = incoming {
                            if patch_map.contains_key("upsert") || patch_map.contains_key("remove")
                            {
                                if let Some(Value::List(removes)) = patch_map.get("remove") {
                                    let rem_keys: BTreeSet<String> =
                                        removes.iter().map(Value::to_display_string).collect();
                                    list.retain(|item| {
                                        !rem_keys
                                            .contains(&item.get_field(key_field).to_display_string())
                                    });
                                }
                                if let Some(Value::List(upserts)) = patch_map.get("upsert") {
                                    for item in upserts {
                                        let k = item.get_field(key_field).to_display_string();
                                        if let Some(pos) = list.iter().position(|existing| {
                                            existing.get_field(key_field).to_display_string() == k
                                        }) {
                                            list[pos] = item.clone();
                                        } else {
                                            list.push(item.clone());
                                        }
                                    }
                                }
                            } else {
                                let k = incoming.get_field(key_field).to_display_string();
                                if let Some(pos) = list.iter().position(|existing| {
                                    existing.get_field(key_field).to_display_string() == k
                                }) {
                                    list[pos] = incoming.clone();
                                } else {
                                    list.push(incoming.clone());
                                }
                            }
                        } else if let Value::List(new_l) = incoming {
                            list = new_l.clone();
                        }
                        Value::List(list)
                    }
                    StreamOp::Fold {
                        init,
                        acc_var,
                        item_var,
                        reducer,
                    } => {
                        let prev = match acc {
                            Some(v) => v,
                            None => self.eval_chunk(
                                &c.instance_path,
                                &c.comp_name,
                                init,
                                &c.locals,
                                &empty_events,
                                &mut dummy_cmds,
                            ),
                        };
                        let mut fold_locals = c.locals.clone();
                        fold_locals.insert(acc_var.clone(), prev);
                        fold_locals.insert(item_var.clone(), incoming.clone());
                        self.eval_chunk(
                            &c.instance_path,
                            &c.comp_name,
                            reducer,
                            &fold_locals,
                            &empty_events,
                            &mut dummy_cmds,
                        )
                    }
                });
            }
            if let Some(val) = acc {
                self.stream_views.insert(c.view_key, QueryState::Ready(val));
            }
        }
    }

    /// Core ABI 4: Serialize the entire VM state into a compact binary snapshot (.ysnap).
    pub fn snapshot(&self) -> Result<Vec<u8>, postcard::Error> {
        let snap = Snapshot {
            route: self.route.clone(),
            target: self.target.clone(),
            instance_state: self.instance_state.clone(),
            source_cache: self.source_cache.clone(),
            stream_views: self.stream_views.clone(),
            command_states: self.command_states.clone(),
            active_demands: self.active_demands.clone(),
            active_listeners: self.active_listeners.clone(),
            node_ids: self.node_ids.clone(),
            next_node_id: self.next_node_id,
            rendered: self.rendered.clone(),
            next_command_id: self.next_command_id,
        };
        snap.to_bytes()
    }

    /// Serialize and sign the snapshot with HMAC-SHA256 for untrusted client round-trips.
    pub fn snapshot_signed(&self, secret: &[u8]) -> Result<Vec<u8>, postcard::Error> {
        let raw = self.snapshot()?;
        Ok(signing::sign_snapshot(&raw, secret))
    }

    /// Verify a signed snapshot without restoring.
    pub fn verify_signed<'a>(signed: &'a [u8], secret: &[u8]) -> Result<&'a [u8], VerifyError> {
        signing::verify_snapshot(signed, secret)
    }

    fn alloc_stable_id(&mut self, identity_key: &str) -> u32 {
        if let Some(&id) = self.node_ids.get(identity_key) {
            id
        } else {
            let id = self.next_node_id;
            self.next_node_id += 1;
            self.node_ids.insert(identity_key.to_string(), id);
            id
        }
    }

    fn ensure_instance_state(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        locals: &BTreeMap<String, Value>,
    ) {
        if self.instance_state.contains_key(instance_path) {
            return;
        }
        let mut map = BTreeMap::new();
        let mut dummy_cmds = Vec::new();
        let empty_events = BTreeMap::new();
        for s in &comp.states {
            let val = s
                .default
                .as_ref()
                .map(|c| {
                    self.eval_chunk(
                        instance_path,
                        &comp.name,
                        c,
                        locals,
                        &empty_events,
                        &mut dummy_cmds,
                    )
                })
                .unwrap_or(Value::Null);
            map.insert(s.name.clone(), val);
        }
        self.instance_state.insert(instance_path.to_string(), map);
    }

    fn reconcile(
        &mut self,
        commands: Vec<CommandInvoke>,
        mut extra_demands: Vec<DemandOp>,
    ) -> OutputBatch {
        let mut new_demands = BTreeMap::new();
        let mut new_listeners = BTreeMap::new();
        self.handlers.clear();
        self.host_handlers.clear();
        self.stream_consumers.clear();

        let new_tree = self.render_entry(&mut new_demands, &mut new_listeners);
        let patches = diff_trees(&self.rendered, &new_tree);
        self.rendered = new_tree;

        let mut demand_ops = Vec::new();
        for (id, demand) in &new_demands {
            if !self.active_demands.contains_key(id) {
                demand_ops.push(DemandOp::Subscribe {
                    demand_id: id.clone(),
                    kind: demand.kind,
                    source: demand.source.clone(),
                    query: demand.query.clone(),
                    args: demand.args.clone(),
                });
            }
        }
        for id in self.active_demands.keys() {
            if !new_demands.contains_key(id) {
                demand_ops.push(DemandOp::Unsubscribe {
                    demand_id: id.clone(),
                });
            }
        }
        demand_ops.append(&mut extra_demands);
        self.active_demands = new_demands;

        let mut listener_ops = Vec::new();
        for (id, listener) in &new_listeners {
            if !self.active_listeners.contains_key(id) {
                listener_ops.push(ListenerOp::Register {
                    listener_id: id.clone(),
                    kind: listener.kind.clone(),
                    spec: listener.spec.clone(),
                });
            }
        }
        for id in self.active_listeners.keys() {
            if !new_listeners.contains_key(id) {
                listener_ops.push(ListenerOp::Unregister {
                    listener_id: id.clone(),
                });
            }
        }
        self.active_listeners = new_listeners;

        OutputBatch {
            patches,
            demands: demand_ops,
            commands,
            listeners: listener_ops,
        }
    }

    fn render_entry(
        &mut self,
        demands: &mut BTreeMap<String, ActiveDemand>,
        listeners: &mut BTreeMap<String, ActiveListener>,
    ) -> Vec<RenderedNode> {
        let entry_name = self.bundle.entry.clone();
        if let Some(comp) = self.bundle.get_component(&entry_name).cloned() {
            let locals = BTreeMap::new();
            let parent_events = BTreeMap::new();
            self.ensure_instance_state(&comp, "root", &locals);
            self.render_nodes(
                &comp,
                "root",
                "root",
                &comp.render,
                &locals,
                &parent_events,
                None,
                demands,
                listeners,
            )
        } else {
            Vec::new()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_nodes(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        node_path: &str,
        nodes: &[UiNode],
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        slot: Option<&SlotContext>,
        demands: &mut BTreeMap<String, ActiveDemand>,
        listeners: &mut BTreeMap<String, ActiveListener>,
    ) -> Vec<RenderedNode> {
        let mut out = Vec::new();
        for (idx, node) in nodes.iter().enumerate() {
            let child_node_path = format!("{}/{}", node_path, idx);
            self.render_node(
                comp,
                instance_path,
                &child_node_path,
                idx,
                node,
                locals,
                parent_events,
                slot,
                demands,
                listeners,
                &mut out,
            );
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        node_path: &str,
        sibling_idx: usize,
        node: &UiNode,
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        slot: Option<&SlotContext>,
        demands: &mut BTreeMap<String, ActiveDemand>,
        listeners: &mut BTreeMap<String, ActiveListener>,
        out: &mut Vec<RenderedNode>,
    ) {
        let mut dummy_cmds = Vec::new();
        match node {
            UiNode::TextStatic(s) => {
                let id = self.alloc_stable_id(node_path);
                out.push(RenderedNode::Text {
                    id,
                    text: s.clone(),
                });
            }
            UiNode::TextExpr(chunk) => {
                let id = self.alloc_stable_id(node_path);
                let val = self.eval_chunk(
                    instance_path,
                    &comp.name,
                    chunk,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                );
                out.push(RenderedNode::Text {
                    id,
                    text: val.to_display_string(),
                });
            }
            UiNode::Element {
                tag,
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
            } => {
                let id = self.alloc_stable_id(node_path);
                let mut rendered_attrs = BTreeMap::new();
                let mut rendered_props = BTreeMap::new();
                let mut style_id = None;
                let mut extra_style_ids = Vec::new();
                let mut style_props = BTreeMap::new();

                for (sidx, sref) in style_ref.iter().chain(extra_styles.iter()).enumerate() {
                    if let Some(sdef) = comp.styles.iter().find(|s| s.name == sref.name) {
                        if sidx == 0 {
                            style_id = Some(sdef.class_name.clone());
                        } else {
                            extra_style_ids.push(sdef.class_name.clone());
                        }
                        let mut style_locals = locals.clone();
                        for (i, param) in sdef.params.iter().enumerate() {
                            let arg_val = sref
                                .args
                                .get(i)
                                .map(|c| {
                                    self.eval_chunk(
                                        instance_path,
                                        &comp.name,
                                        c,
                                        locals,
                                        parent_events,
                                        &mut dummy_cmds,
                                    )
                                })
                                .or_else(|| param.default.clone())
                                .unwrap_or(Value::Null);
                            style_locals.insert(param.name.clone(), arg_val);
                        }
                        for prop in &sdef.props {
                            if let StyleValue::Dynamic(chunk) = &prop.value {
                                let v = self.eval_chunk(
                                    instance_path,
                                    &comp.name,
                                    chunk,
                                    &style_locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                );
                                style_props.insert(prop.name.clone(), v.to_display_string());
                            }
                        }
                        let named_targets = self.bundle.targets.clone();
                        for rule in &sdef.rules {
                            if self.target.matches(&rule.predicate, &named_targets) {
                                for prop in &rule.props {
                                    let val = match &prop.value {
                                        StyleValue::Static(s) => s.clone(),
                                        StyleValue::Dynamic(chunk) => self
                                            .eval_chunk(
                                                instance_path,
                                                &comp.name,
                                                chunk,
                                                &style_locals,
                                                parent_events,
                                                &mut dummy_cmds,
                                            )
                                            .to_display_string(),
                                    };
                                    style_props.insert(prop.name.clone(), val);
                                }
                            }
                        }
                    }
                }

                for attr in attrs {
                    let val = self.eval_chunk(
                        instance_path,
                        &comp.name,
                        &attr.value,
                        locals,
                        parent_events,
                        &mut dummy_cmds,
                    );
                    rendered_attrs.insert(attr.name.clone(), val.to_display_string());
                    rendered_props.insert(attr.name.clone(), val);
                }

                let mut event_names = Vec::new();
                for ev in events {
                    event_names.push(ev.event.clone());
                    self.handlers.insert(
                        (id, ev.event.clone()),
                        BoundHandler {
                            instance_path: instance_path.to_string(),
                            comp_name: comp.name.clone(),
                            param: ev.param.clone(),
                            locals: locals.clone(),
                            parent_events: parent_events.clone(),
                            chunk: ev.handler.clone(),
                        },
                    );
                }

                // Semantic primitive normalization for the active port
                let resolved_tag = self.normalize_tag_for_active_port(tag);

                let rendered_children = self.render_nodes(
                    comp,
                    instance_path,
                    node_path,
                    children,
                    locals,
                    parent_events,
                    slot,
                    demands,
                    listeners,
                );
                out.push(RenderedNode::Element {
                    id,
                    tag: resolved_tag,
                    style_id,
                    extra_style_ids,
                    style_props,
                    attrs: rendered_attrs,
                    props: rendered_props,
                    events: event_names,
                    children: rendered_children,
                });
            }
            UiNode::When {
                source,
                query,
                args,
                stream_ops,
                pending,
                failed_var,
                failed,
                stale_var,
                stale,
                ready_var,
                ready,
            } => {
                let mut eval_args = BTreeMap::new();
                for (name, chunk) in args {
                    let val = self.eval_chunk(
                        instance_path,
                        &comp.name,
                        chunk,
                        locals,
                        parent_events,
                        &mut dummy_cmds,
                    );
                    eval_args.insert(name.clone(), val);
                }
                let kind = self.demand_kind_for(source, query);
                let demand_id = make_demand_id(source, query, &eval_args);
                demands.insert(
                    demand_id.clone(),
                    ActiveDemand {
                        kind,
                        source: source.clone(),
                        query: query.clone(),
                        args: eval_args,
                    },
                );

                let qstate = if !stream_ops.is_empty() {
                    let view_key = format!("{}|{}", demand_id, node_path);
                    self.stream_consumers
                        .entry(demand_id.clone())
                        .or_default()
                        .push(StreamConsumer {
                            view_key: view_key.clone(),
                            instance_path: instance_path.to_string(),
                            comp_name: comp.name.clone(),
                            locals: locals.clone(),
                            ops: stream_ops.clone(),
                        });
                    self.stream_views
                        .get(&view_key)
                        .cloned()
                        .or_else(|| {
                            // If raw cache already has a Ready value (e.g. fixture pre-seeded), derive initial view!
                            if let Some(QueryState::Ready(v)) = self.source_cache.get(&demand_id).cloned()
                            {
                                self.apply_stream_update(&demand_id, StreamDeliveryOp::Replace, &v);
                                self.stream_views.get(&view_key).cloned()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(QueryState::Pending)
                } else {
                    self.source_cache
                        .get(&demand_id)
                        .cloned()
                        .unwrap_or(QueryState::Pending)
                };

                match qstate {
                    QueryState::Pending => {
                        let p = format!("{}/pending", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            pending,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                    QueryState::Failed(err) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = failed_var {
                            sub_locals.insert(var.clone(), err);
                        }
                        let p = format!("{}/failed", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            failed,
                            &sub_locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                    QueryState::Stale(val) => {
                        let mut sub_locals = locals.clone();
                        if !stale.is_empty() {
                            if let Some(var) = stale_var {
                                sub_locals.insert(var.clone(), val);
                            }
                            let p = format!("{}/stale", node_path);
                            let mut branch = self.render_nodes(
                                comp,
                                instance_path,
                                &p,
                                stale,
                                &sub_locals,
                                parent_events,
                                slot,
                                demands,
                                listeners,
                            );
                            out.append(&mut branch);
                        } else {
                            if let Some(var) = ready_var {
                                sub_locals.insert(var.clone(), val);
                            }
                            let p = format!("{}/ready", node_path);
                            let mut branch = self.render_nodes(
                                comp,
                                instance_path,
                                &p,
                                ready,
                                &sub_locals,
                                parent_events,
                                slot,
                                demands,
                                listeners,
                            );
                            out.append(&mut branch);
                        }
                    }
                    QueryState::Ready(val) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = ready_var {
                            sub_locals.insert(var.clone(), val);
                        }
                        let p = format!("{}/ready", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            ready,
                            &sub_locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                }
            }
            UiNode::WhenCommand {
                source,
                command,
                idle,
                running,
                succeeded_var,
                succeeded,
                failed_var,
                failed,
            } => {
                let cmd_key = format!("{}.{}", source, command);
                let cstate = self
                    .command_states
                    .get(&cmd_key)
                    .cloned()
                    .unwrap_or(CommandState::Idle);
                match cstate {
                    CommandState::Idle => {
                        let p = format!("{}/cmd_idle", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            idle,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                    CommandState::Running => {
                        let p = format!("{}/cmd_running", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            running,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                    CommandState::Succeeded(val) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = succeeded_var {
                            sub_locals.insert(var.clone(), val);
                        }
                        let p = format!("{}/cmd_ok", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            succeeded,
                            &sub_locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                    CommandState::Failed(err) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = failed_var {
                            sub_locals.insert(var.clone(), err);
                        }
                        let p = format!("{}/cmd_err", node_path);
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            failed,
                            &sub_locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut branch);
                    }
                }
            }
            UiNode::WhenValue { expr, arms } => {
                let val = self.eval_chunk(
                    instance_path,
                    &comp.name,
                    expr,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                );
                for (arm_idx, (pat, body)) in arms.iter().enumerate() {
                    let matched = match pat {
                        ValuePattern::Wildcard => true,
                        ValuePattern::Literal(lit) => &val == lit,
                        ValuePattern::Variant(v) => val.to_display_string() == *v,
                    };
                    if matched {
                        let p = format!("{}/wv#{}", node_path, arm_idx);
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            body,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut rendered);
                        break;
                    }
                }
            }
            UiNode::WhenTarget { arms } => {
                let named_targets = self.bundle.targets.clone();
                for (arm_idx, (pred, body)) in arms.iter().enumerate() {
                    if self.target.matches(pred, &named_targets) {
                        let p = format!("{}/wt#{}", node_path, arm_idx);
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            body,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut rendered);
                        break;
                    }
                }
            }
            UiNode::Let { name, value, body } => {
                let val = self.eval_chunk(
                    instance_path,
                    &comp.name,
                    value,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                );
                let mut sub_locals = locals.clone();
                sub_locals.insert(name.clone(), val);
                let mut rendered = self.render_nodes(
                    comp,
                    instance_path,
                    node_path,
                    body,
                    &sub_locals,
                    parent_events,
                    slot,
                    demands,
                    listeners,
                );
                out.append(&mut rendered);
            }
            UiNode::For {
                item_var,
                list_expr,
                key_expr,
                body,
            } => {
                let list_val = self.eval_chunk(
                    instance_path,
                    &comp.name,
                    list_expr,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                );
                if let Value::List(items) = list_val {
                    for (idx, item) in items.into_iter().enumerate() {
                        let mut sub_locals = locals.clone();
                        sub_locals.insert(item_var.clone(), item);
                        let key_str = key_expr
                            .as_ref()
                            .map(|k| {
                                self.eval_chunk(
                                    instance_path,
                                    &comp.name,
                                    k,
                                    &sub_locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                )
                                .to_display_string()
                            })
                            .unwrap_or_else(|| idx.to_string());
                        let child_inst_path = format!("{}/for:{}", instance_path, key_str);
                        let child_node_path = format!("{}/k:{}", node_path, key_str);
                        let mut rendered = self.render_nodes(
                            comp,
                            &child_inst_path,
                            &child_node_path,
                            body,
                            &sub_locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut rendered);
                    }
                }
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_val = self.eval_chunk(
                    instance_path,
                    &comp.name,
                    cond,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                );
                let (suffix, branch) = if cond_val.is_truthy() {
                    ("then", then_branch)
                } else {
                    ("else", else_branch)
                };
                let p = format!("{}/{}", node_path, suffix);
                let mut rendered = self.render_nodes(
                    comp,
                    instance_path,
                    &p,
                    branch,
                    locals,
                    parent_events,
                    slot,
                    demands,
                    listeners,
                );
                out.append(&mut rendered);
            }
            UiNode::ComponentRef {
                name,
                props,
                events,
                children,
            } => {
                if let Some(child_comp) = self.bundle.get_component(name).cloned() {
                    let child_path = format!("{}/{}#{}", instance_path, name, sibling_idx);
                    let mut child_locals = BTreeMap::new();
                    for prop_decl in &child_comp.properties {
                        if let Some(def) = &prop_decl.default {
                            let v = self.eval_chunk(
                                instance_path,
                                &comp.name,
                                def,
                                locals,
                                parent_events,
                                &mut dummy_cmds,
                            );
                            child_locals.insert(prop_decl.name.clone(), v);
                        }
                    }
                    for (pname, pchunk) in props {
                        let v = self.eval_chunk(
                            instance_path,
                            &comp.name,
                            pchunk,
                            locals,
                            parent_events,
                            &mut dummy_cmds,
                        );
                        child_locals.insert(pname.clone(), v);
                    }
                    self.ensure_instance_state(&child_comp, &child_path, &child_locals);

                    let mut child_parent_events = BTreeMap::new();
                    for ev in events {
                        child_parent_events.insert(
                            ev.event.clone(),
                            Box::new(BoundHandler {
                                instance_path: instance_path.to_string(),
                                comp_name: comp.name.clone(),
                                param: ev.param.clone(),
                                locals: locals.clone(),
                                parent_events: parent_events.clone(),
                                chunk: ev.handler.clone(),
                            }),
                        );
                    }

                    let mut default_nodes = Vec::new();
                    let mut named_nodes: BTreeMap<String, Vec<UiNode>> = BTreeMap::new();
                    for ch in children {
                        if let UiNode::SlotFill {
                            name: sname,
                            children: fill_children,
                        } = ch
                        {
                            named_nodes
                                .entry(sname.clone())
                                .or_default()
                                .extend(fill_children.clone());
                        } else {
                            default_nodes.push(ch.clone());
                        }
                    }

                    let slot_ctx = SlotContext {
                        comp: comp.clone(),
                        instance_path: instance_path.to_string(),
                        locals: locals.clone(),
                        parent_events: parent_events.clone(),
                        default_nodes,
                        named_nodes,
                    };
                    let mut rendered = self.render_nodes(
                        &child_comp,
                        &child_path,
                        &child_path,
                        &child_comp.render,
                        &child_locals,
                        &child_parent_events,
                        Some(&slot_ctx),
                        demands,
                        listeners,
                    );
                    out.append(&mut rendered);
                } else if let Some(widget_def) = self.bundle.get_widget(name).cloned() {
                    let port_provides = self.active_port_provides_widget(name);
                    if !port_provides && !widget_def.fallback.is_empty() {
                        let p = format!("{}/fallback", node_path);
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            &widget_def.fallback,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.append(&mut rendered);
                    } else {
                        let id = self.alloc_stable_id(node_path);
                        let mut rendered_attrs = BTreeMap::new();
                        let mut rendered_props = BTreeMap::new();
                        for prop_decl in &widget_def.properties {
                            if let Some(def) = &prop_decl.default {
                                let v = self.eval_chunk(
                                    instance_path,
                                    &comp.name,
                                    def,
                                    locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                );
                                rendered_attrs.insert(prop_decl.name.clone(), v.to_display_string());
                                rendered_props.insert(prop_decl.name.clone(), v);
                            }
                        }
                        for (pname, pchunk) in props {
                            let v = self.eval_chunk(
                                instance_path,
                                &comp.name,
                                pchunk,
                                locals,
                                parent_events,
                                &mut dummy_cmds,
                            );
                            rendered_attrs.insert(pname.clone(), v.to_display_string());
                            rendered_props.insert(pname.clone(), v);
                        }
                        let mut event_names = Vec::new();
                        for ev in events {
                            event_names.push(ev.event.clone());
                            self.handlers.insert(
                                (id, ev.event.clone()),
                                BoundHandler {
                                    instance_path: instance_path.to_string(),
                                    comp_name: comp.name.clone(),
                                    param: ev.param.clone(),
                                    locals: locals.clone(),
                                    parent_events: parent_events.clone(),
                                    chunk: ev.handler.clone(),
                                },
                            );
                        }
                        let rendered_children = self.render_nodes(
                            comp,
                            instance_path,
                            node_path,
                            children,
                            locals,
                            parent_events,
                            slot,
                            demands,
                            listeners,
                        );
                        out.push(RenderedNode::Element {
                            id,
                            tag: name.clone(),
                            style_id: None,
                            extra_style_ids: Vec::new(),
                            style_props: BTreeMap::new(),
                            attrs: rendered_attrs,
                            props: rendered_props,
                            events: event_names,
                            children: rendered_children,
                        });
                    }
                }
            }
            UiNode::HostListener { events } => {
                for (i, ev) in events.iter().enumerate() {
                    let lid = format!(
                        "{}:{}#{}({})",
                        node_path,
                        ev.kind,
                        i,
                        ev.spec.as_deref().unwrap_or("")
                    );
                    listeners.insert(
                        lid.clone(),
                        ActiveListener {
                            kind: ev.kind.clone(),
                            spec: ev.spec.clone(),
                        },
                    );
                    self.host_handlers.insert(
                        lid,
                        BoundHandler {
                            instance_path: instance_path.to_string(),
                            comp_name: comp.name.clone(),
                            param: ev.param.clone(),
                            locals: locals.clone(),
                            parent_events: parent_events.clone(),
                            chunk: ev.handler.clone(),
                        },
                    );
                }
            }
            UiNode::Slot { name } => {
                if let Some(ctx) = slot {
                    let nodes_to_render = match name {
                        Some(n) => ctx.named_nodes.get(n).map(Vec::as_slice).unwrap_or(&[]),
                        None => &ctx.default_nodes,
                    };
                    let p = format!("{}/slot:{}", node_path, name.as_deref().unwrap_or("default"));
                    let mut rendered = self.render_nodes(
                        &ctx.comp,
                        &ctx.instance_path,
                        &p,
                        nodes_to_render,
                        &ctx.locals,
                        &ctx.parent_events,
                        None,
                        demands,
                        listeners,
                    );
                    out.append(&mut rendered);
                }
            }
            UiNode::SlotFill { .. } => {}
        }
    }

    fn normalize_tag_for_active_port(&self, tag: &str) -> String {
        if let Some(pdef) = self.bundle.get_port(&self.target.port) {
            if let Some(mapped) = pdef.normalizes.get(tag) {
                return mapped.clone();
            }
        }
        tag.to_string()
    }

    fn active_port_provides_widget(&self, widget_name: &str) -> bool {
        if let Some(pdef) = self.bundle.get_port(&self.target.port) {
            return pdef.widgets.contains(widget_name);
        }
        // If no custom PortDef is declared for this target, assume host handles it unless a fallback was requested via PortDef
        true
    }

    fn demand_kind_for(&self, source: &str, query: &str) -> DemandKind {
        if let Some(src) = self.bundle.sources.iter().find(|s| s.name == source) {
            if src.streams.iter().any(|st| st.name == query) {
                return DemandKind::Stream;
            }
        }
        DemandKind::Query
    }

    fn eval_chunk(
        &mut self,
        instance_path: &str,
        comp_name: &str,
        chunk: &Chunk,
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        commands: &mut Vec<CommandInvoke>,
    ) -> Value {
        let mut stack: Vec<Value> = Vec::new();
        let mut mut_locals = locals.clone();
        let mut ip = 0usize;

        while ip < chunk.ops.len() {
            match &chunk.ops[ip] {
                Op::PushConst(v) => stack.push(v.clone()),
                Op::LoadVar(name) => {
                    let val = mut_locals
                        .get(name)
                        .or_else(|| {
                            self.instance_state
                                .get(instance_path)
                                .and_then(|m| m.get(name))
                        })
                        .cloned()
                        .unwrap_or_else(|| {
                            // Enum variant literal fallback (e.g. `Critical` -> Value::String("Critical"))
                            if self
                                .bundle
                                .enums
                                .iter()
                                .any(|e| e.variants.iter().any(|v| v == name))
                            {
                                Value::String(name.clone())
                            } else {
                                Value::Null
                            }
                        });
                    stack.push(val);
                }
                Op::StoreLocal(name) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    mut_locals.insert(name.clone(), val);
                }
                Op::StoreState(name) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    self.instance_state
                        .entry(instance_path.to_string())
                        .or_default()
                        .insert(name.clone(), val.clone());
                    stack.push(val);
                }
                Op::GetField(field) => {
                    let target = stack.pop().unwrap_or(Value::Null);
                    stack.push(target.get_field(field));
                }
                Op::Index => {
                    let idx = stack.pop().unwrap_or(Value::Null);
                    let target = stack.pop().unwrap_or(Value::Null);
                    stack.push(target.get_index(&idx));
                }
                Op::MakeList(n) => {
                    let start = stack.len().saturating_sub(*n);
                    let items: Vec<Value> = stack.drain(start..).collect();
                    stack.push(Value::List(items));
                }
                Op::MakeMap(n) => {
                    let start = stack.len().saturating_sub(*n * 2);
                    let items: Vec<Value> = stack.drain(start..).collect();
                    let mut map = BTreeMap::new();
                    for pair in items.chunks(2) {
                        if pair.len() == 2 {
                            map.insert(pair[0].to_display_string(), pair[1].clone());
                        }
                    }
                    stack.push(Value::Map(map));
                }
                Op::Add => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a, b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(x + y),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x + y),
                        (Value::Int(x), Value::Float(y)) => Value::Float(x as f64 + y),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x + y as f64),
                        (x, y) => Value::String(format!(
                            "{}{}",
                            x.to_display_string(),
                            y.to_display_string()
                        )),
                    };
                    stack.push(res);
                }
                Op::Sub => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a, b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(x - y),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x - y),
                        (Value::Int(x), Value::Float(y)) => Value::Float(x as f64 - y),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x - y as f64),
                        _ => Value::Int(0),
                    };
                    stack.push(res);
                }
                Op::Mul => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a, b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(x * y),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x * y),
                        (Value::Int(x), Value::Float(y)) => Value::Float(x as f64 * y),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x * y as f64),
                        _ => Value::Int(0),
                    };
                    stack.push(res);
                }
                Op::Div => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a, b) {
                        (Value::Int(x), Value::Int(y)) if y != 0 => Value::Int(x / y),
                        (x, y) => match (x.as_f64(), y.as_f64()) {
                            (Some(xf), Some(yf)) if yf != 0.0 => Value::Float(xf / yf),
                            _ => Value::Float(0.0),
                        },
                    };
                    stack.push(res);
                }
                Op::Mod => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a, b) {
                        (Value::Int(x), Value::Int(y)) if y != 0 => Value::Int(x % y),
                        (x, y) => match (x.as_f64(), y.as_f64()) {
                            (Some(xf), Some(yf)) if yf != 0.0 => Value::Float(xf % yf),
                            _ => Value::Int(0),
                        },
                    };
                    stack.push(res);
                }
                Op::Neg => {
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match a {
                        Value::Int(x) => Value::Int(-x),
                        Value::Float(x) => Value::Float(-x),
                        _ => Value::Int(0),
                    };
                    stack.push(res);
                }
                Op::Eq => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let eq = match (&a, &b) {
                        (Value::Int(x), Value::Float(y)) => (*x as f64) == *y,
                        (Value::Float(x), Value::Int(y)) => *x == (*y as f64),
                        _ => a == b,
                    };
                    stack.push(Value::Bool(eq));
                }
                Op::Neq => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let eq = match (&a, &b) {
                        (Value::Int(x), Value::Float(y)) => (*x as f64) == *y,
                        (Value::Float(x), Value::Int(y)) => *x == (*y as f64),
                        _ => a == b,
                    };
                    stack.push(Value::Bool(!eq));
                }
                Op::Lt => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a.as_f64(), b.as_f64()) {
                        (Some(x), Some(y)) => x < y,
                        _ => a.to_display_string() < b.to_display_string(),
                    };
                    stack.push(Value::Bool(res));
                }
                Op::Lte => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a.as_f64(), b.as_f64()) {
                        (Some(x), Some(y)) => x <= y,
                        _ => a.to_display_string() <= b.to_display_string(),
                    };
                    stack.push(Value::Bool(res));
                }
                Op::Gt => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a.as_f64(), b.as_f64()) {
                        (Some(x), Some(y)) => x > y,
                        _ => a.to_display_string() > b.to_display_string(),
                    };
                    stack.push(Value::Bool(res));
                }
                Op::Gte => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    let res = match (a.as_f64(), b.as_f64()) {
                        (Some(x), Some(y)) => x >= y,
                        _ => a.to_display_string() >= b.to_display_string(),
                    };
                    stack.push(Value::Bool(res));
                }
                Op::Not => {
                    let a = stack.pop().unwrap_or(Value::Null);
                    stack.push(Value::Bool(!a.is_truthy()));
                }
                Op::And => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    stack.push(Value::Bool(a.is_truthy() && b.is_truthy()));
                }
                Op::Or => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    stack.push(Value::Bool(a.is_truthy() || b.is_truthy()));
                }
                Op::Concat(n) => {
                    let start = stack.len().saturating_sub(*n);
                    let parts: Vec<String> = stack
                        .drain(start..)
                        .map(|v| v.to_display_string())
                        .collect();
                    stack.push(Value::String(parts.concat()));
                }
                Op::JumpIfFalse(target) => {
                    let cond = stack.pop().unwrap_or(Value::Null);
                    if !cond.is_truthy() {
                        ip = *target;
                        continue;
                    }
                }
                Op::Jump(target) => {
                    ip = *target;
                    continue;
                }
                Op::CallFun { name, arg_count } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    let func = self
                        .bundle
                        .get_component(comp_name)
                        .and_then(|c| c.functions.iter().find(|f| f.name == *name))
                        .or_else(|| self.bundle.get_function(name))
                        .cloned();
                    let res = if let Some(fdef) = func {
                        let mut fn_locals = BTreeMap::new();
                        for (i, p) in fdef.params.iter().enumerate() {
                            let v = args
                                .get(i)
                                .cloned()
                                .or_else(|| p.default.clone())
                                .unwrap_or(Value::Null);
                            fn_locals.insert(p.name.clone(), v);
                        }
                        let empty_events = BTreeMap::new();
                        let mut dummy_cmds = Vec::new();
                        self.eval_chunk(
                            instance_path,
                            comp_name,
                            &fdef.body,
                            &fn_locals,
                            &empty_events,
                            &mut dummy_cmds,
                        )
                    } else {
                        Value::Null
                    };
                    stack.push(res);
                }
                Op::CallMethod { name, arg_count } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    let recv = stack.pop().unwrap_or(Value::Null);
                    stack.push(eval_builtin_method(&recv, name, &args));
                }
                Op::EmitEvent { event, arg_count } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    let payload = match args.len() {
                        0 => Value::Null,
                        1 => args.into_iter().next().unwrap(),
                        _ => Value::List(args),
                    };
                    if let Some(bound) = parent_events.get(event) {
                        self.run_bound_handler(bound, payload, commands);
                    }
                }
                Op::InvokeCommand {
                    source,
                    command,
                    arg_names,
                    ok_var,
                    ok_chunk,
                    err_var,
                    err_chunk,
                } => {
                    let n = arg_names.len();
                    let start = stack.len().saturating_sub(n);
                    let vals: Vec<Value> = stack.drain(start..).collect();
                    let mut args = BTreeMap::new();
                    for (name, val) in arg_names.iter().zip(vals.into_iter()) {
                        args.insert(name.clone(), val);
                    }
                    let cmd_id = self.next_command_id;
                    self.next_command_id += 1;
                    self.command_states
                        .insert(format!("{}.{}", source, command), CommandState::Running);
                    self.pending_commands.insert(
                        cmd_id,
                        PendingCommand {
                            source: source.clone(),
                            command: command.clone(),
                            instance_path: instance_path.to_string(),
                            comp_name: comp_name.to_string(),
                            locals: mut_locals.clone(),
                            parent_events: parent_events.clone(),
                            ok_var: ok_var.clone(),
                            ok_chunk: ok_chunk.clone(),
                            err_var: err_var.clone(),
                            err_chunk: err_chunk.clone(),
                        },
                    );
                    commands.push(CommandInvoke {
                        command_id: cmd_id,
                        source: source.clone(),
                        command: command.clone(),
                        args,
                    });
                    stack.push(Value::Null);
                }
                Op::LoadRoutePath => {
                    stack.push(Value::String(self.route.path.clone()));
                }
                Op::LoadRouteParam(key) => {
                    let v = self
                        .route
                        .params
                        .get(key)
                        .cloned()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    stack.push(v);
                }
                Op::Pop => {
                    stack.pop();
                }
            }
            ip += 1;
        }

        stack.pop().unwrap_or(Value::Null)
    }
}

fn eval_builtin_method(recv: &Value, name: &str, args: &[Value]) -> Value {
    match (recv, name) {
        (Value::List(l), "len" | "length") => Value::Int(l.len() as i64),
        (Value::List(l), "isEmpty") => Value::Bool(l.is_empty()),
        (Value::List(l), "contains") => {
            let needle = args.first().cloned().unwrap_or(Value::Null);
            Value::Bool(l.contains(&needle))
        }
        (Value::List(l), "slice") => {
            let start = args
                .first()
                .and_then(|v| v.as_f64())
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0)
                .min(l.len());
            let end = args
                .get(1)
                .and_then(|v| v.as_f64())
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(l.len())
                .min(l.len());
            if start <= end {
                Value::List(l[start..end].to_vec())
            } else {
                Value::List(Vec::new())
            }
        }
        (Value::List(l), "join") => {
            let sep = args
                .first()
                .map(Value::to_display_string)
                .unwrap_or_else(|| ",".into());
            let joined = l
                .iter()
                .map(Value::to_display_string)
                .collect::<Vec<_>>()
                .join(&sep);
            Value::String(joined)
        }
        (Value::String(s), "len" | "length") => Value::Int(s.chars().count() as i64),
        (Value::String(s), "isEmpty") => Value::Bool(s.is_empty()),
        (Value::String(s), "contains") => {
            let needle = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::Bool(s.contains(&needle))
        }
        (Value::String(s), "toLower") => Value::String(s.to_lowercase()),
        (Value::String(s), "toUpper") => Value::String(s.to_uppercase()),
        (Value::String(s), "trim") => Value::String(s.trim().to_string()),
        (Value::Float(f), "round") => Value::Int(f.round() as i64),
        (Value::Int(n), "round") => Value::Int(*n),
        (v, "toFixed") => {
            let digits = args
                .first()
                .and_then(|a| a.as_f64())
                .map(|n| n.clamp(0.0, 10.0) as usize)
                .unwrap_or(1);
            let num = v.as_f64().unwrap_or(0.0);
            Value::String(format!("{:.*}", digits, num))
        }
        _ => Value::Null,
    }
}

pub fn make_demand_id(source: &str, query: &str, args: &BTreeMap<String, Value>) -> String {
    let mut json_args = serde_json::Map::new();
    for (k, v) in args {
        json_args.insert(k.clone(), v.to_json());
    }
    format!(
        "{}.{}({})",
        source,
        query,
        serde_json::Value::Object(json_args)
    )
}

fn diff_trees(old: &[RenderedNode], new: &[RenderedNode]) -> Vec<Patch> {
    if old.is_empty() || old.len() != new.len() {
        return vec![Patch::ReplaceRoot {
            nodes: new.to_vec(),
        }];
    }
    let mut patches = Vec::new();
    for (o, n) in old.iter().zip(new.iter()) {
        diff_node(o, n, &mut patches);
    }
    patches
}

fn diff_node(old: &RenderedNode, new: &RenderedNode, patches: &mut Vec<Patch>) {
    match (old, new) {
        (
            RenderedNode::Text { id: oid, text: ot },
            RenderedNode::Text { id: nid, text: nt },
        ) if oid == nid => {
            if ot != nt {
                patches.push(Patch::SetText {
                    node_id: *oid,
                    text: nt.clone(),
                });
            }
        }
        (
            RenderedNode::Element {
                id: oid,
                tag: otag,
                style_id: ostyle_id,
                extra_style_ids: oextra,
                style_props: ostyle_props,
                attrs: oattrs,
                props: oprops,
                children: ochildren,
                ..
            },
            RenderedNode::Element {
                id: nid,
                tag: ntag,
                style_id: nstyle_id,
                extra_style_ids: nextra,
                style_props: nstyle_props,
                attrs: nattrs,
                props: nprops,
                children: nchildren,
                ..
            },
        ) if oid == nid && otag == ntag && ostyle_id == nstyle_id && oextra == nextra => {
            for (k, v) in nattrs {
                if oattrs.get(k) != Some(v) {
                    patches.push(Patch::SetAttr {
                        node_id: *oid,
                        name: k.clone(),
                        value: v.clone(),
                    });
                }
            }
            for k in oattrs.keys() {
                if !nattrs.contains_key(k) {
                    patches.push(Patch::RemoveAttr {
                        node_id: *oid,
                        name: k.clone(),
                    });
                }
            }
            for (k, v) in nprops {
                if oprops.get(k) != Some(v) {
                    patches.push(Patch::SetProp {
                        node_id: *oid,
                        name: k.clone(),
                        value: v.clone(),
                    });
                }
            }
            for k in oprops.keys() {
                if !nprops.contains_key(k) {
                    patches.push(Patch::RemoveProp {
                        node_id: *oid,
                        name: k.clone(),
                    });
                }
            }
            for (k, v) in nstyle_props {
                if ostyle_props.get(k) != Some(v) {
                    patches.push(Patch::SetStyleProp {
                        node_id: *oid,
                        name: k.clone(),
                        value: v.clone(),
                    });
                }
            }
            for k in ostyle_props.keys() {
                if !nstyle_props.contains_key(k) {
                    patches.push(Patch::RemoveStyleProp {
                        node_id: *oid,
                        name: k.clone(),
                    });
                }
            }

            diff_children(*oid, ochildren, nchildren, patches);
        }
        (o, n) => {
            patches.push(Patch::ReplaceNode {
                node_id: o.id(),
                node: n.clone(),
            });
        }
    }
}

/// Keyed / stable-ID child list reconciliation (`RemoveNode`, `InsertChild`, `AppendChild`, `MoveChild`).
fn diff_children(
    parent_id: u32,
    ochildren: &[RenderedNode],
    nchildren: &[RenderedNode],
    patches: &mut Vec<Patch>,
) {
    let old_map: BTreeMap<u32, &RenderedNode> = ochildren.iter().map(|n| (n.id(), n)).collect();
    let new_ids: BTreeSet<u32> = nchildren.iter().map(RenderedNode::id).collect();

    // 1. Remove departed children and track surviving order
    let mut current_order: Vec<u32> = Vec::with_capacity(ochildren.len());
    for old_child in ochildren {
        let oid = old_child.id();
        if new_ids.contains(&oid) {
            current_order.push(oid);
        } else {
            patches.push(Patch::RemoveNode { node_id: oid });
        }
    }

    // 2. Walk desired order: diff existing (moving if reordered), insert/append new
    for (target_idx, new_child) in nchildren.iter().enumerate() {
        let nid = new_child.id();
        if let Some(old_child) = old_map.get(&nid) {
            diff_node(old_child, new_child, patches);
            if let Some(cur_pos) = current_order.iter().position(|&id| id == nid) {
                if cur_pos != target_idx {
                    current_order.remove(cur_pos);
                    let clamped = target_idx.min(current_order.len());
                    current_order.insert(clamped, nid);
                    patches.push(Patch::MoveChild {
                        parent_id,
                        node_id: nid,
                        to_index: target_idx,
                    });
                }
            }
        } else if target_idx >= current_order.len() {
            current_order.push(nid);
            patches.push(Patch::AppendChild {
                parent_id,
                node: new_child.clone(),
            });
        } else {
            current_order.insert(target_idx, nid);
            patches.push(Patch::InsertChild {
                parent_id,
                index: target_idx,
                node: new_child.clone(),
            });
        }
    }
}
