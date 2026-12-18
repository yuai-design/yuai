#[cfg(feature = "compiler")]
pub(crate) mod inspection;
use crate::ir::*;
use crate::protocol::*;
use crate::signing::{self, VerifyError};
use crate::value::{CommandState, QueryState, SignalRef, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Reactive dependency key tracked per component instance for signal-driven selective re-rendering.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SignalKey {
    LocalState(String, String),
    StoreSignal(String, String),
    Command(u32),
    Demand(String),
    StreamView(String),
    Route,
    Target,
}

/// Instrumentation counters proving signal-driven selective re-rendering and zero-change skipping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderStats {
    pub total_reconciles: usize,
    pub skipped_reconciles: usize,
    pub executed_component_renders: usize,
    pub skipped_component_renders: usize,
}

/// Per-component-instance memoization & reactive dependency cache (ephemeral, rebuilt on restore).
#[derive(Debug, Clone)]
struct ComponentCache {
    parent_path: Option<String>,
    last_props: BTreeMap<String, Value>,
    last_style_classes: Vec<String>,
    last_style_props: BTreeMap<String, String>,
    last_parent_locals: Option<BTreeMap<String, Value>>,
    deps: BTreeSet<SignalKey>,
    rendered: Vec<RenderedNode>,
    demands: BTreeMap<String, ActiveDemand>,
    listeners: BTreeMap<String, ActiveListener>,
    handlers: Vec<((u32, String), BoundHandler)>,
    host_handlers: Vec<(String, BoundHandler)>,
    stream_consumers: Vec<(String, StreamConsumer)>,
    descendant_instances: BTreeSet<String>,
}

/// Collectors passed down through a single component instance render so its cache is self-contained.
#[derive(Default)]
struct RenderCollectors {
    demands: BTreeMap<String, ActiveDemand>,
    listeners: BTreeMap<String, ActiveListener>,
    handlers: Vec<((u32, String), BoundHandler)>,
    host_handlers: Vec<(String, BoundHandler)>,
    stream_consumers: Vec<(String, StreamConsumer)>,
    descendants: BTreeSet<String>,
}

impl RenderCollectors {
    fn extend_from(&mut self, other: RenderCollectors) {
        self.demands.extend(other.demands);
        self.listeners.extend(other.listeners);
        self.handlers.extend(other.handlers);
        self.host_handlers.extend(other.host_handlers);
        self.stream_consumers.extend(other.stream_consumers);
        self.descendants.extend(other.descendants);
    }
}

/// Portable, deterministic Yuai Bytecode VM with:
/// - Fine-grained signal-driven selective re-rendering & zero-change dispatch skipping
/// - Automatic unmount garbage collection for `instance_state`, `node_ids`, `stream_views`, and `command_states`
/// - First-class serializable `Signal`s (local, derived, store, command, query/stream)
/// - Shared `store`s, `theme` tokens, `Route.go` navigation, typed widgets, named slots, and HMAC-SHA256 snapshots.
pub struct Vm {
    pub bundle: Bundle,
    pub route: Route,
    pub target: Target,
    /// Per-instance component state keyed by hierarchical instance path.
    pub instance_state: BTreeMap<String, BTreeMap<String, Value>>,
    /// Shared reactive `store` state keyed by store name.
    pub store_state: BTreeMap<String, BTreeMap<String, Value>>,
    pub source_cache: BTreeMap<String, QueryState>,
    /// Per-call-site accumulated stream views (`.window`, `.collect`, `.keyed`, `.fold`).
    pub stream_views: BTreeMap<String, QueryState>,
    /// Per-invocation command lifecycle keyed by unique `command_id`.
    pub command_states: BTreeMap<u32, CommandState>,
    pub active_demands: BTreeMap<String, ActiveDemand>,
    pub active_listeners: BTreeMap<String, ActiveListener>,
    /// Stable identity-based node ID table persisted across renders and snapshots.
    pub node_ids: BTreeMap<String, u32>,
    pub next_node_id: u32,
    pub rendered: Vec<RenderedNode>,
    pub next_command_id: u32,
    /// Public reactive rendering statistics (for telemetry & tests).
    pub stats: RenderStats,
    /// Ephemeral handler registries rebuilt during render.
    handlers: BTreeMap<(u32, String), BoundHandler>,
    host_handlers: BTreeMap<String, BoundHandler>,
    /// Active stream consumers keyed by raw `demand_id`.
    stream_consumers: BTreeMap<String, Vec<StreamConsumer>>,
    /// Tracks in-flight commands so `CommandResult` triggers `ok`/`err` handlers & `invalidates`.
    pending_commands: BTreeMap<u32, PendingCommand>,
    /// Manual query refresh requests triggered via `signal.refresh()` in event handlers.
    pending_refreshes: Vec<DemandOp>,
    /// Per-render memoization cache for lazily evaluated derived signals (`signal x => ...`).
    derived_eval_cache: BTreeMap<(String, String), Value>,
    derived_eval_stack: Vec<(String, String)>,
    /// Monotonic refresh epochs per `demand_id` to drop stale out-of-order `DataResult`s.
    demand_epochs: BTreeMap<String, u64>,
    /// Execution safety budgets (configurable for sandboxing untrusted bundles).
    pub max_steps: usize,
    pub max_call_depth: usize,
    steps_used: usize,
    call_depth: usize,
    /// Signal-driven selective re-render state.
    component_cache: BTreeMap<String, ComponentCache>,
    dirty_signals: BTreeSet<SignalKey>,
    dep_stack: Vec<BTreeSet<SignalKey>>,
    has_rendered: bool,
    #[cfg(feature = "compiler")]
    inspection: Option<Box<inspection::Inspection>>,
}

