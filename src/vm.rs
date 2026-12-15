use crate::ir::*;
use crate::protocol::*;
use crate::signing::{self, VerifyError};
use crate::value::{QueryState, Value};
use std::collections::BTreeMap;

/// Portable, deterministic Yuai Bytecode VM with per-instance component state,
/// children slots, streams, declarative invalidation (`Stale(T)`), and signed snapshots.
pub struct Vm {
    pub bundle: Bundle,
    pub route: Route,
    pub target: Target,
    /// Per-instance component state keyed by hierarchical instance path (e.g. "root", "root/Card#0").
    pub instance_state: BTreeMap<String, BTreeMap<String, Value>>,
    pub source_cache: BTreeMap<String, QueryState>,
    pub active_demands: BTreeMap<String, ActiveDemand>,
    pub rendered: Vec<RenderedNode>,
    pub next_command_id: u32,
    /// Ephemeral handler registry rebuilt during render.
    handlers: BTreeMap<(u32, String), BoundHandler>,
    /// Tracks in-flight commands so `CommandResult` triggers declarative `invalidates`.
    pending_commands: BTreeMap<u32, (String, String)>,
}

#[derive(Debug, Clone)]
struct BoundHandler {
    instance_path: String,
    param: Option<String>,
    locals: BTreeMap<String, Value>,
    chunk: Chunk,
}

