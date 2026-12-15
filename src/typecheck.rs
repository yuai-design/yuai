use crate::ir::*;
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeError {
    pub message: String,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "type error: {}", self.message)
    }
}

impl std::error::Error for TypeError {}

/// Compile-time structural typechecker for a compiled `Bundle`.
/// Verifies sources, queries/streams/commands, invalidation targets, component refs, props, and styles.
pub fn typecheck(bundle: &Bundle) -> Result<(), Vec<TypeError>> {
    let mut errors = Vec::new();

    // 1. Validate source `invalidates` clauses reference real queries/streams on that source
    for src in &bundle.sources {
        let valid_targets: BTreeSet<&str> = src
            .queries
            .iter()
            .chain(src.streams.iter())
            .map(|q| q.name.as_str())
            .collect();
        for cmd in &src.commands {
            for inv in &cmd.invalidates {
                if !valid_targets.contains(inv.as_str()) {
                    errors.push(TypeError {
                        message: format!(
                            "command `{}.{}` invalidates unknown query/stream `{}`",
                            src.name, cmd.name, inv
                        ),
                    });
                }
            }
        }
    }

    // 2. Validate top-level pure helper functions (no state mutation or command invocation)
    for func in &bundle.functions {
        check_pure_function(&func.name, &func.body, &mut errors);
    }

    // 3. Validate components and widgets
    for comp in &bundle.components {
        let derived_names: BTreeSet<&str> = comp.derived.iter().map(|d| d.name.as_str()).collect();
        for func in &comp.functions {
            check_pure_function(
                &format!("{}.{}", comp.name, func.name),
                &func.body,
                &mut errors,
            );
        }
        for st in &comp.states {
            if let Some(ch) = &st.default {
                check_state_init_chunk(bundle, comp, &st.name, ch, &mut errors);
            }
        }
        for d in &comp.derived {
            if let Some(ch) = &d.default {
                check_render_chunk(bundle, comp, ch, &mut errors);
            }
        }
        check_ui_nodes(bundle, comp, &derived_names, &comp.render, &mut errors);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_ui_nodes(
    bundle: &Bundle,
    comp: &ComponentDef,
    derived_names: &BTreeSet<&str>,
    nodes: &[UiNode],
    errors: &mut Vec<TypeError>,
) {
    for node in nodes {
        match node {
            UiNode::TextExpr(ch) => {
                check_render_chunk(bundle, comp, ch, errors);
            }
            UiNode::Element {
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
                ..
            } => {
                for sref in style_ref.iter().chain(extra_styles.iter()) {
                    match comp.styles.iter().find(|s| s.name == sref.name) {
                        None => errors.push(TypeError {
                            message: format!(
                                "component `{}` references undefined style `::{}`",
                                comp.name, sref.name
                            ),
                        }),
                        Some(sdef) => {
                            let required = sdef.params.iter().filter(|p| p.default.is_none()).count();
                            if sref.args.len() < required || sref.args.len() > sdef.params.len() {
                                errors.push(TypeError {
                                    message: format!(
                                        "style `::{}` in `{}` expects {}..={} args, got {}",
                                        sref.name,
                                        comp.name,
                                        required,
                                        sdef.params.len(),
                                        sref.args.len()
                                    ),
                                });
                            }
                        }
                    }
                    for arg in &sref.args {
                        check_render_chunk(bundle, comp, arg, errors);
                    }
                }
                for a in attrs {
                    check_render_chunk(bundle, comp, &a.value, errors);
                }
                for ev in events {
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, children, errors);
            }
            UiNode::When {
                source,
                query,
                args,
                pending,
                failed,
                stale,
                ready,
                ..
            } => {
                check_demand_target(
                    bundle,
                    comp,
                    source,
                    query,
                    args.iter().map(|(k, _)| k.as_str()).collect(),
                    errors,
                );
                for (_, a) in args {
                    check_render_chunk(bundle, comp, a, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, pending, errors);
                check_ui_nodes(bundle, comp, derived_names, failed, errors);
                check_ui_nodes(bundle, comp, derived_names, stale, errors);
                check_ui_nodes(bundle, comp, derived_names, ready, errors);
            }
            UiNode::WhenValue { expr, arms } => {
                // Detect old global `when Source.command { ... }` pattern and guide user to Signal binding
                if let [Op::LoadVar(src), Op::GetField(member)] = expr.ops.as_slice() {
                    if let Some(src_def) = bundle.sources.iter().find(|s| s.name == *src) {
                        if src_def.commands.iter().any(|c| c.name == *member) {
                            errors.push(TypeError {
                                message: format!(
                                    "cannot observe command `{}.{}` globally; bind it to a signal instead (e.g. `signal s = Idle`, `s = {}.{}(...)`, then `when s {{ ... }}`)",
                                    src, member, src, member
                                ),
                            });
                        }
                    }
                }
                check_render_chunk(bundle, comp, expr, errors);
                for (_, body) in arms {
                    check_ui_nodes(bundle, comp, derived_names, body, errors);
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    check_ui_nodes(bundle, comp, derived_names, body, errors);
                }
            }
            UiNode::Let { value, body, .. } => {
                check_render_chunk(bundle, comp, value, errors);
                check_ui_nodes(bundle, comp, derived_names, body, errors);
            }
            UiNode::For {
                list_expr,
                key_expr,
                body,
                ..
            } => {
                check_render_chunk(bundle, comp, list_expr, errors);
                if let Some(k) = key_expr {
                    check_render_chunk(bundle, comp, k, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, body, errors);
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                check_render_chunk(bundle, comp, cond, errors);
                check_ui_nodes(bundle, comp, derived_names, then_branch, errors);
                check_ui_nodes(bundle, comp, derived_names, else_branch, errors);
            }
            UiNode::ComponentRef {
                name,
                props,
                events,
                children,
            } => {
                if let Some(target_comp) = bundle.get_component(name) {
                    check_props_list("component", name, &target_comp.properties, props, errors);
                } else if let Some(target_widget) = bundle.get_widget(name) {
                    check_props_list("widget", name, &target_widget.properties, props, errors);
                } else {
                    errors.push(TypeError {
                        message: format!(
                            "component `{}` references undefined component or widget `<{}>`",
                            comp.name, name
                        ),
                    });
                }
                for (_, p) in props {
                    check_render_chunk(bundle, comp, p, errors);
                }
                for ev in events {
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, children, errors);
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, errors);
                }
            }
            UiNode::SlotFill { children, .. } => {
                check_ui_nodes(bundle, comp, derived_names, children, errors)
            }
            UiNode::Slot { .. } | UiNode::TextStatic(_) => {}
        }
    }
}

fn check_demand_target(
    bundle: &Bundle,
    comp: &ComponentDef,
    source: &str,
    query: &str,
    arg_names: Vec<&str>,
    errors: &mut Vec<TypeError>,
) {
    match bundle.sources.iter().find(|s| s.name == source) {
        None => errors.push(TypeError {
            message: format!(
                "component `{}` queries unknown source `{}`",
                comp.name, source
            ),
        }),
        Some(src_def) => {
            let qdef = src_def
                .queries
                .iter()
                .chain(src_def.streams.iter())
                .find(|q| q.name == query);
            match qdef {
                None => errors.push(TypeError {
                    message: format!("source `{}` has no query or stream named `{}`", source, query),
                }),
                Some(qdef) => {
                    check_named_args(
                        &format!("{}.{}", source, query),
                        &qdef.params,
                        arg_names,
                        errors,
                    );
                }
            }
        }
    }
}

fn check_state_init_chunk(
    bundle: &Bundle,
    comp: &ComponentDef,
    state_name: &str,
    chunk: &Chunk,
    errors: &mut Vec<TypeError>,
) {
    for op in &chunk.ops {
        match op {
            Op::InvokeCommand {
                source, command, ..
            } => errors.push(TypeError {
                message: format!(
                    "component `{}` cannot invoke command `{}.{}` in initializer of `{}`",
                    comp.name, source, command, state_name
                ),
            }),
            Op::CreateDemand { source, query, .. } => errors.push(TypeError {
                message: format!(
                    "signal `{}` in `{}` uses `=` (one-time state), but `{}.{}` is a reactive source; use `signal {} => {}.{}(...)` instead",
                    state_name, comp.name, source, query, state_name, source, query
                ),
            }),
            _ => {}
        }
    }
    let _ = bundle;
}

fn check_render_chunk(
    bundle: &Bundle,
    comp: &ComponentDef,
    chunk: &Chunk,
    errors: &mut Vec<TypeError>,
) {
    for op in &chunk.ops {
        match op {
            Op::InvokeCommand {
                source, command, ..
            } => errors.push(TypeError {
                message: format!(
                    "component `{}` cannot invoke command `{}.{}` during render (move it into an event handler)",
                    comp.name, source, command
                ),
            }),
            Op::StoreState(var) | Op::StoreStateIndex(var) => errors.push(TypeError {
                message: format!(
                    "component `{}` cannot mutate state `{}` during render",
                    comp.name, var
                ),
            }),
            Op::CreateDemand {
                source,
                query,
                arg_names,
                ..
            } => {
                check_demand_target(
                    bundle,
                    comp,
                    source,
                    query,
                    arg_names.iter().map(|s| s.as_str()).collect(),
                    errors,
                );
            }
            _ => {}
        }
    }
}

fn check_pure_function(name: &str, chunk: &Chunk, errors: &mut Vec<TypeError>) {
    for op in &chunk.ops {
        match op {
            Op::StoreState(var) | Op::StoreStateIndex(var) => errors.push(TypeError {
                message: format!("pure function `{}` cannot mutate state `{}`", name, var),
            }),
            Op::InvokeCommand {
                source, command, ..
            } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot invoke command `{}.{}`",
                    name, source, command
                ),
            }),
            Op::CreateDemand { source, query, .. } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot subscribe to source `{}.{}`",
                    name, source, query
                ),
            }),
            _ => {}
        }
    }
}

