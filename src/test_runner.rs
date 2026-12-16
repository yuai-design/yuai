use crate::ir::*;
use crate::ports::{builtin_port, PortCapabilities};
use crate::protocol::*;
use crate::value::Value;
use crate::vm::{inspection::Node, Vm};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

pub fn run_bundle_tests(bundle: &Bundle) -> Vec<TestOutcome> {
    bundle
        .tests
        .iter()
        .map(|test| {
            let name = match &test.subject {
                Some(c) => format!("{c}::{}", test.name),
                None => test.name.clone(),
            };
            let error = run(bundle, test).err();
            TestOutcome {
                name,
                passed: error.is_none(),
                error,
            }
        })
        .collect()
}

pub(crate) fn profile(b: &Bundle, name: Option<&str>, packs: &[String]) -> Result<Target, String> {
    let Some(name) = name else {
        return if packs.is_empty() {
            Ok(Target::default())
        } else {
            Err("packs require an explicit target".into())
        };
    };
    let mut port = match b.get_port(name) {
        Some(p) if p.is_pack() => return Err(format!("{name} is a pack, not a target")),
        Some(p) => PortCapabilities::from_port_def(p),
        None => builtin_port(name).ok_or_else(|| format!("unknown target {name}"))?,
    };
    for pack in packs {
        let def = b
            .get_port(pack)
            .filter(|p| p.is_pack())
            .ok_or_else(|| format!("unknown pack {pack}"))?;
        port.attach_pack(def)?;
    }
    Ok(port.sample_target)
}

// A test mount goes through ordinary component invocation, including defaults,
// forwarding, slots and events. This wrapper exists only in the session's copy.
fn mount_node(b: &Bundle, p: &TestPattern) -> UiNode {
    if let Some(s) = &p.text {
        return UiNode::TextStatic(s.clone());
    }
    let children = p.children.iter().map(|c| mount_node(b, c)).collect();
    if p.name == "Slot" {
        return UiNode::SlotFill {
            name: p
                .props
                .get("name")
                .map(Value::to_display_string)
                .unwrap_or_default(),
            children,
        };
    }
    let mut styles = p.styles.iter().map(|s| StyleRef {
        name: s.clone(),
        args: vec![],
    });
    let style_ref = styles.next();
    let extra_styles = styles.collect();
    let props = p.props.iter().map(|(k, v)| {
        (
            k.clone(),
            Chunk {
                ops: vec![Op::PushConst(v.clone())],
            },
        )
    });
    if b.get_component(&p.name).is_some() || b.get_widget(&p.name).is_some() {
        UiNode::ComponentRef {
            name: p.name.clone(),
            props: props.collect(),
            events: vec![],
            style_ref,
            extra_styles,
            children,
        }
    } else {
        UiNode::Element {
            tag: p.name.clone(),
            attrs: props
                .map(|(name, value)| AttrBinding { name, value })
                .collect(),
            events: vec![],
            style_ref,
            extra_styles,
            children,
        }
    }
}

fn run(b: &Bundle, test: &TestDef) -> Result<(), String> {
    let mut session: Option<TestSession> = None;
    for (i, step) in test.steps.iter().enumerate() {
        let result = (|| {
            use TestStep::*;
            match step {
                Mount {
                    root,
                    target,
                    route,
                    packs,
                } => {
                    let mut bundle = b.clone();
                    bundle.entry = "$test".into();
                    bundle.components.push(ComponentDef {
                        name: bundle.entry.clone(),
                        properties: vec![],
                        states: vec![],
                        derived: vec![],
                        events: vec![],
                        functions: vec![],
                        styles: vec![],
                        render: vec![mount_node(b, root)],
                    });
                    session = Some(TestSession::new(
                        bundle,
                        route,
                        profile(b, target.as_deref(), packs)?,
                        false,
                        test.subject.as_deref(),
                    ));
                }
                Render {
                    component,
                    target,
                    route,
                } => {
                    let mut bundle = b.clone();
                    if b.get_component(component).is_none() {
                        return Err(format!("unknown component {component}"));
                    }
                    bundle.entry = component.clone();
                    session = Some(TestSession::new(
                        bundle,
                        route,
                        profile(b, target.as_deref(), &[])?,
                        true,
                        None,
                    ));
                }
                Check {
                    observation: TestObservation::Function(name, args, expected),
                    negative,
                } => {
                    let actual =
                        Vm::test_function(b, test.subject.as_deref().unwrap_or(""), name, args);
                    if (actual == *expected) == *negative {
                        return Err(format!(
                            "{name}({args:?}) returned {actual:?}, expected {}{expected:?}",
                            if *negative { "not " } else { "" }
                        ));
                    }
                }
                _ => session
                    .as_mut()
                    .ok_or("render a component first")?
                    .step(step, &mut vec![])?,
            }
            Ok(())
        })();
        result.map_err(|e: String| format!("step {}: {e}", i + 1))?;
    }
    Ok(())
}