#[derive(Debug, Clone)]
struct BoundHandler {
    instance_path: String,
    comp_name: String,
    params: Vec<String>,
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
        let mut vm = Self::new_unrendered(bundle, route, target);
        let batch = vm.reconcile(Vec::new(), Vec::new(), Vec::new());
        (vm, batch)
    }

    fn new_unrendered(bundle: Bundle, route: Route, target: Target) -> Self {
        Self {
            bundle,
            route,
            target,
            instance_state: BTreeMap::new(),
            store_state: BTreeMap::new(),
            source_cache: BTreeMap::new(),
            stream_views: BTreeMap::new(),
            command_states: BTreeMap::new(),
            active_demands: BTreeMap::new(),
            active_listeners: BTreeMap::new(),
            node_ids: BTreeMap::new(),
            next_node_id: 1,
            rendered: Vec::new(),
            next_command_id: 1,
            stats: RenderStats::default(),
            handlers: BTreeMap::new(),
            host_handlers: BTreeMap::new(),
            stream_consumers: BTreeMap::new(),
            pending_commands: BTreeMap::new(),
            pending_refreshes: Vec::new(),
            derived_eval_cache: BTreeMap::new(),
            derived_eval_stack: Vec::new(),
            demand_epochs: BTreeMap::new(),
            max_steps: 500_000,
            max_call_depth: 32,
            steps_used: 0,
            call_depth: 0,
            component_cache: BTreeMap::new(),
            dirty_signals: BTreeSet::new(),
            dep_stack: Vec::new(),
            has_rendered: false,
            #[cfg(feature = "compiler")]
            inspection: None,
        }
    }

    /// Core ABI 2: Restore a VM from an immutable bundle and a serialized snapshot (.ysnap).
    pub fn restore(bundle: Bundle, snapshot_bytes: &[u8]) -> Result<Self, postcard::Error> {
        let snap = Snapshot::from_bytes(snapshot_bytes)?;
        let mut vm = Self {
            bundle,
            route: snap.route,
            target: snap.target,
            instance_state: snap.instance_state,
            store_state: snap.store_state,
            source_cache: snap.source_cache,
            stream_views: snap.stream_views,
            command_states: snap.command_states,
            active_demands: snap.active_demands,
            active_listeners: snap.active_listeners,
            node_ids: snap.node_ids,
            next_node_id: snap.next_node_id.max(1),
            rendered: snap.rendered,
            next_command_id: snap.next_command_id,
            stats: RenderStats::default(),
            handlers: BTreeMap::new(),
            host_handlers: BTreeMap::new(),
            stream_consumers: BTreeMap::new(),
            pending_commands: BTreeMap::new(),
            pending_refreshes: Vec::new(),
            derived_eval_cache: BTreeMap::new(),
            derived_eval_stack: Vec::new(),
            demand_epochs: BTreeMap::new(),
            max_steps: 500_000,
            max_call_depth: 32,
            steps_used: 0,
            call_depth: 0,
            component_cache: BTreeMap::new(),
            dirty_signals: BTreeSet::new(),
            dep_stack: Vec::new(),
            has_rendered: false,
            #[cfg(feature = "compiler")]
            inspection: None,
        };
        // Rebuild ephemeral handlers, stream consumers, and component dependency caches
        let mut collectors = RenderCollectors::default();
        let dirty = BTreeSet::new();
        let _ = vm.render_entry(&mut collectors, &dirty);
        vm.install_collectors(&collectors);
        vm.has_rendered = true;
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

    /// Inspect currently pending `(command_id, source, command)` tuples (used by `yuai test`).
    pub fn pending_command_list(&self) -> Vec<(u32, String, String)> {
        self.pending_commands
            .iter()
            .map(|(&id, p)| (id, p.source.clone(), p.command.clone()))
            .collect()
    }

    fn record_dep(&mut self, key: SignalKey) {
        if let Some(top) = self.dep_stack.last_mut() {
            top.insert(key);
        }
    }

    fn mark_dirty(&mut self, key: SignalKey) {
        self.dirty_signals.insert(key);
    }

    /// Force a full re-render against the current bundle (e.g. after state-preserving hot reload),
    /// clearing cached subtrees and reconciling patches/demands/listeners.
    pub fn force_rerender(&mut self) -> OutputBatch {
        self.component_cache.clear();
        self.dirty_signals.clear();
        self.has_rendered = false;
        self.reconcile(Vec::new(), Vec::new(), Vec::new())
    }

    /// Core ABI 3: Dispatch an external InputEvent and produce UI patches, demand diffs,
    /// listener diffs, commands, and route navigation ops.
    /// Automatically skips re-rendering when no tracked signal actually changed!
    pub fn dispatch(&mut self, input: InputEvent) -> OutputBatch {
        let mut commands = Vec::new();
        let mut refreshes = Vec::new();
        let mut routes = Vec::new();
        self.dirty_signals.clear();

        match input {
            InputEvent::UserEvent {
                node_id,
                event,
                payload,
            } => {
                if let Some(bound) = self.handlers.get(&(node_id, event)).cloned() {
                    self.run_bound_handler(&bound, payload, &mut commands, &mut routes);
                }
            }
            InputEvent::HostEvent {
                listener_id,
                payload,
            } => {
                if let Some(bound) = self.host_handlers.get(&listener_id).cloned() {
                    self.run_bound_handler(&bound, payload, &mut commands, &mut routes);
                }
            }
            InputEvent::DataResult {
                demand_id,
                ok,
                value,
            } => {
                self.apply_data_result(demand_id, ok, value);
            }
            InputEvent::DataResultSeq {
                demand_id,
                ok,
                value,
                seq,
            } => {
                let current_epoch = self.demand_epochs.get(&demand_id).copied().unwrap_or(0);
                if seq >= current_epoch {
                    self.apply_data_result(demand_id, ok, value);
                }
            }
            InputEvent::StreamDelta {
                demand_id,
                op,
                value,
            } => {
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
                let next_q = QueryState::Ready(next_raw);
                if self.source_cache.get(&demand_id) != Some(&next_q) {
                    self.source_cache.insert(demand_id.clone(), next_q);
                    self.mark_dirty(SignalKey::Demand(demand_id.clone()));
                }
                self.apply_stream_update(&demand_id, op, &value);
            }
            InputEvent::CommandResult {
                command_id,
                ok,
                value,
            } => {
                if let Some(pending) = self.pending_commands.remove(&command_id) {
                    if ok {
                        self.command_states
                            .insert(command_id, CommandState::Succeeded(value.clone()));
                        self.mark_dirty(SignalKey::Command(command_id));
                        if let Some(ok_chunk) = &pending.ok_chunk {
                            let mut locals = pending.locals.clone();
                            if let Some(v) = &pending.ok_var {
                                locals.insert(v.clone(), value.clone());
                            }
                            let _ = self.eval_chunk(
                                &pending.instance_path,
                                &pending.comp_name,
                                None,
                                ok_chunk,
                                &locals,
                                &pending.parent_events,
                                &mut commands,
                                &mut routes,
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

                        let active_snapshot: Vec<(String, ActiveDemand)> = self
                            .active_demands
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        for (demand_id, active) in active_snapshot {
                            if active.source == pending.source && invalidates.contains(&active.query)
                            {
                                if let Some(QueryState::Ready(old_val)) =
                                    self.source_cache.get(&demand_id).cloned()
                                {
                                    self.source_cache
                                        .insert(demand_id.clone(), QueryState::Stale(old_val));
                                    self.mark_dirty(SignalKey::Demand(demand_id.clone()));
                                }
                                if let Some(consumers) = self.stream_consumers.get(&demand_id).cloned()
                                {
                                    for c in consumers {
                                        if let Some(QueryState::Ready(old_val)) =
                                            self.stream_views.get(&c.view_key).cloned()
                                        {
                                            self.stream_views.insert(
                                                c.view_key.clone(),
                                                QueryState::Stale(old_val),
                                            );
                                            self.mark_dirty(SignalKey::StreamView(c.view_key));
                                        }
                                    }
                                }
                                let next_seq = {
                                    let e = self.demand_epochs.entry(demand_id.clone()).or_insert(0);
                                    *e += 1;
                                    *e
                                };
                                refreshes.push(DemandOp::Refresh {
                                    demand_id,
                                    source: active.source,
                                    query: active.query,
                                    args: active.args,
                                    seq: Some(next_seq),
                                });
                            }
                        }
                    } else {
                        self.command_states
                            .insert(command_id, CommandState::Failed(value.clone()));
                        self.mark_dirty(SignalKey::Command(command_id));
                        if let Some(err_chunk) = &pending.err_chunk {
                            let mut locals = pending.locals.clone();
                            if let Some(v) = &pending.err_var {
                                locals.insert(v.clone(), value);
                            }
                            let _ = self.eval_chunk(
                                &pending.instance_path,
                                &pending.comp_name,
                                None,
                                err_chunk,
                                &locals,
                                &pending.parent_events,
                                &mut commands,
                                &mut routes,
                            );
                        }
                    }
                }
            }
            InputEvent::RouteChanged { route } => {
                if self.route != route {
                    self.route = route;
                    self.mark_dirty(SignalKey::Route);
                }
            }
            InputEvent::TargetChanged { target } => {
                if self.target != target {
                    self.target = target;
                    self.mark_dirty(SignalKey::Target);
                }
            }
        }

        refreshes.append(&mut self.pending_refreshes);
        self.reconcile(commands, refreshes, routes)
    }

    fn run_bound_handler(
        &mut self,
        bound: &BoundHandler,
        payload: Value,
        commands: &mut Vec<CommandInvoke>,
        routes: &mut Vec<RouteOp>,
    ) {
        let mut locals = bound.locals.clone();
        if bound.params.len() == 1 {
            locals.insert(bound.params[0].clone(), payload);
        } else if bound.params.len() > 1 {
            if let Value::List(items) = payload {
                for (i, pname) in bound.params.iter().enumerate() {
                    locals.insert(
                        pname.clone(),
                        items.get(i).cloned().unwrap_or(Value::Null),
                    );
                }
            } else {
                locals.insert(bound.params[0].clone(), payload);
                for pname in bound.params.iter().skip(1) {
                    locals.insert(pname.clone(), Value::Null);
                }
            }
        }
        let _ = self.eval_chunk(
            &bound.instance_path,
            &bound.comp_name,
            None,
            &bound.chunk,
            &locals,
            &bound.parent_events,
            commands,
            routes,
        );
    }

    fn apply_stream_update(&mut self, demand_id: &str, op: StreamDeliveryOp, incoming: &Value) {
        let Some(consumers) = self.stream_consumers.get(demand_id).cloned() else {
            return;
        };
        let empty_events = BTreeMap::new();
        let mut dummy_cmds = Vec::new();
        let mut dummy_routes = Vec::new();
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
                                None,
                                init,
                                &c.locals,
                                &empty_events,
                                &mut dummy_cmds,
                                &mut dummy_routes,
                            ),
                        };
                        let mut fold_locals = c.locals.clone();
                        fold_locals.insert(acc_var.clone(), prev);
                        fold_locals.insert(item_var.clone(), incoming.clone());
                        self.eval_chunk(
                            &c.instance_path,
                            &c.comp_name,
                            None,
                            reducer,
                            &fold_locals,
                            &empty_events,
                            &mut dummy_cmds,
                            &mut dummy_routes,
                        )
                    }
                });
            }
            if let Some(val) = acc {
                let next_q = QueryState::Ready(val);
                if self.stream_views.get(&c.view_key) != Some(&next_q) {
                    self.stream_views.insert(c.view_key.clone(), next_q);
                    self.mark_dirty(SignalKey::StreamView(c.view_key));
                }
            }
        }
    }

    /// Core ABI 4: Serialize the entire VM state into a compact binary snapshot (.ysnap).
    pub fn snapshot(&self) -> Result<Vec<u8>, postcard::Error> {
        let snap = Snapshot {
            route: self.route.clone(),
            target: self.target.clone(),
            instance_state: self.instance_state.clone(),
            store_state: self.store_state.clone(),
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
        let mut dummy_routes = Vec::new();
        let empty_events = BTreeMap::new();
        for s in &comp.states {
            let val = s
                .default
                .as_ref()
                .map(|c| {
                    self.eval_chunk(
                        instance_path,
                        &comp.name,
                        None,
                        c,
                        locals,
                        &empty_events,
                        &mut dummy_cmds,
                        &mut dummy_routes,
                    )
                })
                .unwrap_or(Value::Null);
            map.insert(s.name.clone(), val);
        }
        self.instance_state.insert(instance_path.to_string(), map);
    }

    fn ensure_store_state(&mut self, store_name: &str) {
        if self.store_state.contains_key(store_name) {
            return;
        }
        let Some(store_def) = self.bundle.get_store(store_name).cloned() else {
            return;
        };
        let mut map = BTreeMap::new();
        let mut dummy_cmds = Vec::new();
        let mut dummy_routes = Vec::new();
        let empty_locals = BTreeMap::new();
        let empty_events = BTreeMap::new();
        for sig in &store_def.signals {
            let val = sig
                .default
                .as_ref()
                .map(|c| {
                    self.eval_chunk(
                        "root",
                        "",
                        Some(store_name),
                        c,
                        &empty_locals,
                        &empty_events,
                        &mut dummy_cmds,
                        &mut dummy_routes,
                    )
                })
                .unwrap_or(Value::Null);
            map.insert(sig.name.clone(), val);
        }
        self.store_state.insert(store_name.to_string(), map);
    }

    fn install_collectors(&mut self, collectors: &RenderCollectors) {
        self.handlers.clear();
        for (k, v) in &collectors.handlers {
            self.handlers.insert(k.clone(), v.clone());
        }
        self.host_handlers.clear();
        for (k, v) in &collectors.host_handlers {
            self.host_handlers.insert(k.clone(), v.clone());
        }
        self.stream_consumers.clear();
        for (did, sc) in &collectors.stream_consumers {
            self.stream_consumers
                .entry(did.clone())
                .or_default()
                .push(sc.clone());
        }
    }

    /// Compute the exact set of component instances whose tracked `SignalKey`s changed,
    /// propagating dirty flags up to `"root"` so selective rendering only walks affected branches.
    fn compute_dirty_instances(&self) -> BTreeSet<String> {
        let mut dirty = BTreeSet::new();
        for (inst_path, cache) in &self.component_cache {
            if cache.deps.iter().any(|k| self.dirty_signals.contains(k)) {
                let mut cur = Some(inst_path.clone());
                while let Some(p) = cur {
                    if !dirty.insert(p.clone()) {
                        break;
                    }
                    cur = self.component_cache.get(&p).and_then(|c| c.parent_path.clone());
                }
            }
        }
        dirty
    }

    fn reconcile(
        &mut self,
        commands: Vec<CommandInvoke>,
        mut extra_demands: Vec<DemandOp>,
        routes: Vec<RouteOp>,
    ) -> OutputBatch {
        // Fast path: if already rendered and ZERO tracked signals changed, skip rendering & diffing completely!
        if self.has_rendered && self.dirty_signals.is_empty() && extra_demands.is_empty() {
            self.stats.skipped_reconciles += 1;
            self.gc_command_states();
            return OutputBatch {
                patches: Vec::new(),
                demands: Vec::new(),
                commands,
                listeners: Vec::new(),
                routes,
            };
        }

        self.stats.total_reconciles += 1;
        let dirty_instances = if self.has_rendered {
            self.compute_dirty_instances()
        } else {
            BTreeSet::new()
        };

        // If signals changed that no mounted component depends on, skip tree walk!
        if self.has_rendered && dirty_instances.is_empty() && extra_demands.is_empty() {
            self.stats.skipped_reconciles += 1;
            self.gc_command_states();
            return OutputBatch {
                patches: Vec::new(),
                demands: Vec::new(),
                commands,
                listeners: Vec::new(),
                routes,
            };
        }

        self.steps_used = 0;
        self.derived_eval_cache.clear();
        self.derived_eval_stack.clear();
        let mut collectors = RenderCollectors::default();
        #[cfg(feature = "compiler")]
        if let Some(trace) = &mut self.inspection {
            trace.nodes.clear();
        }
        let new_tree = self.render_entry(&mut collectors, &dirty_instances);
        self.install_collectors(&collectors);
        self.has_rendered = true;

        let patches = diff_trees(&self.rendered, &new_tree);
        self.rendered = new_tree;

        let mut demand_ops = Vec::new();
        for (id, demand) in &collectors.demands {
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
        for (id, prev_demand) in &self.active_demands {
            if !collectors.demands.contains_key(id) {
                demand_ops.push(DemandOp::Unsubscribe {
                    demand_id: id.clone(),
                });
                if prev_demand.kind == DemandKind::Stream {
                    self.source_cache.remove(id);
                    if let Some(consumers) = self.stream_consumers.remove(id) {
                        for c in consumers {
                            self.stream_views.remove(&c.view_key);
                        }
                    }
                }
            }
        }
        demand_ops.append(&mut extra_demands);
        self.active_demands = collectors.demands;

        // Memory hygiene: prune unmounted component instances & cap inactive query cache entries.
        let live_instances = &collectors.descendants;
        self.instance_state.retain(|k, _| live_instances.contains(k));
        self.component_cache.retain(|k, _| live_instances.contains(k));
        if self.source_cache.len() > 256 {
            let active = &self.active_demands;
            self.source_cache.retain(|k, _| active.contains_key(k));
        }

        let mut listener_ops = Vec::new();
        for (id, listener) in &collectors.listeners {
            if !self.active_listeners.contains_key(id) {
                listener_ops.push(ListenerOp::Register {
                    listener_id: id.clone(),
                    kind: listener.kind.clone(),
                    spec: listener.spec.clone(),
                });
            }
        }
        for id in self.active_listeners.keys() {
            if !collectors.listeners.contains_key(id) {
                listener_ops.push(ListenerOp::Unregister {
                    listener_id: id.clone(),
                });
            }
        }
        self.active_listeners = collectors.listeners;

        // Unmount GC: keep instance_state, component_cache, node_ids, stream_views, and command_states strictly bounded!
        self.gc_unmounted(&collectors.descendants);
        self.gc_command_states();

        OutputBatch {
            patches,
            demands: demand_ops,
            commands,
            listeners: listener_ops,
            routes,
        }
    }

    fn gc_unmounted(&mut self, visited_instances: &BTreeSet<String>) {
        #[cfg(feature = "compiler")]
        if let Some(trace) = &mut self.inspection {
            trace.cache.retain(|path, _| visited_instances.contains(path));
        }
        self.instance_state
            .retain(|k, _| visited_instances.contains(k));
        self.component_cache
            .retain(|k, _| visited_instances.contains(k));

        let mut live_node_ids = BTreeSet::new();
        collect_rendered_node_ids(&self.rendered, &mut live_node_ids);
        self.node_ids.retain(|_, id| live_node_ids.contains(id));

        let active_view_keys: BTreeSet<&str> = self
            .stream_consumers
            .values()
            .flat_map(|v| v.iter().map(|c| c.view_key.as_str()))
            .collect();
        self.stream_views
            .retain(|k, _| active_view_keys.contains(k.as_str()));
    }

    /// Prune completed `command_states` entries no longer pending or referenced by any component or store state.
    fn gc_command_states(&mut self) {
        let mut live: BTreeSet<u32> = self.pending_commands.keys().copied().collect();
        for inst_map in self.instance_state.values() {
            for val in inst_map.values() {
                collect_referenced_command_ids(val, &mut live);
            }
        }
        for store_map in self.store_state.values() {
            for val in store_map.values() {
                collect_referenced_command_ids(val, &mut live);
            }
        }
        self.command_states.retain(|id, _| live.contains(id));
    }

    fn render_entry(
        &mut self,
        collectors: &mut RenderCollectors,
        dirty_instances: &BTreeSet<String>,
    ) -> Vec<RenderedNode> {
        let entry_name = self.bundle.entry.clone();
        if let Some(comp) = self.bundle.get_component(&entry_name).cloned() {
            let props = BTreeMap::new();
            let parent_events = BTreeMap::new();
            self.render_component_instance(
                &comp,
                "root",
                None,
                props,
                Vec::new(),
                BTreeMap::new(),
                parent_events,
                None,
                None,
                collectors,
                dirty_instances,
            )
        } else {
            Vec::new()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_component_instance(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        parent_path: Option<&str>,
        props: BTreeMap<String, Value>,
        forwarded_style_classes: Vec<String>,
        forwarded_style_props: BTreeMap<String, String>,
        parent_events: BTreeMap<String, Box<BoundHandler>>,
        parent_locals_if_events: Option<BTreeMap<String, Value>>,
        slot: Option<&SlotContext>,
        out_collectors: &mut RenderCollectors,
        dirty_instances: &BTreeSet<String>,
    ) -> Vec<RenderedNode> {
        let has_slots = slot.map(|s| !s.default_nodes.is_empty() || !s.named_nodes.is_empty()).unwrap_or(false)
            || component_contains_slot(&comp.render);

        // Signal-driven selective re-render cache check!
        if self.has_rendered && !dirty_instances.contains(instance_path) && !has_slots {
            if let Some(cached) = self.component_cache.get(instance_path).cloned() {
                if cached.last_props == props
                    && cached.last_style_classes == forwarded_style_classes
                    && cached.last_style_props == forwarded_style_props
                    && cached.last_parent_locals == parent_locals_if_events
                {
                    self.stats.skipped_component_renders += 1;
                    out_collectors.demands.extend(cached.demands);
                    out_collectors.listeners.extend(cached.listeners);
                    out_collectors.handlers.extend(cached.handlers);
                    out_collectors.host_handlers.extend(cached.host_handlers);
                    out_collectors.stream_consumers.extend(cached.stream_consumers);
                    out_collectors.descendants.insert(instance_path.to_string());
                    out_collectors
                        .descendants
                        .extend(cached.descendant_instances);
                    #[cfg(feature = "compiler")]
                    if let Some(trace) = &mut self.inspection {
                        trace.nodes.extend_from_slice(&trace.cache[instance_path]);
                    }
                    return cached.rendered;
                }
            }
        }

        #[cfg(feature = "compiler")]
        let start = self.inspection.as_ref().map(|i| i.nodes.len());
        self.stats.executed_component_renders += 1;
        let mut sub_collectors = RenderCollectors::default();
        sub_collectors.descendants.insert(instance_path.to_string());

        self.dep_stack.push(BTreeSet::new());
        let locals = props.clone();
        self.ensure_instance_state(comp, instance_path, &locals);
        let mut rendered = self.render_nodes(
            comp,
            instance_path,
            instance_path,
            &comp.render,
            &locals,
            &parent_events,
            slot,
            &mut sub_collectors,
            dirty_instances,
        );
        let deps = self.dep_stack.pop().unwrap_or_default();

        // Apply any styles forwarded via `<MyCard::wide>` to top-level rendered element(s)
        if !forwarded_style_classes.is_empty() || !forwarded_style_props.is_empty() {
            for node in &mut rendered {
                if let RenderedNode::Element {
                    style_id,
                    extra_style_ids,
                    style_props,
                    ..
                } = node
                {
                    for cls in &forwarded_style_classes {
                        if style_id.is_none() {
                            *style_id = Some(cls.clone());
                        } else {
                            extra_style_ids.push(cls.clone());
                        }
                    }
                    for (k, v) in &forwarded_style_props {
                        style_props.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        #[cfg(feature = "compiler")]
        if let (Some(trace), Some(start)) = (&mut self.inspection, start) {
            trace.cache.insert(instance_path.to_owned(), trace.nodes[start..].to_vec());
        }
        self.component_cache.insert(
            instance_path.to_string(),
            ComponentCache {
                parent_path: parent_path.map(str::to_string),
                last_props: props,
                last_style_classes: forwarded_style_classes,
                last_style_props: forwarded_style_props,
                last_parent_locals: parent_locals_if_events,
                deps,
                rendered: rendered.clone(),
                demands: sub_collectors.demands.clone(),
                listeners: sub_collectors.listeners.clone(),
                handlers: sub_collectors.handlers.clone(),
                host_handlers: sub_collectors.host_handlers.clone(),
                stream_consumers: sub_collectors.stream_consumers.clone(),
                descendant_instances: sub_collectors.descendants.clone(),
            },
        );
        out_collectors.extend_from(sub_collectors);
        rendered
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
        collectors: &mut RenderCollectors,
        dirty_instances: &BTreeSet<String>,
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
                collectors,
                dirty_instances,
                &mut out,
            );
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_style_refs(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        style_ref: &Option<StyleRef>,
        extra_styles: &[StyleRef],
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        collectors: &mut RenderCollectors,
        node_path: &str,
    ) -> (Vec<String>, BTreeMap<String, String>) {
        let mut dummy_cmds = Vec::new();
        let mut dummy_routes = Vec::new();
        let mut classes = Vec::new();
        let mut style_props = BTreeMap::new();

        for sref in style_ref.iter().chain(extra_styles.iter()) {
            if let Some(sdef) = self.bundle.resolve_style(comp, &sref.name).cloned() {
                classes.push(sdef.class_name.clone());
                let style_slug = css_var_slug(&sdef.name);
                let mut style_locals = locals.clone();
                for (i, param) in sdef.params.iter().enumerate() {
                    let arg_val = sref
                        .args
                        .get(i)
                        .map(|c| {
                            self.eval_chunk_with_collectors(
                                instance_path,
                                &comp.name,
                                None,
                                c,
                                locals,
                                parent_events,
                                &mut dummy_cmds,
                                &mut dummy_routes,
                                Some(collectors),
                                node_path,
                            )
                        })
                        .or_else(|| param.default.clone())
                        .unwrap_or(Value::Null);
                    style_locals.insert(param.name.clone(), arg_val);
                }
                for prop in &sdef.props {
                    if let StyleValue::Dynamic(chunk) = &prop.value {
                        let v = self.eval_chunk_with_collectors(
                            instance_path,
                            &comp.name,
                            None,
                            chunk,
                            &style_locals,
                            parent_events,
                            &mut dummy_cmds,
                            &mut dummy_routes,
                            Some(collectors),
                            node_path,
                        );
                        style_props.insert(
                            format!("{}--{}", style_slug, css_var_slug(&prop.name)),
                            v.to_display_string(),
                        );
                    }
                }
                if !sdef.rules.is_empty() {
                    self.record_dep(SignalKey::Target);
                    let named_targets = self.bundle.targets.clone();
                    let is_web = self.target.port == "web";
                    for (rule_idx, rule) in sdef.rules.iter().enumerate() {
                        let is_web_media = is_web
                            && matches!(
                                crate::html::lower_web_media(
                                    &rule.predicate,
                                    &named_targets,
                                    &self.bundle.ports
                                ),
                                crate::html::WebMedia::Media(_)
                            );
                        let matched = self.target.matches(&rule.predicate, &named_targets);
                        for prop in &rule.props {
                            if is_web_media {
                                if let StyleValue::Dynamic(chunk) = &prop.value {
                                    let val = self
                                        .eval_chunk_with_collectors(
                                            instance_path,
                                            &comp.name,
                                            None,
                                            chunk,
                                            &style_locals,
                                            parent_events,
                                            &mut dummy_cmds,
                                            &mut dummy_routes,
                                            Some(collectors),
                                            node_path,
                                        )
                                        .to_display_string();
                                    style_props.insert(
                                        format!(
                                            "{}--r{}--{}",
                                            style_slug,
                                            rule_idx,
                                            css_var_slug(&prop.name)
                                        ),
                                        val,
                                    );
                                }
                            } else if matched {
                                let val = match &prop.value {
                                    StyleValue::Static(s) => s.clone(),
                                    StyleValue::Dynamic(chunk) => self
                                        .eval_chunk_with_collectors(
                                            instance_path,
                                            &comp.name,
                                            None,
                                            chunk,
                                            &style_locals,
                                            parent_events,
                                            &mut dummy_cmds,
                                            &mut dummy_routes,
                                            Some(collectors),
                                            node_path,
                                        )
                                        .to_display_string(),
                                };
                                style_props.insert(
                                    format!("{}--{}", style_slug, css_var_slug(&prop.name)),
                                    val,
                                );
                            }
                        }
                    }
                }
                for srule in &sdef.state_rules {
                    let state_slug = format!("{}--{}", style_slug, css_var_slug(&srule.state));
                    for prop in &srule.props {
                        if let StyleValue::Dynamic(chunk) = &prop.value {
                            let val = self
                                .eval_chunk_with_collectors(
                                    instance_path,
                                    &comp.name,
                                    None,
                                    chunk,
                                    &style_locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                    &mut dummy_routes,
                                    Some(collectors),
                                    node_path,
                                )
                                .to_display_string();
                            style_props.insert(
                                format!("{}--{}", state_slug, css_var_slug(&prop.name)),
                                val,
                            );
                        }
                    }
                }
            }
        }
        (classes, style_props)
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
        collectors: &mut RenderCollectors,
        dirty_instances: &BTreeSet<String>,
        out: &mut Vec<RenderedNode>,
    ) {
        let mut dummy_cmds = Vec::new();
        let mut dummy_routes = Vec::new();
        #[cfg(feature = "compiler")]
        let start = self.inspection.as_ref().map_or(0, |i| i.nodes.len());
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
                let val = self.eval_chunk_with_collectors(
                    instance_path,
                    &comp.name,
                    None,
                    chunk,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                    &mut dummy_routes,
                    Some(collectors),
                    node_path,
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
                let (classes, style_props) = self.eval_style_refs(
                    comp,
                    instance_path,
                    style_ref,
                    extra_styles,
                    locals,
                    parent_events,
                    collectors,
                    node_path,
                );
                let mut classes_iter = classes.into_iter();
                let style_id = classes_iter.next();
                let extra_style_ids: Vec<String> = classes_iter.collect();

                for attr in attrs {
                    let attr_site = format!("{}/attr:{}", node_path, attr.name);
                    let val = self.eval_chunk_with_collectors(
                        instance_path,
                        &comp.name,
                        None,
                        &attr.value,
                        locals,
                        parent_events,
                        &mut dummy_cmds,
                        &mut dummy_routes,
                        Some(collectors),
                        &attr_site,
                    );
                    if !matches!(val, Value::Null) {
                        rendered_attrs.insert(attr.name.clone(), val.to_display_string());
                        rendered_props.insert(attr.name.clone(), val);
                    }
                }

                let mut event_names = Vec::new();
                for ev in events {
                    event_names.push(ev.event.clone());
                    collectors.handlers.push((
                        (id, ev.event.clone()),
                        BoundHandler {
                            instance_path: instance_path.to_string(),
                            comp_name: comp.name.clone(),
                            params: ev.params.clone(),
                            locals: locals.clone(),
                            parent_events: parent_events.clone(),
                            chunk: ev.handler.clone(),
                        },
                    ));
                }

                let resolved_tag = self.normalize_tag_for_active_port(tag);

                let rendered_children = self.render_nodes(
                    comp,
                    instance_path,
                    node_path,
                    children,
                    locals,
                    parent_events,
                    slot,
                    collectors,
                    dirty_instances,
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
            UiNode::WhenValue { expr, arms } => {
                let val = self.eval_chunk_with_collectors(
                    instance_path,
                    &comp.name,
                    None,
                    expr,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                    &mut dummy_routes,
                    Some(collectors),
                    node_path,
                );
                let has_idle_arm = arms.iter().any(|(pat, _)| {
                    matches!(pat, ValuePattern::Variant { name, .. } if name == "Idle")
                });
                let has_stale_arm = arms.iter().any(|(pat, _)| {
                    matches!(pat, ValuePattern::Variant { name, .. } if name == "Stale")
                });

                let signal_discriminant: Option<(&str, Option<Value>)> = match &val {
                    Value::Signal(SignalRef::CommandIdle)
                    | Value::Signal(SignalRef::BoundCommand { last_id: None, .. }) => {
                        Some(("Idle", None))
                    }
                    Value::Signal(SignalRef::Command(cmd_id))
                    | Value::Signal(SignalRef::BoundCommand {
                        last_id: Some(cmd_id),
                        ..
                    }) => {
                        self.record_dep(SignalKey::Command(*cmd_id));
                        match self
                            .command_states
                            .get(cmd_id)
                            .cloned()
                            .unwrap_or(CommandState::Idle)
                        {
                            CommandState::Idle => Some(("Idle", None)),
                            CommandState::Running => Some(("Running", None)),
                            CommandState::Succeeded(v) => Some(("Succeeded", Some(v))),
                            CommandState::Failed(e) => Some(("Failed", Some(e))),
                        }
                    }
                    Value::Signal(SignalRef::Demand {
                        demand_id,
                        view_key,
                    }) => {
                        let qstate = if let Some(vk) = view_key {
                            self.record_dep(SignalKey::StreamView(vk.clone()));
                            self.stream_views
                                .get(vk)
                                .cloned()
                                .unwrap_or(QueryState::Pending)
                        } else {
                            self.record_dep(SignalKey::Demand(demand_id.clone()));
                            self.source_cache
                                .get(demand_id)
                                .cloned()
                                .unwrap_or(QueryState::Pending)
                        };
                        match qstate {
                            QueryState::Pending => Some(("Pending", None)),
                            QueryState::Ready(v) => Some(("Ready", Some(v))),
                            QueryState::Stale(v) => {
                                if has_stale_arm {
                                    Some(("Stale", Some(v)))
                                } else {
                                    Some(("Ready", Some(v)))
                                }
                            }
                            QueryState::Failed(e) => Some(("Failed", Some(e))),
                        }
                    }
                    Value::Null if has_idle_arm => Some(("Idle", None)),
                    _ => None,
                };

                for (arm_idx, (pat, body)) in arms.iter().enumerate() {
                    let mut sub_locals = locals.clone();
                    let matched = if let Some((variant_name, payload)) = &signal_discriminant {
                        match pat {
                            ValuePattern::Wildcard => true,
                            ValuePattern::Variant { name, binding } if name == variant_name => {
                                if let (Some(var), Some(p)) = (binding, payload) {
                                    sub_locals.insert(var.clone(), p.clone());
                                }
                                true
                            }
                            _ => false,
                        }
                    } else {
                        match pat {
                            ValuePattern::Wildcard => true,
                            ValuePattern::Literal(lit) => &val == lit,
                            ValuePattern::Variant { name, binding } => match &val {
                                Value::Map(m)
                                    if matches!(
                                        m.get("variant"),
                                        Some(Value::String(v)) if v == name
                                    ) =>
                                {
                                    if let Some(var) = binding {
                                        let payload =
                                            m.get("value").cloned().unwrap_or_else(|| val.clone());
                                        sub_locals.insert(var.clone(), payload);
                                    }
                                    true
                                }
                                _ if val.to_display_string() == *name => {
                                    if let Some(var) = binding {
                                        sub_locals.insert(var.clone(), val.clone());
                                    }
                                    true
                                }
                                _ => false,
                            },
                        }
                    };
                    if matched {
                        let p = format!("{}/wv#{}", node_path, arm_idx);
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            &p,
                            body,
                            &sub_locals,
                            parent_events,
                            slot,
                            collectors,
                            dirty_instances,
                        );
                        out.append(&mut rendered);
                        break;
                    }
                }
            }
            UiNode::WhenTarget { arms } => {
                self.record_dep(SignalKey::Target);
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
                            collectors,
                            dirty_instances,
                        );
                        out.append(&mut rendered);
                        break;
                    }
                }
            }
            UiNode::Let { name, value, body } => {
                let let_site = format!("{}/let:{}", node_path, name);
                let val = self.eval_chunk_with_collectors(
                    instance_path,
                    &comp.name,
                    None,
                    value,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                    &mut dummy_routes,
                    Some(collectors),
                    &let_site,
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
                    collectors,
                    dirty_instances,
                );
                out.append(&mut rendered);
            }
            UiNode::For {
                item_var,
                list_expr,
                key_expr,
                body,
            } => {
                let list_val = self.eval_chunk_with_collectors(
                    instance_path,
                    &comp.name,
                    None,
                    list_expr,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                    &mut dummy_routes,
                    Some(collectors),
                    node_path,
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
                                    None,
                                    k,
                                    &sub_locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                    &mut dummy_routes,
                                )
                                .to_display_string()
                            })
                            .unwrap_or_else(|| idx.to_string());
                        let child_node_path = format!("{}/k:{}", node_path, key_str);
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            &child_node_path,
                            body,
                            &sub_locals,
                            parent_events,
                            slot,
                            collectors,
                            dirty_instances,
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
                let cond_val = self.eval_chunk_with_collectors(
                    instance_path,
                    &comp.name,
                    None,
                    cond,
                    locals,
                    parent_events,
                    &mut dummy_cmds,
                    &mut dummy_routes,
                    Some(collectors),
                    node_path,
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
                    collectors,
                    dirty_instances,
                );
                out.append(&mut rendered);
            }
            UiNode::ComponentRef {
                name,
                style_ref,
                extra_styles,
                props,
                events,
                children,
            } => {
                if let Some(child_comp) = self.bundle.get_component(name).cloned() {
                    let child_path = format!("{}/{}#{}", node_path, name, sibling_idx);
                    let mut child_props = BTreeMap::new();
                    for prop_decl in &child_comp.properties {
                        if let Some(def) = &prop_decl.default {
                            let v = self.eval_chunk(
                                instance_path,
                                &comp.name,
                                None,
                                def,
                                locals,
                                parent_events,
                                &mut dummy_cmds,
                                &mut dummy_routes,
                            );
                            child_props.insert(prop_decl.name.clone(), v);
                        }
                    }
                    for (pname, pchunk) in props {
                        let prop_site = format!("{}/prop:{}", node_path, pname);
                        let v = self.eval_chunk_with_collectors(
                            instance_path,
                            &comp.name,
                            None,
                            pchunk,
                            locals,
                            parent_events,
                            &mut dummy_cmds,
                            &mut dummy_routes,
                            Some(collectors),
                            &prop_site,
                        );
                        child_props.insert(pname.clone(), v);
                    }

                    let (fwd_classes, fwd_style_props) = self.eval_style_refs(
                        comp,
                        instance_path,
                        style_ref,
                        extra_styles,
                        locals,
                        parent_events,
                        collectors,
                        node_path,
                    );

                    // Narrow callback capture: only capture parent `locals` actually referenced
                    // by this child's `on*` handlers, so unrelated parent signals (e.g. a 60Hz stream)
                    // never bust this child's selective re-render cache!
                    let mut child_parent_events = BTreeMap::new();
                    let mut all_captured_locals = BTreeMap::new();
                    for ev in events {
                        let mut referenced = BTreeSet::new();
                        collect_referenced_vars(&ev.handler, &mut referenced);
                        for p in &ev.params {
                            referenced.remove(p);
                        }
                        let mut narrowed_locals = BTreeMap::new();
                        for var in referenced {
                            if let Some(v) = locals.get(&var) {
                                narrowed_locals.insert(var.clone(), v.clone());
                                all_captured_locals.insert(var, v.clone());
                            }
                        }
                        child_parent_events.insert(
                            ev.event.clone(),
                            Box::new(BoundHandler {
                                instance_path: instance_path.to_string(),
                                comp_name: comp.name.clone(),
                                params: ev.params.clone(),
                                locals: narrowed_locals,
                                parent_events: parent_events.clone(),
                                chunk: ev.handler.clone(),
                            }),
                        );
                    }
                    let parent_locals_if_events = if all_captured_locals.is_empty() {
                        None
                    } else {
                        Some(all_captured_locals)
                    };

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
                    #[cfg(feature = "compiler")]
                    let boundary = self.inspection.as_mut().map(|trace| {
                        trace.component(&child_path, &child_props, &child_parent_events, name, &fwd_classes)
                    });
                    let mut rendered = self.render_component_instance(
                        &child_comp,
                        &child_path,
                        Some(instance_path),
                        child_props,
                        fwd_classes,
                        fwd_style_props,
                        child_parent_events,
                        parent_locals_if_events,
                        Some(&slot_ctx),
                        collectors,
                        dirty_instances,
                    );
                    #[cfg(feature = "compiler")]
                    if let (Some(trace), Some(boundary)) = (&mut self.inspection, boundary) {
                        trace.finish(start, boundary);
                    }
                    out.append(&mut rendered);
                } else if let Some(widget_def) = self.bundle.get_widget(name).cloned() {
                    self.record_dep(SignalKey::Target);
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
                            collectors,
                            dirty_instances,
                        );
                        out.append(&mut rendered);
                    } else {
                        let id = self.alloc_stable_id(node_path);
                        let mut rendered_attrs = BTreeMap::new();
                        let mut rendered_props = BTreeMap::new();
                        let (classes, style_props) = self.eval_style_refs(
                            comp,
                            instance_path,
                            style_ref,
                            extra_styles,
                            locals,
                            parent_events,
                            collectors,
                            node_path,
                        );
                        let mut classes_iter = classes.into_iter();
                        let style_id = classes_iter.next();
                        let extra_style_ids: Vec<String> = classes_iter.collect();

                        for prop_decl in &widget_def.properties {
                            if let Some(def) = &prop_decl.default {
                                let v = self.eval_chunk(
                                    instance_path,
                                    &comp.name,
                                    None,
                                    def,
                                    locals,
                                    parent_events,
                                    &mut dummy_cmds,
                                    &mut dummy_routes,
                                );
                                if !matches!(v, Value::Null) {
                                    rendered_attrs.insert(prop_decl.name.clone(), v.to_display_string());
                                    rendered_props.insert(prop_decl.name.clone(), v);
                                }
                            }
                        }
                        for (pname, pchunk) in props {
                            let prop_site = format!("{}/wprop:{}", node_path, pname);
                            let v = self.eval_chunk_with_collectors(
                                instance_path,
                                &comp.name,
                                None,
                                pchunk,
                                locals,
                                parent_events,
                                &mut dummy_cmds,
                                &mut dummy_routes,
                                Some(collectors),
                                &prop_site,
                            );
                            if !matches!(v, Value::Null) {
                                rendered_attrs.insert(pname.clone(), v.to_display_string());
                            }
                            rendered_props.insert(pname.clone(), v);
                        }
                        let mut event_names = Vec::new();
                        for ev in events {
                            event_names.push(ev.event.clone());
                            collectors.handlers.push((
                                (id, ev.event.clone()),
                                BoundHandler {
                                    instance_path: instance_path.to_string(),
                                    comp_name: comp.name.clone(),
                                    params: ev.params.clone(),
                                    locals: locals.clone(),
                                    parent_events: parent_events.clone(),
                                    chunk: ev.handler.clone(),
                                },
                            ));
                        }
                        let mut rendered_children = Vec::new();
                        for (c_idx, child) in children.iter().enumerate() {
                            match child {
                                UiNode::SlotFill {
                                    name: slot_name,
                                    children: slot_kids,
                                } => {
                                    let slot_path = format!("{}/slotfill:{}:{}", node_path, slot_name, c_idx);
                                    let slot_id = self.alloc_stable_id(&slot_path);
                                    let mut slot_attrs = BTreeMap::new();
                                    slot_attrs.insert("name".into(), slot_name.clone());
                                    let mut slot_props = BTreeMap::new();
                                    slot_props.insert("name".into(), Value::String(slot_name.clone()));
                                    #[cfg(feature = "compiler")]
                                    let slot_start = self.inspection.as_ref().map_or(0, |i| i.nodes.len());
                                    let inner = self.render_nodes(
                                        comp,
                                        instance_path,
                                        &slot_path,
                                        slot_kids,
                                        locals,
                                        parent_events,
                                        slot,
                                        collectors,
                                        dirty_instances,
                                    );
                                    #[cfg(feature = "compiler")]
                                    if let Some(trace) = &mut self.inspection {
                                        trace.slot(slot_start, slot_name);
                                    }
                                    rendered_children.push(RenderedNode::Element {
                                        id: slot_id,
                                        tag: "Slot".into(),
                                        style_id: None,
                                        extra_style_ids: Vec::new(),
                                        style_props: BTreeMap::new(),
                                        attrs: slot_attrs,
                                        props: slot_props,
                                        events: Vec::new(),
                                        children: inner,
                                    });
                                }
                                other => {
                                    let child_path = format!("{}/wc:{}", node_path, c_idx);
                                    let mut rendered = self.render_nodes(
                                        comp,
                                        instance_path,
                                        &child_path,
                                        std::slice::from_ref(other),
                                        locals,
                                        parent_events,
                                        slot,
                                        collectors,
                                        dirty_instances,
                                    );
                                    rendered_children.append(&mut rendered);
                                }
                            }
                        }
                        let emitted_tag = if widget_def.provider_port.is_some() {
                            name.rsplit("::").next().unwrap_or(name).to_string()
                        } else {
                            name.clone()
                        };
                        out.push(RenderedNode::Element {
                            id,
                            tag: emitted_tag,
                            style_id,
                            extra_style_ids,
                            style_props,
                            attrs: rendered_attrs,
                            props: rendered_props,
                            events: event_names,
                            children: rendered_children,
                        });
                        #[cfg(feature = "compiler")]
                        if let Some(trace) = &mut self.inspection {
                            trace.surface(start, name, out.last().unwrap());
                        }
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
                    collectors.listeners.insert(
                        lid.clone(),
                        ActiveListener {
                            kind: ev.kind.clone(),
                            spec: ev.spec.clone(),
                        },
                    );
                    collectors.host_handlers.push((
                        lid,
                        BoundHandler {
                            instance_path: instance_path.to_string(),
                            comp_name: comp.name.clone(),
                            params: ev.params.clone(),
                            locals: locals.clone(),
                            parent_events: parent_events.clone(),
                            chunk: ev.handler.clone(),
                        },
                    ));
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
                        collectors,
                        dirty_instances,
                    );
                    out.append(&mut rendered);
                }
            }
            UiNode::SlotFill { .. } => {}
        }
        #[cfg(feature = "compiler")]
        if let Some(trace) = &mut self.inspection {
            match node {
                UiNode::TextStatic(_) | UiNode::TextExpr(_) => trace.surface(start, "", out.last().unwrap()),
                UiNode::Element { tag, .. } => trace.surface(start, tag, out.last().unwrap()),
                UiNode::Slot { name } if slot.is_some() => trace.slot(start, name.as_deref().unwrap_or("default")),
                _ => {}
            }
        }
    }

    fn normalize_tag_for_active_port(&mut self, tag: &str) -> String {
        let mapped = self
            .bundle
            .get_port(&self.target.port)
            .and_then(|pdef| pdef.normalizes.get(tag))
            .cloned();
        if let Some(m) = mapped {
            self.record_dep(SignalKey::Target);
            return m;
        }
        tag.to_string()
    }

    fn active_port_provides_widget(&self, widget_name: &str) -> bool {
        if let Some(pdef) = self.bundle.get_port(&self.target.port) {
            return pdef.widgets.contains(widget_name);
        }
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

    #[allow(clippy::too_many_arguments)]
    fn eval_chunk(
        &mut self,
        instance_path: &str,
        comp_name: &str,
        active_store: Option<&str>,
        chunk: &Chunk,
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        commands: &mut Vec<CommandInvoke>,
        routes: &mut Vec<RouteOp>,
    ) -> Value {
        self.eval_chunk_with_collectors(
            instance_path,
            comp_name,
            active_store,
            chunk,
            locals,
            parent_events,
            commands,
            routes,
            None,
            instance_path,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_chunk_with_collectors(
        &mut self,
        instance_path: &str,
        comp_name: &str,
        active_store: Option<&str>,
        chunk: &Chunk,
        locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        commands: &mut Vec<CommandInvoke>,
        routes: &mut Vec<RouteOp>,
        mut collectors: Option<&mut RenderCollectors>,
        eval_site: &str,
    ) -> Value {
        if self.call_depth >= self.max_call_depth {
            return Value::Null;
        }
        self.call_depth += 1;
        let mut stack: Vec<Value> = Vec::new();
        let mut mut_locals = locals.clone();
        let mut ip = 0usize;

        while ip < chunk.ops.len() {
            self.steps_used += 1;
            if self.steps_used > self.max_steps {
                self.call_depth -= 1;
                return Value::Null;
            }
            match &chunk.ops[ip] {
                Op::PushConst(v) => stack.push(v.clone()),
                Op::LoadVar(name) => {
                    let val = if let Some(v) = mut_locals.get(name) {
                        v.clone()
                    } else if let Some(st_name) = active_store {
                        self.read_store_signal(st_name, name, commands, routes)
                    } else if let Some(v) = self
                        .instance_state
                        .get(instance_path)
                        .and_then(|m| m.get(name))
                        .cloned()
                    {
                        self.record_dep(SignalKey::LocalState(
                            instance_path.to_string(),
                            name.clone(),
                        ));
                        v
                    } else if let Some(d_chunk) = self
                        .bundle
                        .get_component(comp_name)
                        .and_then(|c| c.derived.iter().find(|d| d.name == *name))
                        .and_then(|d| d.default.clone())
                    {
                        let cache_key = (instance_path.to_string(), name.clone());
                        if collectors.is_some() {
                            if let Some(cached) = self.derived_eval_cache.get(&cache_key).cloned() {
                                cached
                            } else if self.derived_eval_stack.contains(&cache_key) {
                                Value::Null
                            } else {
                                self.derived_eval_stack.push(cache_key.clone());
                                let site = format!("{}/sig:{}", instance_path, name);
                                let v = self.eval_chunk_with_collectors(
                                    instance_path,
                                    comp_name,
                                    None,
                                    &d_chunk,
                                    &mut_locals,
                                    parent_events,
                                    commands,
                                    routes,
                                    collectors.as_deref_mut(),
                                    &site,
                                );
                                self.derived_eval_stack.pop();
                                self.derived_eval_cache.insert(cache_key, v.clone());
                                v
                            }
                        } else if self.derived_eval_stack.contains(&cache_key) {
                            Value::Null
                        } else {
                            self.derived_eval_stack.push(cache_key);
                            let site = format!("{}/sig:{}", instance_path, name);
                            let v = self.eval_chunk_with_collectors(
                                instance_path,
                                comp_name,
                                None,
                                &d_chunk,
                                &mut_locals,
                                parent_events,
                                commands,
                                routes,
                                None,
                                &site,
                            );
                            self.derived_eval_stack.pop();
                            v
                        }
                    } else if self
                        .bundle
                        .enums
                        .iter()
                        .any(|e| e.variants.iter().any(|v| v == name))
                    {
                        Value::String(name.clone())
                    } else if name == "Idle" {
                        Value::Signal(SignalRef::CommandIdle)
                    } else {
                        Value::Null
                    };
                    stack.push(val);
                }
                Op::StoreLocal(name) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    mut_locals.insert(name.clone(), val);
                }
                Op::StoreState(name) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    if let Some(st_name) = active_store {
                        self.write_store_signal(st_name, name, val.clone());
                    } else {
                        let map = self
                            .instance_state
                            .entry(instance_path.to_string())
                            .or_default();
                        if map.get(name) != Some(&val) {
                            map.insert(name.clone(), val.clone());
                            self.mark_dirty(SignalKey::LocalState(
                                instance_path.to_string(),
                                name.clone(),
                            ));
                        }
                    }
                    stack.push(val);
                }
                Op::StoreStateIndex(name) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    let key = stack.pop().unwrap_or(Value::Null);
                    if let Some(st_name) = active_store {
                        self.write_store_signal_index(st_name, name, key, val.clone());
                    } else {
                        let entry = self
                            .instance_state
                            .entry(instance_path.to_string())
                            .or_default()
                            .entry(name.clone())
                            .or_insert_with(|| Value::Map(BTreeMap::new()));
                        let changed = mutate_indexed(entry, key, val.clone());
                        if changed {
                            self.mark_dirty(SignalKey::LocalState(
                                instance_path.to_string(),
                                name.clone(),
                            ));
                        }
                    }
                    stack.push(val);
                }
                Op::LoadStoreSignal { store, field } => {
                    let v = self.read_store_signal(store, field, commands, routes);
                    stack.push(v);
                }
                Op::StoreStoreSignal { store, field } => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    self.write_store_signal(store, field, val.clone());
                    stack.push(val);
                }
                Op::StoreStoreSignalIndex { store, field } => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    let key = stack.pop().unwrap_or(Value::Null);
                    self.write_store_signal_index(store, field, key, val.clone());
                    stack.push(val);
                }
                Op::CallStoreAction {
                    store,
                    action,
                    arg_count,
                } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    self.ensure_store_state(store);
                    let act_def = self
                        .bundle
                        .get_store(store)
                        .and_then(|s| s.actions.iter().find(|a| a.name == *action))
                        .cloned();
                    let res = if let Some(act) = act_def {
                        let mut act_locals = BTreeMap::new();
                        for (i, p) in act.params.iter().enumerate() {
                            let v = args
                                .get(i)
                                .cloned()
                                .or_else(|| p.default.clone())
                                .unwrap_or(Value::Null);
                            act_locals.insert(p.name.clone(), v);
                        }
                        let empty_events = BTreeMap::new();
                        self.eval_chunk(
                            instance_path,
                            comp_name,
                            Some(store),
                            &act.body,
                            &act_locals,
                            &empty_events,
                            commands,
                            routes,
                        )
                    } else {
                        Value::Null
                    };
                    stack.push(res);
                }
                Op::LoadThemeToken(tok) => {
                    self.record_dep(SignalKey::Target);
                    let val = self.resolve_theme_token(tok);
                    stack.push(Value::String(val));
                }
                Op::GetField(field) => {
                    let target = stack.pop().unwrap_or(Value::Null);
                    let res = if let Value::Signal(sref) = &target {
                        self.eval_signal_field(sref, field)
                    } else {
                        target.get_field(field)
                    };
                    stack.push(res);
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
                Op::IsVariant(variant) => {
                    let val = stack.pop().unwrap_or(Value::Null);
                    let matched = match &val {
                        Value::Signal(sref) => {
                            let st = self.eval_signal_field(sref, "state");
                            st == Value::String(variant.clone())
                        }
                        Value::String(s) => s == variant,
                        Value::Map(m) => m
                            .get("state")
                            .or_else(|| m.get("variant"))
                            .and_then(|v| match v {
                                Value::String(s) => Some(s == variant),
                                _ => None,
                            })
                            .unwrap_or(false),
                        _ => false,
                    };
                    stack.push(Value::Bool(matched));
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
                        let mut dummy_routes = Vec::new();
                        self.eval_chunk(
                            instance_path,
                            comp_name,
                            None,
                            &fdef.body,
                            &fn_locals,
                            &empty_events,
                            &mut dummy_cmds,
                            &mut dummy_routes,
                        )
                    } else if *arg_count == 0
                        && self.is_bound_command_var(instance_path, active_store, name)
                    {
                        self.invoke_bound_command(
                            instance_path,
                            comp_name,
                            active_store,
                            name,
                            BTreeMap::new(),
                            &mut_locals,
                            parent_events,
                            commands,
                        )
                    } else {
                        eval_builtin_function(name, &args)
                    };
                    stack.push(res);
                }
                Op::CallMethod { name, arg_count } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    let recv = stack.pop().unwrap_or(Value::Null);
                    if name == "refresh" && *arg_count == 0 {
                        if let Value::Signal(SignalRef::Demand { demand_id, .. }) = &recv {
                            if let Some(active) = self.active_demands.get(demand_id).cloned() {
                                if let Some(QueryState::Ready(old_val)) =
                                    self.source_cache.get(demand_id).cloned()
                                {
                                    self.source_cache
                                        .insert(demand_id.clone(), QueryState::Stale(old_val));
                                    self.mark_dirty(SignalKey::Demand(demand_id.clone()));
                                }
                                let next_seq = {
                                    let e = self.demand_epochs.entry(demand_id.clone()).or_insert(0);
                                    *e += 1;
                                    *e
                                };
                                self.pending_refreshes.push(DemandOp::Refresh {
                                    demand_id: demand_id.clone(),
                                    source: active.source,
                                    query: active.query,
                                    args: active.args,
                                    seq: Some(next_seq),
                                });
                            }
                            stack.push(Value::Null);
                            ip += 1;
                            continue;
                        }
                    }
                    stack.push(eval_builtin_method(&recv, name, &args));
                }
                Op::ListTransform { kind, param, body } => {
                    let recv = stack.pop().unwrap_or(Value::Null);
                    let res = match recv {
                        Value::List(items) => {
                            let mut eval_item = |vm: &mut Self, item: &Value| -> Value {
                                let mut sub = mut_locals.clone();
                                sub.insert(param.clone(), item.clone());
                                vm.eval_chunk(
                                    instance_path,
                                    comp_name,
                                    active_store,
                                    body,
                                    &sub,
                                    parent_events,
                                    commands,
                                    routes,
                                )
                            };
                            match kind {
                                ListTransformKind::Filter => {
                                    let mut out = Vec::new();
                                    for item in items {
                                        if eval_item(self, &item).is_truthy() {
                                            out.push(item);
                                        }
                                    }
                                    Value::List(out)
                                }
                                ListTransformKind::Map => {
                                    let mut out = Vec::with_capacity(items.len());
                                    for item in items {
                                        out.push(eval_item(self, &item));
                                    }
                                    Value::List(out)
                                }
                                ListTransformKind::FlatMap => {
                                    let mut out = Vec::new();
                                    for item in items {
                                        match eval_item(self, &item) {
                                            Value::List(sub) => out.extend(sub),
                                            other => out.push(other),
                                        }
                                    }
                                    Value::List(out)
                                }
                                ListTransformKind::SortBy | ListTransformKind::SortByDesc => {
                                    let mut keyed: Vec<(Value, Value)> = items
                                        .into_iter()
                                        .map(|item| {
                                            let k = eval_item(self, &item);
                                            (k, item)
                                        })
                                        .collect();
                                    keyed.sort_by(|(ka, _), (kb, _)| {
                                        let ord = compare_values(ka, kb);
                                        if matches!(kind, ListTransformKind::SortByDesc) {
                                            ord.reverse()
                                        } else {
                                            ord
                                        }
                                    });
                                    Value::List(keyed.into_iter().map(|(_, v)| v).collect())
                                }
                                ListTransformKind::Find => {
                                    let mut found = Value::Null;
                                    for item in items {
                                        if eval_item(self, &item).is_truthy() {
                                            found = item;
                                            break;
                                        }
                                    }
                                    found
                                }
                                ListTransformKind::Any => {
                                    let mut any = false;
                                    for item in items {
                                        if eval_item(self, &item).is_truthy() {
                                            any = true;
                                            break;
                                        }
                                    }
                                    Value::Bool(any)
                                }
                                ListTransformKind::All => {
                                    let mut all = true;
                                    for item in items {
                                        if !eval_item(self, &item).is_truthy() {
                                            all = false;
                                            break;
                                        }
                                    }
                                    Value::Bool(all)
                                }
                            }
                        }
                        _ => match kind {
                            ListTransformKind::Any => Value::Bool(false),
                            ListTransformKind::All => Value::Bool(true),
                            ListTransformKind::Find => Value::Null,
                            _ => Value::List(Vec::new()),
                        },
                    };
                    stack.push(res);
                }
                Op::ListReduce {
                    init,
                    acc_var,
                    item_var,
                    body,
                } => {
                    let recv = stack.pop().unwrap_or(Value::Null);
                    let mut acc = self.eval_chunk(
                        instance_path,
                        comp_name,
                        active_store,
                        init,
                        &mut_locals,
                        parent_events,
                        commands,
                        routes,
                    );
                    if let Value::List(items) = recv {
                        for item in items {
                            let mut sub = mut_locals.clone();
                            sub.insert(acc_var.clone(), acc);
                            sub.insert(item_var.clone(), item);
                            acc = self.eval_chunk(
                                instance_path,
                                comp_name,
                                active_store,
                                body,
                                &sub,
                                parent_events,
                                commands,
                                routes,
                            );
                        }
                    }
                    stack.push(acc);
                }
                Op::EmitEvent { event, arg_count } => {
                    let start = stack.len().saturating_sub(*arg_count);
                    let args: Vec<Value> = stack.drain(start..).collect();
                    #[cfg(feature = "compiler")]
                    if let Some(trace) = &mut self.inspection {
                        if trace.subject.as_deref() == Some(instance_path) {
                            trace.events.push((event.clone(), args.clone()));
                        }
                    }
                    let payload = match args.len() {
                        0 => Value::Null,
                        1 => args.into_iter().next().unwrap(),
                        _ => Value::List(args),
                    };
                    if let Some(bound) = parent_events.get(event) {
                        self.run_bound_handler(bound, payload, commands, routes);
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
                    self.command_states.insert(cmd_id, CommandState::Running);
                    self.mark_dirty(SignalKey::Command(cmd_id));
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
                    stack.push(Value::Signal(SignalRef::Command(cmd_id)));
                }
                Op::BindCommand { source, command } => {
                    stack.push(Value::Signal(SignalRef::BoundCommand {
                        source: source.clone(),
                        command: command.clone(),
                        last_id: None,
                    }));
                }
                Op::CallBoundCommand { var, arg_names } => {
                    let n = arg_names.len();
                    let start = stack.len().saturating_sub(n);
                    let vals: Vec<Value> = stack.drain(start..).collect();
                    let mut args = BTreeMap::new();
                    for (name, val) in arg_names.iter().zip(vals.into_iter()) {
                        args.insert(name.clone(), val);
                    }
                    let res = self.invoke_bound_command(
                        instance_path,
                        comp_name,
                        active_store,
                        var,
                        args,
                        &mut_locals,
                        parent_events,
                        commands,
                    );
                    stack.push(res);
                }
                Op::CreateDemand {
                    source,
                    query,
                    arg_names,
                    stream_ops,
                } => {
                    let n = arg_names.len();
                    let start = stack.len().saturating_sub(n);
                    let vals: Vec<Value> = stack.drain(start..).collect();
                    let mut eval_args = BTreeMap::new();
                    for (name, val) in arg_names.iter().zip(vals.into_iter()) {
                        eval_args.insert(name.clone(), val);
                    }
                    let kind = self.demand_kind_for(source, query);
                    let demand_id = make_demand_id(source, query, &eval_args);
                    if let Some(col) = collectors.as_deref_mut() {
                        col.demands.insert(
                            demand_id.clone(),
                            ActiveDemand {
                                kind,
                                source: source.clone(),
                                query: query.clone(),
                                args: eval_args,
                            },
                        );
                    }
                    let view_key = if !stream_ops.is_empty() {
                        let vk = format!("{}|{}@{}", demand_id, eval_site, ip);
                        let sc = StreamConsumer {
                            view_key: vk.clone(),
                            instance_path: instance_path.to_string(),
                            comp_name: comp_name.to_string(),
                            locals: mut_locals.clone(),
                            ops: stream_ops.clone(),
                        };
                        if let Some(col) = collectors.as_deref_mut() {
                            col.stream_consumers.push((demand_id.clone(), sc.clone()));
                        }
                        self.stream_consumers
                            .entry(demand_id.clone())
                            .or_default()
                            .push(sc);
                        if !self.stream_views.contains_key(&vk) {
                            if let Some(QueryState::Ready(v)) =
                                self.source_cache.get(&demand_id).cloned()
                            {
                                self.apply_stream_update(&demand_id, StreamDeliveryOp::Replace, &v);
                            }
                        }
                        Some(vk)
                    } else {
                        None
                    };
                    stack.push(Value::Signal(SignalRef::Demand {
                        demand_id,
                        view_key,
                    }));
                }
                Op::LoadRoutePath => {
                    self.record_dep(SignalKey::Route);
                    stack.push(Value::String(self.route.path.clone()));
                }
                Op::LoadRouteParam(key) => {
                    self.record_dep(SignalKey::Route);
                    let v = self
                        .route
                        .params
                        .get(key)
                        .cloned()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    stack.push(v);
                }
                Op::NavigateRoute { replace } => {
                    let path = stack.pop().unwrap_or(Value::Null).to_display_string();
                    if self.route.path != path {
                        self.route.path = path.clone();
                        self.mark_dirty(SignalKey::Route);
                    }
                    routes.push(RouteOp::Navigate {
                        path,
                        replace: *replace,
                    });
                    stack.push(Value::Null);
                }
                Op::MatchRoute => {
                    self.record_dep(SignalKey::Route);
                    let pat = stack.pop().unwrap_or(Value::Null).to_display_string();
                    stack.push(Value::Bool(route_matches_pattern(&self.route.path, &pat)));
                }
                Op::LoadTargetField(field) => {
                    self.record_dep(SignalKey::Target);
                    let v = match field.as_str() {
                        "port" => Value::String(self.target.port.clone()),
                        "form" => Value::String(self.target.form.clone()),
                        "scheme" => Value::String(self.target.scheme.clone()),
                        "width" => Value::Int(self.target.width as i64),
                        "version" => self
                            .target
                            .version
                            .clone()
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                        _ => Value::Null,
                    };
                    stack.push(v);
                }
                Op::TargetSupports => {
                    self.record_dep(SignalKey::Target);
                    let cap = stack.pop().unwrap_or(Value::Null).to_display_string();
                    let supported = self
                        .target
                        .capabilities
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&cap));
                    stack.push(Value::Bool(supported));
                }
                Op::Pop => {
                    stack.pop();
                }
            }
            ip += 1;
        }

        self.call_depth -= 1;
        stack.pop().unwrap_or(Value::Null)
    }

    fn apply_data_result(&mut self, demand_id: String, ok: bool, value: Value) {
        let qstate = if ok {
            QueryState::Ready(value.clone())
        } else {
            QueryState::Failed(value.clone())
        };
        if self.source_cache.get(&demand_id) != Some(&qstate) {
            self.source_cache.insert(demand_id.clone(), qstate);
            self.mark_dirty(SignalKey::Demand(demand_id.clone()));
        }
        if ok {
            self.apply_stream_update(&demand_id, StreamDeliveryOp::Replace, &value);
        } else if let Some(consumers) = self.stream_consumers.get(&demand_id).cloned() {
            let failed = QueryState::Failed(value);
            for c in consumers {
                if self.stream_views.get(&c.view_key) != Some(&failed) {
                    self.stream_views.insert(c.view_key.clone(), failed.clone());
                    self.mark_dirty(SignalKey::StreamView(c.view_key));
                }
            }
        }
    }

    fn read_store_signal(
        &mut self,
        store: &str,
        field: &str,
        commands: &mut Vec<CommandInvoke>,
        routes: &mut Vec<RouteOp>,
    ) -> Value {
        self.ensure_store_state(store);
        if let Some(st_def) = self.bundle.get_store(store).cloned() {
            if let Some(d) = st_def.derived.iter().find(|d| d.name == field) {
                if let Some(ch) = &d.default {
                    let empty_locals = BTreeMap::new();
                    let empty_events = BTreeMap::new();
                    return self.eval_chunk(
                        "root",
                        "",
                        Some(store),
                        ch,
                        &empty_locals,
                        &empty_events,
                        commands,
                        routes,
                    );
                }
            }
        }
        self.record_dep(SignalKey::StoreSignal(store.to_string(), field.to_string()));
        self.store_state
            .get(store)
            .and_then(|m| m.get(field))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn write_store_signal(&mut self, store: &str, field: &str, val: Value) {
        self.ensure_store_state(store);
        let map = self.store_state.entry(store.to_string()).or_default();
        if map.get(field) != Some(&val) {
            map.insert(field.to_string(), val);
            self.mark_dirty(SignalKey::StoreSignal(store.to_string(), field.to_string()));
        }
    }

    fn write_store_signal_index(&mut self, store: &str, field: &str, key: Value, val: Value) {
        self.ensure_store_state(store);
        let entry = self
            .store_state
            .entry(store.to_string())
            .or_default()
            .entry(field.to_string())
            .or_insert_with(|| Value::Map(BTreeMap::new()));
        if mutate_indexed(entry, key, val) {
            self.mark_dirty(SignalKey::StoreSignal(store.to_string(), field.to_string()));
        }
    }

    fn resolve_theme_token(&self, tok: &str) -> String {
        let mut resolved = String::new();
        for theme in &self.bundle.themes {
            if let Some(v) = theme.tokens.get(tok) {
                resolved = v.clone();
            }
            for rule in &theme.rules {
                if self.target.matches(&rule.predicate, &self.bundle.targets) {
                    if let Some(v) = rule.tokens.get(tok) {
                        resolved = v.clone();
                    }
                }
            }
        }
        resolved
    }

    fn is_bound_command_var(
        &self,
        instance_path: &str,
        active_store: Option<&str>,
        var: &str,
    ) -> bool {
        if let Some(st) = active_store {
            if matches!(
                self.store_state.get(st).and_then(|m| m.get(var)),
                Some(Value::Signal(SignalRef::BoundCommand { .. }))
            ) {
                return true;
            }
        }
        matches!(
            self.instance_state
                .get(instance_path)
                .and_then(|m| m.get(var)),
            Some(Value::Signal(SignalRef::BoundCommand { .. }))
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_bound_command(
        &mut self,
        instance_path: &str,
        comp_name: &str,
        active_store: Option<&str>,
        var: &str,
        args: BTreeMap<String, Value>,
        mut_locals: &BTreeMap<String, Value>,
        parent_events: &BTreeMap<String, Box<BoundHandler>>,
        commands: &mut Vec<CommandInvoke>,
    ) -> Value {
        let store_bound = active_store.and_then(|st| {
            self.store_state
                .get(st)
                .and_then(|m| m.get(var))
                .cloned()
                .map(|v| (st.to_string(), v))
        });
        let (target_store, current) = if let Some((st, val)) = store_bound {
            (Some(st), Some(val))
        } else {
            (
                None,
                self.instance_state
                    .get(instance_path)
                    .and_then(|m| m.get(var))
                    .cloned(),
            )
        };
        let Some(Value::Signal(SignalRef::BoundCommand {
            source, command, ..
        })) = current
        else {
            return Value::Null;
        };

        let cmd_id = self.next_command_id;
        self.next_command_id += 1;
        self.command_states.insert(cmd_id, CommandState::Running);
        self.mark_dirty(SignalKey::Command(cmd_id));
        self.pending_commands.insert(
            cmd_id,
            PendingCommand {
                source: source.clone(),
                command: command.clone(),
                instance_path: instance_path.to_string(),
                comp_name: comp_name.to_string(),
                locals: mut_locals.clone(),
                parent_events: parent_events.clone(),
                ok_var: None,
                ok_chunk: None,
                err_var: None,
                err_chunk: None,
            },
        );
        commands.push(CommandInvoke {
            command_id: cmd_id,
            source: source.clone(),
            command: command.clone(),
            args,
        });
        let updated = Value::Signal(SignalRef::BoundCommand {
            source,
            command,
            last_id: Some(cmd_id),
        });
        if let Some(st) = target_store {
            self.store_state
                .entry(st.clone())
                .or_default()
                .insert(var.to_string(), updated);
            self.mark_dirty(SignalKey::StoreSignal(st, var.to_string()));
        } else {
            self.instance_state
                .entry(instance_path.to_string())
                .or_default()
                .insert(var.to_string(), updated);
            self.mark_dirty(SignalKey::LocalState(
                instance_path.to_string(),
                var.to_string(),
            ));
        }
        Value::Signal(SignalRef::Command(cmd_id))
    }

    /// Evaluates reactive inspection fields on `Value::Signal(...)` while recording exact dependencies.
    fn eval_signal_field(&mut self, sref: &SignalRef, field: &str) -> Value {
        match sref {
            SignalRef::CommandIdle | SignalRef::BoundCommand { last_id: None, .. } => match field {
                "isIdle" => Value::Bool(true),
                "isRunning" | "isSucceeded" | "isFailed" => Value::Bool(false),
                "state" => Value::String("Idle".into()),
                "value" | "error" => Value::Null,
                _ => Value::Null,
            },
            SignalRef::Command(cmd_id)
            | SignalRef::BoundCommand {
                last_id: Some(cmd_id),
                ..
            } => {
                self.record_dep(SignalKey::Command(*cmd_id));
                let cstate = self
                    .command_states
                    .get(cmd_id)
                    .cloned()
                    .unwrap_or(CommandState::Idle);
                match (cstate, field) {
                    (CommandState::Idle, "isIdle") => Value::Bool(true),
                    (CommandState::Running, "isRunning") => Value::Bool(true),
                    (CommandState::Succeeded(_), "isSucceeded") => Value::Bool(true),
                    (CommandState::Failed(_), "isFailed") => Value::Bool(true),
                    (_, "isIdle" | "isRunning" | "isSucceeded" | "isFailed") => Value::Bool(false),
                    (CommandState::Idle, "state") => Value::String("Idle".into()),
                    (CommandState::Running, "state") => Value::String("Running".into()),
                    (CommandState::Succeeded(_), "state") => Value::String("Succeeded".into()),
                    (CommandState::Failed(_), "state") => Value::String("Failed".into()),
                    (CommandState::Succeeded(v), "value") => v,
                    (CommandState::Failed(e), "error") => e,
                    _ => Value::Null,
                }
            }
            SignalRef::Demand {
                demand_id,
                view_key,
            } => {
                let qstate = if let Some(vk) = view_key {
                    self.record_dep(SignalKey::StreamView(vk.clone()));
                    self.stream_views
                        .get(vk)
                        .cloned()
                        .unwrap_or(QueryState::Pending)
                } else {
                    self.record_dep(SignalKey::Demand(demand_id.clone()));
                    self.source_cache
                        .get(demand_id)
                        .cloned()
                        .unwrap_or(QueryState::Pending)
                };
                match (qstate, field) {
                    (QueryState::Pending, "isPending") => Value::Bool(true),
                    (QueryState::Ready(_), "isReady") => Value::Bool(true),
                    (QueryState::Stale(_), "isStale") => Value::Bool(true),
                    (QueryState::Failed(_), "isFailed") => Value::Bool(true),
                    (_, "isPending" | "isReady" | "isStale" | "isFailed") => Value::Bool(false),
                    (QueryState::Pending, "state") => Value::String("Pending".into()),
                    (QueryState::Ready(_), "state") => Value::String("Ready".into()),
                    (QueryState::Stale(_), "state") => Value::String("Stale".into()),
                    (QueryState::Failed(_), "state") => Value::String("Failed".into()),
                    (QueryState::Ready(v) | QueryState::Stale(v), "value") => v,
                    (QueryState::Failed(e), "error") => e,
                    _ => Value::Null,
                }
            }
        }
    }
}

fn mutate_indexed(entry: &mut Value, key: Value, val: Value) -> bool {
    match entry {
        Value::Map(map) => {
            let k = key.to_display_string();
            if map.get(&k) != Some(&val) {
                map.insert(k, val);
                true
            } else {
                false
            }
        }
        Value::List(list) => {
            if let Value::Int(i) = key {
                if i >= 0 && (i as usize) < list.len() && list[i as usize] != val {
                    list[i as usize] = val;
                    return true;
                }
            }
            false
        }
        _ => {
            let mut map = BTreeMap::new();
            map.insert(key.to_display_string(), val);
            *entry = Value::Map(map);
            true
        }
    }
}

fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        _ => a.to_display_string().cmp(&b.to_display_string()),
    }
}