#[derive(Clone)]
struct SlotContext {
    comp: ComponentDef,
    instance_path: String,
    locals: BTreeMap<String, Value>,
    nodes: Vec<UiNode>,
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
            active_demands: BTreeMap::new(),
            rendered: Vec::new(),
            next_command_id: 1,
            handlers: BTreeMap::new(),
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
            active_demands: snap.active_demands,
            rendered: snap.rendered,
            next_command_id: snap.next_command_id,
            handlers: BTreeMap::new(),
            pending_commands: BTreeMap::new(),
        };
        let mut dummy_demands = BTreeMap::new();
        let mut next_id = 1u32;
        let _ = vm.render_entry(&mut dummy_demands, &mut next_id);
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

    /// Core ABI 3: Dispatch an external InputEvent and produce UI patches, demand diffs, and commands.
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
                    let mut locals = bound.locals;
                    if let Some(param) = bound.param {
                        locals.insert(param, payload);
                    }
                    let _ = self.eval_chunk(
                        &bound.instance_path,
                        &bound.chunk,
                        &locals,
                        &mut commands,
                    );
                }
            }
            InputEvent::DataResult {
                demand_id,
                ok,
                value,
            } => {
                let qstate = if ok {
                    QueryState::Ready(value)
                } else {
                    QueryState::Failed(value.to_display_string())
                };
                self.source_cache.insert(demand_id, qstate);
            }
            InputEvent::CommandResult {
                command_id,
                ok,
                value: _,
            } => {
                if let Some((source, cmd_name)) = self.pending_commands.remove(&command_id) {
                    if ok {
                        let invalidates = self
                            .bundle
                            .sources
                            .iter()
                            .find(|s| s.name == source)
                            .and_then(|s| s.commands.iter().find(|c| c.name == cmd_name))
                            .map(|c| c.invalidates.clone())
                            .unwrap_or_default();

                        for (demand_id, active) in &self.active_demands {
                            if active.source == source && invalidates.contains(&active.query) {
                                // Transition Ready(v) -> Stale(v) so UI keeps showing previous data while refreshing!
                                if let Some(QueryState::Ready(old_val)) =
                                    self.source_cache.get(demand_id).cloned()
                                {
                                    self.source_cache
                                        .insert(demand_id.clone(), QueryState::Stale(old_val));
                                }
                                refreshes.push(DemandOp::Refresh {
                                    demand_id: demand_id.clone(),
                                    source: active.source.clone(),
                                    query: active.query.clone(),
                                    args: active.args.clone(),
                                });
                            }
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

    /// Core ABI 4: Serialize the entire VM state into a compact binary snapshot (.ysnap).
    pub fn snapshot(&self) -> Result<Vec<u8>, postcard::Error> {
        let snap = Snapshot {
            route: self.route.clone(),
            target: self.target.clone(),
            instance_state: self.instance_state.clone(),
            source_cache: self.source_cache.clone(),
            active_demands: self.active_demands.clone(),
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
        for s in &comp.states {
            let val = s
                .default
                .as_ref()
                .map(|c| self.eval_chunk(instance_path, c, locals, &mut dummy_cmds))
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
        let mut next_id = 1u32;
        self.handlers.clear();

        let new_tree = self.render_entry(&mut new_demands, &mut next_id);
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

        OutputBatch {
            patches,
            demands: demand_ops,
            commands,
        }
    }

    fn render_entry(
        &mut self,
        demands: &mut BTreeMap<String, ActiveDemand>,
        next_id: &mut u32,
    ) -> Vec<RenderedNode> {
        let entry_name = self.bundle.entry.clone();
        if let Some(comp) = self.bundle.get_component(&entry_name).cloned() {
            let locals = BTreeMap::new();
            self.ensure_instance_state(&comp, "root", &locals);
            self.render_nodes(&comp, "root", &comp.render, &locals, None, demands, next_id)
        } else {
            Vec::new()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_nodes(
        &mut self,
        comp: &ComponentDef,
        instance_path: &str,
        nodes: &[UiNode],
        locals: &BTreeMap<String, Value>,
        slot: Option<&SlotContext>,
        demands: &mut BTreeMap<String, ActiveDemand>,
        next_id: &mut u32,
    ) -> Vec<RenderedNode> {
        let mut out = Vec::new();
        for (idx, node) in nodes.iter().enumerate() {
            self.render_node(
                comp,
                instance_path,
                idx,
                node,
                locals,
                slot,
                demands,
                next_id,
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
        sibling_idx: usize,
        node: &UiNode,
        locals: &BTreeMap<String, Value>,
        slot: Option<&SlotContext>,
        demands: &mut BTreeMap<String, ActiveDemand>,
        next_id: &mut u32,
        out: &mut Vec<RenderedNode>,
    ) {
        let mut dummy_cmds = Vec::new();
        match node {
            UiNode::TextStatic(s) => {
                let id = alloc_id(next_id);
                out.push(RenderedNode::Text {
                    id,
                    text: s.clone(),
                });
            }
            UiNode::TextExpr(chunk) => {
                let id = alloc_id(next_id);
                let val = self.eval_chunk(instance_path, chunk, locals, &mut dummy_cmds);
                out.push(RenderedNode::Text {
                    id,
                    text: val.to_display_string(),
                });
            }
            UiNode::Element {
                tag,
                style_ref,
                attrs,
                events,
                children,
            } => {
                let id = alloc_id(next_id);
                let mut rendered_attrs = BTreeMap::new();
                let mut style_id = None;
                let mut style_props = BTreeMap::new();

                if let Some(sref) = style_ref {
                    if let Some(sdef) = comp.styles.iter().find(|s| s.name == sref.name) {
                        style_id = Some(sdef.class_name.clone());
                        let mut style_locals = locals.clone();
                        for (i, param) in sdef.params.iter().enumerate() {
                            let arg_val = sref
                                .args
                                .get(i)
                                .map(|c| self.eval_chunk(instance_path, c, locals, &mut dummy_cmds))
                                .or_else(|| param.default.clone())
                                .unwrap_or(Value::Null);
                            style_locals.insert(param.name.clone(), arg_val);
                        }
                        for prop in &sdef.props {
                            if let StyleValue::Dynamic(chunk) = &prop.value {
                                let v = self.eval_chunk(
                                    instance_path,
                                    chunk,
                                    &style_locals,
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
                                                chunk,
                                                &style_locals,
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
                    let val = self.eval_chunk(instance_path, &attr.value, locals, &mut dummy_cmds);
                    rendered_attrs.insert(attr.name.clone(), val.to_display_string());
                }

                let mut event_names = Vec::new();
                for ev in events {
                    event_names.push(ev.event.clone());
                    self.handlers.insert(
                        (id, ev.event.clone()),
                        BoundHandler {
                            instance_path: instance_path.to_string(),
                            param: ev.param.clone(),
                            locals: locals.clone(),
                            chunk: ev.handler.clone(),
                        },
                    );
                }

                let rendered_children = self.render_nodes(
                    comp,
                    instance_path,
                    children,
                    locals,
                    slot,
                    demands,
                    next_id,
                );
                out.push(RenderedNode::Element {
                    id,
                    tag: tag.clone(),
                    style_id,
                    style_props,
                    attrs: rendered_attrs,
                    events: event_names,
                    children: rendered_children,
                });
            }
            UiNode::When {
                source,
                query,
                args,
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
                    let val = self.eval_chunk(instance_path, chunk, locals, &mut dummy_cmds);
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

                let qstate = self
                    .source_cache
                    .get(&demand_id)
                    .cloned()
                    .unwrap_or(QueryState::Pending);

                match qstate {
                    QueryState::Pending => {
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            pending,
                            locals,
                            slot,
                            demands,
                            next_id,
                        );
                        out.append(&mut branch);
                    }
                    QueryState::Failed(err) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = failed_var {
                            sub_locals.insert(var.clone(), Value::String(err));
                        }
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            failed,
                            &sub_locals,
                            slot,
                            demands,
                            next_id,
                        );
                        out.append(&mut branch);
                    }
                    QueryState::Stale(val) => {
                        let mut sub_locals = locals.clone();
                        if !stale.is_empty() {
                            if let Some(var) = stale_var {
                                sub_locals.insert(var.clone(), val);
                            }
                            let mut branch = self.render_nodes(
                                comp,
                                instance_path,
                                stale,
                                &sub_locals,
                                slot,
                                demands,
                                next_id,
                            );
                            out.append(&mut branch);
                        } else {
                            // Gracefully fall back to Ready arm if no explicit Stale arm was written
                            if let Some(var) = ready_var {
                                sub_locals.insert(var.clone(), val);
                            }
                            let mut branch = self.render_nodes(
                                comp,
                                instance_path,
                                ready,
                                &sub_locals,
                                slot,
                                demands,
                                next_id,
                            );
                            out.append(&mut branch);
                        }
                    }
                    QueryState::Ready(val) => {
                        let mut sub_locals = locals.clone();
                        if let Some(var) = ready_var {
                            sub_locals.insert(var.clone(), val);
                        }
                        let mut branch = self.render_nodes(
                            comp,
                            instance_path,
                            ready,
                            &sub_locals,
                            slot,
                            demands,
                            next_id,
                        );
                        out.append(&mut branch);
                    }
                }
            }
            UiNode::WhenTarget { arms } => {
                let named_targets = self.bundle.targets.clone();
                for (pred, body) in arms {
                    if self.target.matches(pred, &named_targets) {
                        let mut rendered = self.render_nodes(
                            comp,
                            instance_path,
                            body,
                            locals,
                            slot,
                            demands,
                            next_id,
                        );
                        out.append(&mut rendered);
                        break;
                    }
                }
            }
            UiNode::For {
                item_var,
                list_expr,
                key_expr,
                body,
            } => {
                let list_val = self.eval_chunk(instance_path, list_expr, locals, &mut dummy_cmds);
                if let Value::List(items) = list_val {
                    for (idx, item) in items.into_iter().enumerate() {
                        let mut sub_locals = locals.clone();
                        sub_locals.insert(item_var.clone(), item);
                        let key_str = key_expr
                            .as_ref()
                            .map(|k| {
                                self.eval_chunk(instance_path, k, &sub_locals, &mut dummy_cmds)
                                    .to_display_string()
                            })
                            .unwrap_or_else(|| idx.to_string());
                        let child_path = format!("{}/for:{}", instance_path, key_str);
                        let mut rendered = self.render_nodes(
                            comp,
                            &child_path,
                            body,
                            &sub_locals,
                            slot,
                            demands,
                            next_id,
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
                let cond_val = self.eval_chunk(instance_path, cond, locals, &mut dummy_cmds);
                let branch = if cond_val.is_truthy() {
                    then_branch
                } else {
                    else_branch
                };
                let mut rendered = self.render_nodes(
                    comp,
                    instance_path,
                    branch,
                    locals,
                    slot,
                    demands,
                    next_id,
                );
                out.append(&mut rendered);
            }
            UiNode::ComponentRef {
                name,
                props,
                children,
            } => {
                if let Some(child_comp) = self.bundle.get_component(name).cloned() {
                    let child_path = format!("{}/{}#{}", instance_path, name, sibling_idx);
                    let mut child_locals = BTreeMap::new();
                    for prop_decl in &child_comp.properties {
                        if let Some(def) = &prop_decl.default {
                            let v = self.eval_chunk(instance_path, def, locals, &mut dummy_cmds);
                            child_locals.insert(prop_decl.name.clone(), v);
                        }
                    }
                    for (pname, pchunk) in props {
                        let v = self.eval_chunk(instance_path, pchunk, locals, &mut dummy_cmds);
                        child_locals.insert(pname.clone(), v);
                    }
                    self.ensure_instance_state(&child_comp, &child_path, &child_locals);

                    let slot_ctx = SlotContext {
                        comp: comp.clone(),
                        instance_path: instance_path.to_string(),
                        locals: locals.clone(),
                        nodes: children.clone(),
                    };
                    let mut rendered = self.render_nodes(
                        &child_comp,
                        &child_path,
                        &child_comp.render,
                        &child_locals,
                        Some(&slot_ctx),
                        demands,
                        next_id,
                    );
                    out.append(&mut rendered);
                }
            }
            UiNode::Slot => {
                if let Some(ctx) = slot {
                    let mut rendered = self.render_nodes(
                        &ctx.comp,
                        &ctx.instance_path,
                        &ctx.nodes,
                        &ctx.locals,
                        None,
                        demands,
                        next_id,
                    );
                    out.append(&mut rendered);
                }
            }
        }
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
        chunk: &Chunk,
        locals: &BTreeMap<String, Value>,
        commands: &mut Vec<CommandInvoke>,
    ) -> Value {
        let mut stack: Vec<Value> = Vec::new();
        let mut ip = 0usize;

        while ip < chunk.ops.len() {
            match &chunk.ops[ip] {
                Op::PushConst(v) => stack.push(v.clone()),
                Op::LoadVar(name) => {
                    let val = locals
                        .get(name)
                        .or_else(|| {
                            self.instance_state
                                .get(instance_path)
                                .and_then(|m| m.get(name))
                        })
                        .cloned()
                        .unwrap_or(Value::Null);
                    stack.push(val);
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
                        _ => Value::Int(0),
                    };
                    stack.push(res);
                }
                Op::Eq => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    stack.push(Value::Bool(a == b));
                }
                Op::Neq => {
                    let b = stack.pop().unwrap_or(Value::Null);
                    let a = stack.pop().unwrap_or(Value::Null);
                    stack.push(Value::Bool(a != b));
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
                Op::InvokeCommand {
                    source,
                    command,
                    arg_names,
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
                    self.pending_commands
                        .insert(cmd_id, (source.clone(), command.clone()));
                    commands.push(CommandInvoke {
                        command_id: cmd_id,
                        source: source.clone(),
                        command: command.clone(),
                        args,
                    });
                    stack.push(Value::Null);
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

fn alloc_id(next_id: &mut u32) -> u32 {
    let id = *next_id;
    *next_id += 1;
    id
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
            RenderedNode::Text { text: nt, .. },
        ) => {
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
                style_props: ostyle_props,
                attrs: oattrs,
                children: ochildren,
                ..
            },
            RenderedNode::Element {
                tag: ntag,
                style_id: nstyle_id,
                style_props: nstyle_props,
                attrs: nattrs,
                children: nchildren,
                ..
            },
        ) if otag == ntag && ostyle_id == nstyle_id => {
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

            let common = ochildren.len().min(nchildren.len());
            for i in 0..common {
                diff_node(&ochildren[i], &nchildren[i], patches);
            }
            if nchildren.len() > ochildren.len() {
                for child in &nchildren[common..] {
                    patches.push(Patch::AppendChild {
                        parent_id: *oid,
                        node: child.clone(),
                    });
                }
            } else if ochildren.len() > nchildren.len() {
                for child in &ochildren[common..] {
                    patches.push(Patch::RemoveNode {
                        node_id: child.id(),
                    });
                }
            }
        }
        (o, n) => {
            patches.push(Patch::ReplaceNode {
                node_id: o.id(),
                node: n.clone(),
            });
        }
    }
}