struct TestSession {
    vm: Vm,
    queries: BTreeSet<String>,
    pending: BTreeMap<u32, CommandInvoke>,
    legacy: bool,
    subject: Option<String>,
}

impl TestSession {
    fn new(
        b: Bundle,
        route: &Option<String>,
        target: Target,
        legacy: bool,
        subject: Option<&str>,
    ) -> Self {
        let route = Route {
            path: route.clone().unwrap_or_else(|| "/".into()),
            params: Default::default(),
        };
        let (vm, batch) = Vm::inspected(b, route, target);
        let mut s = Self {
            vm,
            queries: BTreeSet::new(),
            pending: BTreeMap::new(),
            legacy,
            subject: subject.map(str::to_owned),
        };
        s.observe(batch);
        s
    }
    fn observe(&mut self, batch: OutputBatch) {
        for d in batch.demands {
            match d {
                DemandOp::Subscribe {
                    kind: DemandKind::Query,
                    demand_id,
                    ..
                }
                | DemandOp::Refresh { demand_id, .. } => {
                    self.queries.insert(demand_id);
                }
                DemandOp::Unsubscribe { demand_id } => {
                    self.queries.remove(&demand_id);
                }
                _ => {}
            }
        }
        for c in batch.commands {
            self.pending.insert(c.command_id, c);
        }
    }
    fn dispatch(&mut self, event: InputEvent) {
        let batch = self.vm.dispatch(event);
        self.observe(batch)
    }
    fn demand(&self, c: &TestCall) -> Option<(&str, DemandKind)> {
        self.vm
            .active_demands
            .iter()
            .find(|(id, d)| {
                d.source == c.source
                    && d.query == c.op
                    && d.args == c.args
                    && (d.kind == DemandKind::Stream || self.queries.contains(*id))
            })
            .map(|(id, d)| (id.as_str(), d.kind))
    }
    fn commands(&self, c: &TestCall) -> Vec<u32> {
        self.pending
            .values()
            .filter(|v| v.source == c.source && v.command == c.op && v.args == c.args)
            .map(|v| v.command_id)
            .collect()
    }
    fn deliver(
        &mut self,
        c: &TestCall,
        ok: bool,
        value: Value,
        delivery: Option<StreamDeliveryOp>,
    ) -> Result<(), String> {
        if let Some((id, kind)) = self.demand(c) {
            let demand_id = id.to_owned();
            // Legacy suites retry a failed read on the same subscription.
            if ok || !self.legacy {
                self.queries.remove(&demand_id);
            }
            if kind == DemandKind::Stream && ok {
                self.dispatch(InputEvent::StreamDelta {
                    demand_id,
                    // A bare item replaces the raw value. Window/collect still accumulate
                    // scalar deliveries. Append is explicitly a list update on the wire.
                    op: delivery.unwrap_or_default(),
                    value,
                });
            } else {
                self.dispatch(InputEvent::DataResult {
                    demand_id,
                    ok,
                    value,
                })
            }
            return Ok(());
        }
        let ids = self.commands(c);
        match ids.as_slice() {
            [command_id] => {
                self.pending.remove(command_id);
                self.dispatch(InputEvent::CommandResult { command_id: *command_id, ok, value });
                Ok(())
            }
            [] => Err(format!(
                "no outstanding request for {}.{}({:?}); check arguments or missing invalidation/refresh. Active: {:?}; pending: {:?}",
                c.source, c.op, c.args, self.vm.active_demands, self.pending
            )),
            _ => Err(format!(
                "ambiguous {}.{}: {} identical pending commands {ids:?}", c.source, c.op, ids.len()
            )),
        }
    }

