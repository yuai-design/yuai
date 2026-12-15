use crate::ir::{Bundle, TestDef, TestStep};
use crate::ports::builtin_port;
use crate::protocol::{InputEvent, RenderedNode, Route, StreamDeliveryOp, Target};
use crate::value::Value;
use crate::vm::{make_demand_id, Vm};

#[derive(Debug, Clone)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

/// Execute all declarative `test "..." { ... }` blocks declared in a compiled `Bundle`.
pub fn run_bundle_tests(bundle: &Bundle) -> Vec<TestOutcome> {
    bundle
        .tests
        .iter()
        .map(|t| run_single_test(bundle, t))
        .collect()
}

fn run_single_test(bundle: &Bundle, test: &TestDef) -> TestOutcome {
    let mut vm: Option<Vm> = None;

    for (step_idx, step) in test.steps.iter().enumerate() {
        let res = match step {
            TestStep::Render {
                component,
                route,
                target,
            } => {
                let mut b = bundle.clone();
                if b.get_component(component).is_none() {
                    Err(format!("unknown component `{}`", component))
                } else {
                    b.entry = component.clone();
                    let rt = Route {
                        path: route.clone().unwrap_or_else(|| "/".into()),
                        params: Default::default(),
                    };
                    let tgt = match target.as_deref() {
                        Some(name) => b
                            .get_port(name)
                            .map(|p| Target {
                                port: p.name.clone(),
                                form: p.form.clone(),
                                scheme: "light".into(),
                                width: 1280,
                                capabilities: p.capabilities.clone(),
                                packs: Vec::new(),
                            })
                            .or_else(|| builtin_port(name).map(|p| p.sample_target))
                            .unwrap_or_default(),
                        None => Target::default(),
                    };
                    let (new_vm, _) = Vm::init_with_target(b, rt, tgt);
                    vm = Some(new_vm);
                    Ok(())
                }
            }
            TestStep::Expect { text } => {
                let Some(ref v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `expect`");
                };
                let visible = collect_visible_text(&v.rendered);
                if visible.contains(text) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected rendered text to contain {:?}, got:\n{}",
                        text, visible
                    ))
                }
            }
            TestStep::ExpectNot { text } => {
                let Some(ref v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `expect_not`");
                };
                let visible = collect_visible_text(&v.rendered);
                if !visible.contains(text) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected rendered text NOT to contain {:?}, got:\n{}",
                        text, visible
                    ))
                }
            }
            TestStep::ExpectRendersLte { max } => {
                let Some(ref v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `expect_renders`");
                };
                if v.stats.executed_component_renders <= *max {
                    Ok(())
                } else {
                    Err(format!(
                        "expected executed_component_renders <= {}, got {}",
                        max, v.stats.executed_component_renders
                    ))
                }
            }
            TestStep::Click { label } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `click`");
                };
                match find_clickable_by_label(&v.rendered, label) {
                    Some(node_id) => {
                        v.dispatch(InputEvent::UserEvent {
                            node_id,
                            event: "click".into(),
                            payload: Value::Null,
                        });
                        Ok(())
                    }
                    None => Err(format!(
                        "could not find clickable element matching {:?} in:\n{}",
                        label,
                        collect_visible_text(&v.rendered)
                    )),
                }
            }
            TestStep::Input { label, value } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `input`");
                };
                match find_input_by_label(&v.rendered, label) {
                    Some(node_id) => {
                        v.dispatch(InputEvent::UserEvent {
                            node_id,
                            event: "input".into(),
                            payload: Value::String(value.clone()),
                        });
                        Ok(())
                    }
                    None => Err(format!("could not find Input matching {:?}", label)),
                }
            }
            TestStep::Submit => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `submit`");
                };
                match find_node_with_event(&v.rendered, "submit") {
                    Some(node_id) => {
                        v.dispatch(InputEvent::UserEvent {
                            node_id,
                            event: "submit".into(),
                            payload: Value::Null,
                        });
                        Ok(())
                    }
                    None => Err("could not find element with onSubmit handler".into()),
                }
            }
            TestStep::Shortcut { spec } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `shortcut`");
                };
                let lid = v
                    .active_listeners
                    .iter()
                    .find(|(_, l)| l.kind == "shortcut" && l.spec.as_deref() == Some(spec.as_str()))
                    .map(|(id, _)| id.clone());
                match lid {
                    Some(listener_id) => {
                        v.dispatch(InputEvent::HostEvent {
                            listener_id,
                            payload: Value::Null,
                        });
                        Ok(())
                    }
                    None => Err(format!("no active shortcut listener for {:?}", spec)),
                }
            }
            TestStep::Provide {
                source,
                query,
                args,
                ok,
                value,
            } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `provide`");
                };
                let demand_id = make_demand_id(source, query, args);
                v.dispatch(InputEvent::DataResult {
                    demand_id,
                    ok: *ok,
                    value: value.clone(),
                });
                Ok(())
            }
            TestStep::Stream {
                source,
                stream,
                args,
                value,
            } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `stream`");
                };
                let demand_id = make_demand_id(source, stream, args);
                v.dispatch(InputEvent::StreamDelta {
                    demand_id,
                    op: StreamDeliveryOp::Append,
                    value: value.clone(),
                });
                Ok(())
            }
            TestStep::Reply {
                source,
                command,
                ok,
                value,
            } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `reply`");
                };
                let pending = v
                    .pending_command_list()
                    .into_iter()
                    .rev()
                    .find(|(_, s, c)| s == source && c == command);
                match pending {
                    Some((command_id, _, _)) => {
                        v.dispatch(InputEvent::CommandResult {
                            command_id,
                            ok: *ok,
                            value: value.clone(),
                        });
                        Ok(())
                    }
                    None => Err(format!(
                        "no pending command `{}.{}` to reply to",
                        source, command
                    )),
                }
            }
            TestStep::Navigate { path } => {
                let Some(ref mut v) = vm else {
                    return fail(test, step_idx, "must call `render <Component>` before `navigate`");
                };
                v.dispatch(InputEvent::RouteChanged {
                    route: Route {
                        path: path.clone(),
                        params: Default::default(),
                    },
                });
                Ok(())
            }
        };

        if let Err(msg) = res {
            return fail(test, step_idx, &msg);
        }
    }

    TestOutcome {
        name: test.name.clone(),
        passed: true,
        error: None,
    }
}

fn fail(test: &TestDef, step_idx: usize, msg: &str) -> TestOutcome {
    TestOutcome {
        name: test.name.clone(),
        passed: false,
        error: Some(format!("step {}: {}", step_idx + 1, msg)),
    }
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