fn check_props_list(
    kind: &str,
    name: &str,
    declared: &[StateDecl],
    provided: &[(String, Chunk)],
    errors: &mut Vec<TypeError>,
) {
    let valid_props: BTreeSet<&str> = declared.iter().map(|p| p.name.as_str()).collect();
    for (pname, _) in provided {
        if !valid_props.contains(pname.as_str()) {
            errors.push(TypeError {
                message: format!("{} `<{}>` has no property named `{}`", kind, name, pname),
            });
        }
    }
    for prop_decl in declared {
        if prop_decl.default.is_none() && !provided.iter().any(|(k, _)| k == &prop_decl.name) {
            errors.push(TypeError {
                message: format!(
                    "{} `<{}>` is missing required property `{}`",
                    kind, name, prop_decl.name
                ),
            });
        }
    }
}

fn check_handler_chunk(
    bundle: &Bundle,
    comp: &ComponentDef,
    derived_names: &BTreeSet<&str>,
    chunk: &Chunk,
    errors: &mut Vec<TypeError>,
) {
    for op in &chunk.ops {
        match op {
            Op::StoreState(var) | Op::StoreStateIndex(var) => {
                if derived_names.contains(var.as_str()) {
                    errors.push(TypeError {
                        message: format!(
                            "cannot assign to derived signal `{}` in `{}` (declared with `=>`)",
                            var, comp.name
                        ),
                    });
                }
            }
            Op::CreateDemand { source, query, .. } => {
                errors.push(TypeError {
                    message: format!(
                        "cannot subscribe to query/stream `{}.{}` inside an event handler in `{}` (declare it with `signal` or `let` during render)",
                        source, query, comp.name
                    ),
                });
            }
            Op::InvokeCommand {
                source,
                command,
                arg_names,
                ok_chunk,
                err_chunk,
                ..
            } => {
                match bundle.sources.iter().find(|s| s.name == *source) {
                    None => errors.push(TypeError {
                        message: format!(
                            "component `{}` invokes command on unknown source `{}`",
                            comp.name, source
                        ),
                    }),
                    Some(src_def) => match src_def.commands.iter().find(|c| c.name == *command) {
                        None => errors.push(TypeError {
                            message: format!(
                                "source `{}` has no command named `{}`",
                                source, command
                            ),
                        }),
                        Some(cdef) => {
                            check_named_args(
                                &format!("{}.{}", source, command),
                                &cdef.params,
                                arg_names.iter().map(|s| s.as_str()).collect(),
                                errors,
                            );
                        }
                    },
                }
                if let Some(ok_c) = ok_chunk {
                    check_handler_chunk(bundle, comp, derived_names, ok_c, errors);
                }
                if let Some(err_c) = err_chunk {
                    check_handler_chunk(bundle, comp, derived_names, err_c, errors);
                }
            }
            _ => {}
        }
    }
}

fn check_named_args(
    label: &str,
    params: &[ParamDef],
    provided: Vec<&str>,
    errors: &mut Vec<TypeError>,
) {
    for arg in &provided {
        if !params.iter().any(|p| p.name == *arg) {
            errors.push(TypeError {
                message: format!("`{}` has no parameter named `{}`", label, arg),
            });
        }
    }
    for p in params {
        if p.default.is_none() && !provided.contains(&p.name.as_str()) {
            errors.push(TypeError {
                message: format!("`{}` is missing required parameter `{}`", label, p.name),
            });
        }
    }
}