    fn scope(&self, scopes: &[&TestPattern]) -> Result<&[Node], String> {
        let mut nodes = self.vm.inspect();
        for p in scopes {
            nodes = &self.unique(nodes, p)?.children;
        }
        Ok(nodes)
    }
    fn matches(&self, node: &Node, p: &TestPattern) -> bool {
        if node.name != p.name
            || node.text != p.text
            || !p
                .props
                .iter()
                .all(|(k, v)| node.props.get(k).is_some_and(|actual| partial(actual, v)))
        {
            return false;
        }
        for style in &p.styles {
            let class = self
                .subject
                .as_deref()
                .and_then(|s| self.vm.bundle.get_component(s))
                .and_then(|c| self.vm.bundle.resolve_style(c, style));
            if !node.styles.iter().any(|id| {
                class.map_or_else(
                    || {
                        self.vm
                            .bundle
                            .find_style(id)
                            .is_some_and(|s| s.name == *style)
                    },
                    |s| s.class_name == *id,
                )
            }) {
                return false;
            }
        }
        if p.children.is_empty() {
            return true;
        }
        let mut descendants = vec![];
        flatten(&node.children, &mut descendants);
        let mut iter = descendants.into_iter();
        p.children
            .iter()
            .all(|child| iter.any(|n| self.matches(n, child)))
    }
    fn find<'a>(&self, nodes: &'a [Node], p: &TestPattern) -> Vec<&'a Node> {
        let mut found = vec![];
        flatten(nodes, &mut found);
        found.retain(|n| self.matches(n, p));
        found
    }
    fn unique<'a>(&self, nodes: &'a [Node], p: &TestPattern) -> Result<&'a Node, String> {
        let found = self.find(nodes, p);
        if let [n] = found.as_slice() {
            Ok(n)
        } else {
            Err(format!(
                "expected exactly one <{} {:?}>, found {}. Closest paths:\n{}",
                p.name,
                p.props,
                found.len(),
                paths(nodes, p)
            ))
        }
    }
    fn step<'a>(
        &mut self,
        step: &'a TestStep,
        scopes: &mut Vec<&'a TestPattern>,
    ) -> Result<(), String> {
        use TestStep::*;
        let nodes = self.scope(scopes)?;
        match step {
            Within(p, body) => {
                self.unique(nodes, p)?;
                scopes.push(p);
                for (i, child) in body.iter().enumerate() {
                    self.step(child, scopes).map_err(|e| {
                        format!("within <{} {:?}>, step {}: {e}", p.name, p.props, i + 1)
                    })?;
                }
                scopes.pop();
            }
            Send(event, args, p) => {
                let node = self.unique(nodes, p)?.clone();
                let batch = self.vm.send_test_event(&node, event, args)?;
                self.observe(batch);
            }
            Check {
                observation,
                negative,
            } => {
                let (pass, details) = match observation {
                    TestObservation::Pattern(p, count) => {
                        let n = self.find(nodes, p).len();
                        if count.map_or(n > 0, |c| c == n) != *negative {
                            return Ok(());
                        }
                        return Err(format!(
                            "expected {}<{} {:?}> count {}, found {n}. Closest paths:\n{}",
                            if *negative { "not " } else { "" },
                            p.name,
                            p.props,
                            count.map_or_else(|| ">= 1".to_owned(), |c| c.to_string()),
                            paths(nodes, p)
                        ));
                    }
                    TestObservation::Request(c) => (
                        self.demand(c).is_some() || !self.commands(c).is_empty(),
                        format!(
                            "outstanding queries {:?}, active {:?}, pending {:?}",
                            self.queries, self.vm.active_demands, self.pending
                        ),
                    ),
                    TestObservation::Event(name, args) => (
                        self.vm
                            .emissions()
                            .iter()
                            .any(|(e, a)| e.eq_ignore_ascii_case(name) && a == args),
                        format!("emitted {:?}", self.vm.emissions()),
                    ),
                    TestObservation::Function(name, args, v) => {
                        let actual = Vm::test_function(
                            &self.vm.bundle,
                            self.subject.as_deref().unwrap_or(""),
                            name,
                            args,
                        );
                        (actual == *v, format!("got {actual:?}"))
                    }
                };
                if pass == *negative {
                    return Err(format!(
                        "expected {}{observation:?}, {details}",
                        if *negative { "not " } else { "" }
                    ));
                }
            }
            Expect { text } | ExpectNot { text } => {
                let mut all = vec![];
                flatten(nodes, &mut all);
                let found = if self.legacy && scopes.is_empty() {
                    collect_visible_text(&self.vm.rendered).contains(text)
                } else {
                    all.iter().any(|n| n.text.as_ref() == Some(text))
                };
                if found == matches!(step, ExpectNot { .. }) {
                    return Err(format!(
                        "failed {step:?}; rendered text: {:?}",
                        all.iter()
                            .filter_map(|n| n.text.as_ref())
                            .collect::<Vec<_>>()
                    ));
                }
            }
            Deliver {
                call,
                value,
                ok,
                delivery,
            } => self.deliver(call, *ok, value.clone(), *delivery)?,
            SetTarget(name, packs) => self.dispatch(InputEvent::TargetChanged {
                target: profile(&self.vm.bundle, Some(name), packs)?,
            }),
            Navigate { path } => self.dispatch(InputEvent::RouteChanged {
                route: Route {
                    path: path.clone(),
                    params: Default::default(),
                },
            }),
            Shortcut { spec } => {
                let ids: Vec<_> = self
                    .vm
                    .active_listeners
                    .iter()
                    .filter(|(_, l)| l.kind == "shortcut" && l.spec.as_ref() == Some(spec))
                    .map(|(id, _)| id.clone())
                    .collect();
                let [id] = ids.as_slice() else {
                    return Err(format!("expected one shortcut {spec}, found {}", ids.len()));
                };
                self.dispatch(InputEvent::HostEvent {
                    listener_id: id.clone(),
                    payload: Value::Null,
                })
            }
            // Compatibility statements for pre-pattern test suites.
            Click { .. } | Input { .. } | Submit => {
                let tree = &self.vm.rendered;
                let (event, id, payload) = match step {
                    Click { label } => ("click", find_clickable_by_label(tree, label), Value::Null),
                    Input { label, value } => (
                        "input",
                        find_input_by_label(tree, label),
                        Value::String(value.clone()),
                    ),
                    _ => ("submit", find_node_with_event(tree, "submit"), Value::Null),
                };
                self.dispatch(InputEvent::UserEvent {
                    node_id: id.ok_or_else(|| format!("no target for {step:?}"))?,
                    event: event.into(),
                    payload,
                });
            }
            Provide {
                source,
                query,
                args,
                ok,
                value,
            } => self.deliver(
                &TestCall {
                    source: source.clone(),
                    op: query.clone(),
                    args: args.clone(),
                },
                *ok,
                value.clone(),
                None,
            )?,
            Stream {
                source,
                stream,
                args,
                value,
            } => self.deliver(
                &TestCall {
                    source: source.clone(),
                    op: stream.clone(),
                    args: args.clone(),
                },
                true,
                value.clone(),
                Some(StreamDeliveryOp::Append),
            )?,
            Reply {
                source,
                command,
                ok,
                value,
            } => {
                let command_id = self
                    .pending
                    .values()
                    .rev()
                    .find(|c| c.source == *source && c.command == *command)
                    .ok_or_else(|| format!("no pending command {source}.{command}"))?
                    .command_id;
                self.pending.remove(&command_id);
                self.dispatch(InputEvent::CommandResult {
                    command_id,
                    ok: *ok,
                    value: value.clone(),
                })
            }
            ExpectRendersLte { max } => {
                if self.vm.stats.executed_component_renders > *max {
                    return Err(format!(
                        "expected <= {max} renders, got {}",
                        self.vm.stats.executed_component_renders
                    ));
                }
            }
            Mount { .. } | Render { .. } => return Err("cannot render inside within".into()),
        }
        Ok(())
    }
}