fn route_matches_pattern(path: &str, pattern: &str) -> bool {
    let p_segs: Vec<&str> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let pat_segs: Vec<&str> = pattern.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.len() != pat_segs.len() {
        return false;
    }
    for (ps, pats) in p_segs.iter().zip(pat_segs.iter()) {
        if pats.starts_with(':') || *pats == "*" {
            continue;
        }
        if ps != pats {
            return false;
        }
    }
    true
}

fn css_var_slug(prop: &str) -> String {
    prop.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '-' })
        .collect()
}

fn component_contains_slot(nodes: &[UiNode]) -> bool {
    for n in nodes {
        match n {
            UiNode::Slot { .. } => return true,
            UiNode::Element { children, .. }
            | UiNode::ComponentRef { children, .. }
            | UiNode::SlotFill { children, .. }
            | UiNode::Let { body: children, .. }
            | UiNode::For { body: children, .. } => {
                if component_contains_slot(children) {
                    return true;
                }
            }
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                if component_contains_slot(then_branch) || component_contains_slot(else_branch) {
                    return true;
                }
            }
            UiNode::WhenValue { arms, .. } => {
                if arms.iter().any(|(_, b)| component_contains_slot(b)) {
                    return true;
                }
            }
            UiNode::WhenTarget { arms } => {
                if arms.iter().any(|(_, b)| component_contains_slot(b)) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn collect_rendered_node_ids(nodes: &[RenderedNode], out: &mut BTreeSet<u32>) {
    for n in nodes {
        out.insert(n.id());
        if let RenderedNode::Element { children, .. } = n {
            collect_rendered_node_ids(children, out);
        }
    }
}

fn collect_referenced_command_ids(val: &Value, out: &mut BTreeSet<u32>) {
    match val {
        Value::Signal(SignalRef::Command(id))
        | Value::Signal(SignalRef::BoundCommand {
            last_id: Some(id), ..
        }) => {
            out.insert(*id);
        }
        Value::List(items) => {
            for item in items {
                collect_referenced_command_ids(item, out);
            }
        }
        Value::Map(map) => {
            for v in map.values() {
                collect_referenced_command_ids(v, out);
            }
        }
        _ => {}
    }
}

fn collect_referenced_vars(chunk: &Chunk, out: &mut BTreeSet<String>) {
    for op in &chunk.ops {
        match op {
            Op::LoadVar(name) => {
                out.insert(name.clone());
            }
            Op::InvokeCommand {
                ok_chunk,
                err_chunk,
                ..
            } => {
                if let Some(c) = ok_chunk {
                    collect_referenced_vars(c, out);
                }
                if let Some(c) = err_chunk {
                    collect_referenced_vars(c, out);
                }
            }
            Op::CreateDemand { stream_ops, .. } => {
                for sop in stream_ops {
                    if let StreamOp::Fold { init, reducer, .. } = sop {
                        collect_referenced_vars(init, out);
                        collect_referenced_vars(reducer, out);
                    }
                }
            }
            Op::ListTransform { param, body, .. } => {
                let mut inner = BTreeSet::new();
                collect_referenced_vars(body, &mut inner);
                inner.remove(param);
                out.extend(inner);
            }
            Op::ListReduce {
                init,
                acc_var,
                item_var,
                body,
            } => {
                collect_referenced_vars(init, out);
                let mut inner = BTreeSet::new();
                collect_referenced_vars(body, &mut inner);
                inner.remove(acc_var);
                inner.remove(item_var);
                out.extend(inner);
            }
            _ => {}
        }
    }
}

fn eval_builtin_function(name: &str, args: &[Value]) -> Value {
    match name {
        "min" => match (args.first().and_then(Value::as_f64), args.get(1).and_then(Value::as_f64)) {
            (Some(a), Some(b)) => match (args.first(), args.get(1)) {
                (Some(Value::Int(x)), Some(Value::Int(y))) => Value::Int((*x).min(*y)),
                _ => Value::Float(a.min(b)),
            },
            _ => Value::Null,
        },
        "max" => match (args.first().and_then(Value::as_f64), args.get(1).and_then(Value::as_f64)) {
            (Some(a), Some(b)) => match (args.first(), args.get(1)) {
                (Some(Value::Int(x)), Some(Value::Int(y))) => Value::Int((*x).max(*y)),
                _ => Value::Float(a.max(b)),
            },
            _ => Value::Null,
        },
        "abs" => match args.first() {
            Some(Value::Int(n)) => Value::Int(n.abs()),
            Some(Value::Float(f)) => Value::Float(f.abs()),
            _ => Value::Null,
        },
        "floor" => args
            .first()
            .and_then(Value::as_f64)
            .map(|f| Value::Int(f.floor() as i64))
            .unwrap_or(Value::Null),
        "ceil" => args
            .first()
            .and_then(Value::as_f64)
            .map(|f| Value::Int(f.ceil() as i64))
            .unwrap_or(Value::Null),
        "round" => args
            .first()
            .and_then(Value::as_f64)
            .map(|f| Value::Int(f.round() as i64))
            .unwrap_or(Value::Null),
        "clamp" => match (
            args.first().and_then(Value::as_f64),
            args.get(1).and_then(Value::as_f64),
            args.get(2).and_then(Value::as_f64),
        ) {
            (Some(v), Some(lo), Some(hi)) => Value::Float(v.clamp(lo, hi)),
            _ => Value::Null,
        },
        _ => Value::Null,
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
        (Value::List(l), "push" | "append") => {
            let mut next = l.clone();
            next.push(args.first().cloned().unwrap_or(Value::Null));
            Value::List(next)
        }
        (Value::List(l), "reverse") => {
            let mut next = l.clone();
            next.reverse();
            Value::List(next)
        }
        (Value::List(l), "take") => {
            let n = args
                .first()
                .and_then(Value::as_f64)
                .map(|v| v.max(0.0) as usize)
                .unwrap_or(0)
                .min(l.len());
            Value::List(l[..n].to_vec())
        }
        (Value::List(l), "skip") => {
            let n = args
                .first()
                .and_then(Value::as_f64)
                .map(|v| v.max(0.0) as usize)
                .unwrap_or(0)
                .min(l.len());
            Value::List(l[n..].to_vec())
        }
        (Value::List(l), "sum") => {
            let mut is_float = false;
            let mut total = 0.0;
            for v in l {
                if matches!(v, Value::Float(_)) {
                    is_float = true;
                }
                total += v.as_f64().unwrap_or(0.0);
            }
            if is_float {
                Value::Float(total)
            } else {
                Value::Int(total as i64)
            }
        }
        (Value::List(l), "min") => l
            .iter()
            .min_by(|a, b| compare_values(a, b))
            .cloned()
            .unwrap_or(Value::Null),
        (Value::List(l), "max") => l
            .iter()
            .max_by(|a, b| compare_values(a, b))
            .cloned()
            .unwrap_or(Value::Null),
        (Value::String(s), "len" | "length") => Value::Int(s.chars().count() as i64),
        (Value::String(s), "isEmpty") => Value::Bool(s.is_empty()),
        (Value::String(s), "contains") => {
            let needle = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::Bool(s.contains(&needle))
        }
        (Value::String(s), "startsWith") => {
            let prefix = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::Bool(s.starts_with(&prefix))
        }
        (Value::String(s), "endsWith") => {
            let suffix = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::Bool(s.ends_with(&suffix))
        }
        (Value::String(s), "replace") => {
            let from = args.first().map(Value::to_display_string).unwrap_or_default();
            let to = args.get(1).map(Value::to_display_string).unwrap_or_default();
            Value::String(s.replace(&from, &to))
        }
        (Value::String(s), "split") => {
            let sep = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::List(s.split(&sep).map(|p| Value::String(p.to_string())).collect())
        }
        (Value::String(s), "substring" | "slice") => {
            let chars: Vec<char> = s.chars().collect();
            let start = args
                .first()
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0)
                .min(chars.len());
            let end = args
                .get(1)
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(chars.len())
                .min(chars.len());
            if start <= end {
                Value::String(chars[start..end].iter().collect())
            } else {
                Value::String(String::new())
            }
        }
        (Value::String(s), "toLower") => Value::String(s.to_lowercase()),
        (Value::String(s), "toUpper") => Value::String(s.to_uppercase()),
        (Value::String(s), "trim") => Value::String(s.trim().to_string()),
        (v, "padStart") => {
            let s = v.to_display_string();
            let width = args
                .first()
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0);
            let fill = args
                .get(1)
                .map(Value::to_display_string)
                .filter(|f| !f.is_empty())
                .unwrap_or_else(|| " ".to_string());
            let cur_len = s.chars().count();
            if cur_len >= width {
                Value::String(s)
            } else {
                let pad_chars: String = fill.chars().cycle().take(width - cur_len).collect();
                Value::String(format!("{}{}", pad_chars, s))
            }
        }
        (v, "padEnd") => {
            let s = v.to_display_string();
            let width = args
                .first()
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0);
            let fill = args
                .get(1)
                .map(Value::to_display_string)
                .filter(|f| !f.is_empty())
                .unwrap_or_else(|| " ".to_string());
            let cur_len = s.chars().count();
            if cur_len >= width {
                Value::String(s)
            } else {
                let pad_chars: String = fill.chars().cycle().take(width - cur_len).collect();
                Value::String(format!("{}{}", s, pad_chars))
            }
        }
        (Value::Float(f), "round") => Value::Int(f.round() as i64),
        (Value::Int(n), "round") => Value::Int(*n),
        (Value::Float(f), "floor") => Value::Int(f.floor() as i64),
        (Value::Int(n), "floor") => Value::Int(*n),
        (Value::Float(f), "ceil") => Value::Int(f.ceil() as i64),
        (Value::Int(n), "ceil") => Value::Int(*n),
        (Value::Float(f), "abs") => Value::Float(f.abs()),
        (Value::Int(n), "abs") => Value::Int(n.abs()),
        (v, "clamp") => match (
            v.as_f64(),
            args.first().and_then(Value::as_f64),
            args.get(1).and_then(Value::as_f64),
        ) {
            (Some(x), Some(lo), Some(hi)) => Value::Float(x.clamp(lo, hi)),
            _ => Value::Null,
        },
        (Value::Map(m), "len" | "length") => Value::Int(m.len() as i64),
        (Value::Map(m), "isEmpty") => Value::Bool(m.is_empty()),
        (Value::Map(m), "has" | "contains") => {
            let k = args.first().map(Value::to_display_string).unwrap_or_default();
            Value::Bool(m.contains_key(&k))
        }
        (Value::Map(m), "set") => {
            let mut next = m.clone();
            let k = args.first().map(Value::to_display_string).unwrap_or_default();
            let v = args.get(1).cloned().unwrap_or(Value::Null);
            next.insert(k, v);
            Value::Map(next)
        }
        (Value::Map(m), "remove") => {
            let mut next = m.clone();
            let k = args.first().map(Value::to_display_string).unwrap_or_default();
            next.remove(&k);
            Value::Map(next)
        }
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

    let mut current_order: Vec<u32> = Vec::with_capacity(ochildren.len());
    for old_child in ochildren {
        let oid = old_child.id();
        if new_ids.contains(&oid) {
            current_order.push(oid);
        } else {
            patches.push(Patch::RemoveNode { node_id: oid });
        }
    }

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