fn partial(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Map(a), Value::Map(e)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|x| partial(x, v))),
        (Value::List(a), Value::List(e)) => {
            a.len() == e.len() && a.iter().zip(e).all(|(x, y)| partial(x, y))
        }
        _ => actual == expected,
    }
}
fn flatten<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
    for n in nodes {
        out.push(n);
        flatten(&n.children, out)
    }
}
fn paths(nodes: &[Node], p: &TestPattern) -> String {
    fn walk(
        nodes: &[Node],
        prefix: &str,
        p: &TestPattern,
        exact: &mut Vec<String>,
        other: &mut Vec<String>,
    ) {
        for n in nodes {
            if n.text.is_some() {
                continue;
            }
            let summary = n
                .props
                .iter()
                .filter(|(_, v)| !matches!(v, Value::Null))
                .map(|(k, v)| format!("{k}={v:?}"))
                .collect::<Vec<_>>()
                .join(" ");
            let path = format!("{prefix}<{} {}>", n.name, summary);
            if p.name == n.name {
                exact.push(path.clone())
            } else if other.len() < 6 {
                other.push(path.clone())
            }
            if exact.len() >= 8 {
                return;
            }
            walk(&n.children, &format!("{path} / "), p, exact, other)
        }
    }
    let (mut exact, mut other) = (vec![], vec![]);
    walk(nodes, "", p, &mut exact, &mut other);
    if exact.is_empty() { other } else { exact }.join("\n")
}
fn collect_visible_text(nodes: &[RenderedNode]) -> String {
    let mut parts = Vec::new();
    for n in nodes {
        collect_node_text(n, &mut parts);
    }
    parts.join(" ")
}

fn collect_node_text(node: &RenderedNode, out: &mut Vec<String>) {
    match node {
        RenderedNode::Text { text, .. } => {
            if !text.is_empty() {
                out.push(text.clone());
            }
        }
        RenderedNode::Element { children, .. } => {
            for c in children {
                collect_node_text(c, out);
            }
        }
    }
}

fn find_clickable_by_label(nodes: &[RenderedNode], label: &str) -> Option<u32> {
    for n in nodes {
        if let RenderedNode::Element {
            id,
            attrs,
            events,
            children,
            ..
        } = n
        {
            if events.iter().any(|e| e == "click") {
                let text = collect_visible_text(children);
                let a11y = attrs.get("a11y-label").map(String::as_str).unwrap_or("");
                if text.contains(label) || a11y.contains(label) {
                    return Some(*id);
                }
            }
            if let Some(found) = find_clickable_by_label(children, label) {
                return Some(found);
            }
        }
    }
    None
}

fn find_input_by_label(nodes: &[RenderedNode], label: &str) -> Option<u32> {
    for n in nodes {
        if let RenderedNode::Element {
            id,
            tag,
            attrs,
            events,
            children,
            ..
        } = n
        {
            if (tag == "Input" || events.iter().any(|e| e == "input"))
                && (label.is_empty()
                    || attrs
                        .get("placeholder")
                        .map(|s| s.contains(label))
                        .unwrap_or(false)
                    || attrs
                        .get("a11y-label")
                        .map(|s| s.contains(label))
                        .unwrap_or(false)
                    || attrs
                        .get("name")
                        .map(|s| s.contains(label))
                        .unwrap_or(false))
            {
                return Some(*id);
            }
            if let Some(found) = find_input_by_label(children, label) {
                return Some(found);
            }
        }
    }
    None
}

fn find_node_with_event(nodes: &[RenderedNode], event_name: &str) -> Option<u32> {
    for n in nodes {
        if let RenderedNode::Element {
            id,
            events,
            children,
            ..
        } = n
        {
            if events.iter().any(|e| e == event_name) {
                return Some(*id);
            }
            if let Some(found) = find_node_with_event(children, event_name) {
                return Some(found);
            }
        }
    }
    None
}
