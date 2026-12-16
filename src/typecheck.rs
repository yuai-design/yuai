mod tests_dsl;

use crate::ir::*;
use std::collections::{BTreeMap, BTreeSet};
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

/// Compile-time structural and type validator for a compiled `Bundle`.
/// Verifies sources, stores, schemas/field access, enum exhaustiveness,
/// pure function boundaries, derived signal immutability, props, and styles.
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

    // 2. Validate stores (signals, derived signals, actions)
    for st in &bundle.stores {
        let store_derived: BTreeSet<&str> = st.derived.iter().map(|d| d.name.as_str()).collect();
        let mut store_env: BTreeMap<String, String> = BTreeMap::new();
        for sig in &st.signals {
            store_env.insert(sig.name.clone(), sig.ty.clone());
            if let Some(ch) = &sig.default {
                check_init_chunk(bundle, &st.name, &sig.name, ch, &mut errors);
            }
        }
        for d in &st.derived {
            store_env.insert(d.name.clone(), d.ty.clone());
            if let Some(ch) = &d.default {
                check_render_chunk(bundle, None, &st.name, ch, &store_env, &mut errors);
            }
        }
        for act in &st.actions {
            let mut act_env = store_env.clone();
            for p in &act.params {
                act_env.insert(p.name.clone(), p.ty.clone());
            }
            check_store_action_chunk(
                bundle,
                st,
                &store_derived,
                &act.body,
                &act_env,
                &mut errors,
            );
        }
    }

    // 3. Validate top-level pure helper functions
    for func in &bundle.functions {
        let mut env = BTreeMap::new();
        for p in &func.params {
            env.insert(p.name.clone(), p.ty.clone());
        }
        check_pure_function(bundle, None, &func.name, &func.body, &env, &mut errors);
    }

    // 4. Validate components
    for comp in &bundle.components {
        let derived_names: BTreeSet<&str> = comp.derived.iter().map(|d| d.name.as_str()).collect();
        let mut comp_env: BTreeMap<String, String> = BTreeMap::new();
        for p in &comp.properties {
            comp_env.insert(p.name.clone(), p.ty.clone());
        }
        for s in &comp.states {
            comp_env.insert(s.name.clone(), s.ty.clone());
            if let Some(ch) = &s.default {
                check_init_chunk(bundle, &comp.name, &s.name, ch, &mut errors);
            }
        }
        for d in &comp.derived {
            let inferred = d
                .default
                .as_ref()
                .and_then(|ch| infer_chunk_type(bundle, Some(comp), ch, &comp_env))
                .unwrap_or_else(|| d.ty.clone());
            let effective_ty = if d.ty != "Any" { d.ty.clone() } else { inferred };
            if let Some(ch) = &d.default {
                check_render_chunk(bundle, Some(comp), &comp.name, ch, &comp_env, &mut errors);
            }
            comp_env.insert(d.name.clone(), effective_ty);
        }
        for func in &comp.functions {
            let mut fn_env = comp_env.clone();
            for p in &func.params {
                fn_env.insert(p.name.clone(), p.ty.clone());
            }
            check_pure_function(
                bundle,
                Some(comp),
                &format!("{}.{}", comp.name, func.name),
                &func.body,
                &fn_env,
                &mut errors,
            );
        }
        check_ui_nodes(bundle, comp, &derived_names, &comp_env, &comp.render, &mut errors);
    }

    tests_dsl::check(bundle, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_style_refs(
    bundle: &Bundle,
    comp: &ComponentDef,
    style_ref: &Option<StyleRef>,
    extra_styles: &[StyleRef],
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    for sref in style_ref.iter().chain(extra_styles.iter()) {
        match bundle.resolve_style(comp, &sref.name) {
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
            check_render_chunk(bundle, Some(comp), &comp.name, arg, env, errors);
        }
    }
}

fn check_ui_nodes(
    bundle: &Bundle,
    comp: &ComponentDef,
    derived_names: &BTreeSet<&str>,
    env: &BTreeMap<String, String>,
    nodes: &[UiNode],
    errors: &mut Vec<TypeError>,
) {
    for node in nodes {
        match node {
            UiNode::TextExpr(ch) => {
                check_render_chunk(bundle, Some(comp), &comp.name, ch, env, errors);
            }
            UiNode::Element {
                style_ref,
                extra_styles,
                attrs,
                events,
                children,
                ..
            } => {
                check_style_refs(bundle, comp, style_ref, extra_styles, env, errors);
                for a in attrs {
                    if a.name.starts_with("yuai:") && !is_yuai_protocol_attr(&a.name) {
                        errors.push(TypeError {
                            message: format!(
                                "unknown Yuai protocol attribute `{}` (valid: {})",
                                a.name,
                                YUAI_PROTOCOL_ATTRS.join(", ")
                            ),
                        });
                    }
                    check_render_chunk(bundle, Some(comp), &comp.name, &a.value, env, errors);
                }
                for ev in events {
                    let mut ev_env = env.clone();
                    for p in &ev.params {
                        ev_env.insert(p.clone(), "Any".into());
                    }
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, &ev_env, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, env, children, errors);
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
                check_render_chunk(bundle, Some(comp), &comp.name, expr, env, errors);

                let subj_ty = infer_chunk_type(bundle, Some(comp), expr, env);
                // Enum exhaustiveness check when subject has a known declared enum type
                if let Some(ty_name) = &subj_ty {
                    if let Some(enum_def) = bundle.enums.iter().find(|e| e.name == *ty_name) {
                        let has_wildcard = arms
                            .iter()
                            .any(|(p, _)| matches!(p, ValuePattern::Wildcard));
                        if !has_wildcard {
                            let covered: BTreeSet<&str> = arms
                                .iter()
                                .filter_map(|(p, _)| match p {
                                    ValuePattern::Variant { name, .. } => Some(name.as_str()),
                                    _ => None,
                                })
                                .collect();
                            let missing: Vec<&str> = enum_def
                                .variants
                                .iter()
                                .map(String::as_str)
                                .filter(|v| !covered.contains(v))
                                .collect();
                            if !missing.is_empty() {
                                errors.push(TypeError {
                                    message: format!(
                                        "non-exhaustive `when` on enum `{}` in `{}`: missing variant(s) {}",
                                        enum_def.name,
                                        comp.name,
                                        missing.join(", ")
                                    ),
                                });
                            }
                        }
                    }
                }

                for (pat, body) in arms {
                    let mut arm_env = env.clone();
                    if let ValuePattern::Variant {
                        name: variant,
                        binding: Some(var),
                    } = pat
                    {
                        let bound_ty = subj_ty
                            .as_deref()
                            .and_then(|t| unwrap_variant_payload_type(t, variant))
                            .unwrap_or_else(|| "Any".into());
                        arm_env.insert(var.clone(), bound_ty);
                    }
                    check_ui_nodes(bundle, comp, derived_names, &arm_env, body, errors);
                }
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    check_ui_nodes(bundle, comp, derived_names, env, body, errors);
                }
            }
            UiNode::Let { name, value, body } => {
                check_render_chunk(bundle, Some(comp), &comp.name, value, env, errors);
                let mut sub_env = env.clone();
                let ty = infer_chunk_type(bundle, Some(comp), value, env)
                    .unwrap_or_else(|| "Any".into());
                sub_env.insert(name.clone(), ty);
                check_ui_nodes(bundle, comp, derived_names, &sub_env, body, errors);
            }
            UiNode::For {
                item_var,
                list_expr,
                key_expr,
                body,
            } => {
                check_render_chunk(bundle, Some(comp), &comp.name, list_expr, env, errors);
                let mut sub_env = env.clone();
                let item_ty = infer_chunk_type(bundle, Some(comp), list_expr, env)
                    .and_then(|t| strip_generic(&t, "List").map(|s| s.to_string()))
                    .unwrap_or_else(|| "Any".into());
                sub_env.insert(item_var.clone(), item_ty);
                if let Some(k) = key_expr {
                    check_render_chunk(bundle, Some(comp), &comp.name, k, &sub_env, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, &sub_env, body, errors);
            }
            UiNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                check_render_chunk(bundle, Some(comp), &comp.name, cond, env, errors);
                check_ui_nodes(bundle, comp, derived_names, env, then_branch, errors);
                check_ui_nodes(bundle, comp, derived_names, env, else_branch, errors);
            }
            UiNode::ComponentRef {
                name,
                style_ref,
                extra_styles,
                props,
                events,
                children,
            } => {
                check_style_refs(bundle, comp, style_ref, extra_styles, env, errors);
                if let Some(target_comp) = bundle.get_component(name) {
                    check_props_list("component", name, &target_comp.properties, props, errors);
                } else if let Some(target_widget) = bundle.get_widget(name) {
                    let kind = if target_widget.provider_pack.is_some() {
                        "pack component"
                    } else if target_widget.provider_port.is_some() {
                        "target component"
                    } else {
                        "widget"
                    };
                    check_props_list(kind, name, &target_widget.properties, props, errors);
                    // Validate event bindings against declared events on target/pack-provided components (or widgets with explicit events)
                    if target_widget.provider_port.is_some()
                        || target_widget.provider_pack.is_some()
                        || !target_widget.events.is_empty()
                    {
                        for ev in events {
                            match target_widget
                                .events
                                .iter()
                                .find(|d| d.name.eq_ignore_ascii_case(&ev.event))
                            {
                                None => {
                                    let avail: Vec<&str> =
                                        target_widget.events.iter().map(|d| d.name.as_str()).collect();
                                    let hint = if avail.is_empty() {
                                        "none declared".to_string()
                                    } else {
                                        format!("available: {}", avail.join(", "))
                                    };
                                    errors.push(TypeError {
                                        message: format!(
                                            "{} `<{}>` has no event `on{}` ({})",
                                            kind, name, ev.event, hint
                                        ),
                                    });
                                }
                                Some(decl) => {
                                    if ev.params.len() > decl.params.len() {
                                        errors.push(TypeError {
                                            message: format!(
                                                "event `{}` on `<{}>` provides {} arg(s), but handler binds {}",
                                                decl.name,
                                                name,
                                                decl.params.len(),
                                                ev.params.len()
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    // Validate named & default slots against target-provided component slot contract
                    if let Some(slot_spec) = &target_widget.slots {
                        for child in children {
                            match child {
                                UiNode::SlotFill {
                                    name: slot_name, ..
                                } => {
                                    if !slot_spec.named.iter().any(|n| n == slot_name) {
                                        let allowed = if slot_spec.named.is_empty() {
                                            "none".to_string()
                                        } else {
                                            slot_spec.named.join(", ")
                                        };
                                        errors.push(TypeError {
                                            message: format!(
                                                "{} `<{}>` has no slot named `{}` (allowed named slots: {})",
                                                kind, name, slot_name, allowed
                                            ),
                                        });
                                    }
                                }
                                _ => {
                                    if !slot_spec.default {
                                        let allowed = if slot_spec.named.is_empty() {
                                            "none".to_string()
                                        } else {
                                            slot_spec.named.join(", ")
                                        };
                                        errors.push(TypeError {
                                            message: format!(
                                                "{} `<{}>` does not accept default children; wrap children in named <Slot name=\"...\"> (allowed: {})",
                                                kind, name, allowed
                                            ),
                                        });
                                        break;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    errors.push(TypeError {
                        message: format!(
                            "component `{}` references undefined component or widget `<{}>`",
                            comp.name, name
                        ),
                    });
                }
                for (_, p) in props {
                    check_render_chunk(bundle, Some(comp), &comp.name, p, env, errors);
                }
                for ev in events {
                    let mut ev_env = env.clone();
                    for p in &ev.params {
                        ev_env.insert(p.clone(), "Any".into());
                    }
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, &ev_env, errors);
                }
                check_ui_nodes(bundle, comp, derived_names, env, children, errors);
            }
            UiNode::HostListener { events } => {
                for ev in events {
                    let mut ev_env = env.clone();
                    for p in &ev.params {
                        ev_env.insert(p.clone(), "Any".into());
                    }
                    check_handler_chunk(bundle, comp, derived_names, &ev.handler, &ev_env, errors);
                }
            }
            UiNode::SlotFill { children, .. } => {
                check_ui_nodes(bundle, comp, derived_names, env, children, errors)
            }
            UiNode::Slot { .. } | UiNode::TextStatic(_) => {}
        }
    }
}

fn check_demand_target(
    bundle: &Bundle,
    owner: &str,
    source: &str,
    query: &str,
    arg_names: Vec<&str>,
    errors: &mut Vec<TypeError>,
) {
    match bundle.sources.iter().find(|s| s.name == source) {
        None => errors.push(TypeError {
            message: format!("`{}` queries unknown source `{}`", owner, source),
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

fn check_store_member_read(
    bundle: &Bundle,
    owner: &str,
    store: &str,
    field: &str,
    errors: &mut Vec<TypeError>,
) {
    match bundle.get_store(store) {
        None => errors.push(TypeError {
            message: format!("`{}` references unknown store `{}`", owner, store),
        }),
        Some(st) => {
            let exists = st.signals.iter().any(|s| s.name == field)
                || st.derived.iter().any(|d| d.name == field);
            if !exists {
                errors.push(TypeError {
                    message: format!("store `{}` has no signal named `{}`", store, field),
                });
            }
        }
    }
}

fn check_store_member_write(
    bundle: &Bundle,
    owner: &str,
    store: &str,
    field: &str,
    errors: &mut Vec<TypeError>,
) {
    match bundle.get_store(store) {
        None => errors.push(TypeError {
            message: format!("`{}` mutates unknown store `{}`", owner, store),
        }),
        Some(st) => {
            if st.derived.iter().any(|d| d.name == field) {
                errors.push(TypeError {
                    message: format!(
                        "cannot assign to derived store signal `{}.{}` (declared with `=>`)",
                        store, field
                    ),
                });
            } else if !st.signals.iter().any(|s| s.name == field) {
                errors.push(TypeError {
                    message: format!("store `{}` has no writable signal named `{}`", store, field),
                });
            }
        }
    }
}

fn check_store_action_call(
    bundle: &Bundle,
    owner: &str,
    store: &str,
    action: &str,
    arg_count: usize,
    errors: &mut Vec<TypeError>,
) {
    match bundle.get_store(store) {
        None => errors.push(TypeError {
            message: format!("`{}` calls action on unknown store `{}`", owner, store),
        }),
        Some(st) => match st.actions.iter().find(|a| a.name == action) {
            None => errors.push(TypeError {
                message: format!("store `{}` has no action named `{}`", store, action),
            }),
            Some(act) => {
                let required = act.params.iter().filter(|p| p.default.is_none()).count();
                if arg_count < required || arg_count > act.params.len() {
                    errors.push(TypeError {
                        message: format!(
                            "store action `{}.{}` expects {}..={} args, got {}",
                            store,
                            action,
                            required,
                            act.params.len(),
                            arg_count
                        ),
                    });
                }
            }
        },
    }
}

fn check_fun_call_arity(
    bundle: &Bundle,
    comp: Option<&ComponentDef>,
    name: &str,
    arg_count: usize,
    errors: &mut Vec<TypeError>,
) {
    let fdef = comp
        .and_then(|c| c.functions.iter().find(|f| f.name == name))
        .or_else(|| bundle.get_function(name));
    if let Some(fdef) = fdef {
        let required = fdef.params.iter().filter(|p| p.default.is_none()).count();
        if arg_count < required || arg_count > fdef.params.len() {
            errors.push(TypeError {
                message: format!(
                    "function `{}` expects {}..={} args, got {}",
                    name,
                    required,
                    fdef.params.len(),
                    arg_count
                ),
            });
        }
    }
}

fn check_init_chunk(
    bundle: &Bundle,
    owner: &str,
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
                    "`{}` cannot invoke command `{}.{}` in initializer of `{}`",
                    owner, source, command, state_name
                ),
            }),
            Op::CallBoundCommand { var, .. } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot invoke bound command `{}` in initializer of `{}`",
                    owner, var, state_name
                ),
            }),
            Op::CreateDemand { source, query, .. } => errors.push(TypeError {
                message: format!(
                    "signal `{}` in `{}` uses `=` (one-time state), but `{}.{}` is a reactive source; use `signal {} => {}.{}(...)` instead",
                    state_name, owner, source, query, state_name, source, query
                ),
            }),
            Op::NavigateRoute { .. } => errors.push(TypeError {
                message: format!("`{}` cannot navigate in initializer of `{}`", owner, state_name),
            }),
            Op::LoadStoreSignal { store, field } => {
                check_store_member_read(bundle, owner, store, field, errors);
            }
            _ => {}
        }
    }
}

fn check_render_chunk(
    bundle: &Bundle,
    comp: Option<&ComponentDef>,
    owner: &str,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    check_expr_fields_and_calls(bundle, comp, owner, chunk, env, errors);
    for op in &chunk.ops {
        match op {
            Op::InvokeCommand {
                source, command, ..
            } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot invoke command `{}.{}` during render (move it into an event handler)",
                    owner, source, command
                ),
            }),
            Op::BindCommand { source, command } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot observe command `{}.{}` directly during render — bind it to a signal (`signal cmd = {}.{}`) instead",
                    owner, source, command, source, command
                ),
            }),
            Op::CallBoundCommand { var, .. } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot invoke bound command `{}` during render (move it into an event handler)",
                    owner, var
                ),
            }),
            Op::StoreState(var) | Op::StoreStateIndex(var) => errors.push(TypeError {
                message: format!("`{}` cannot mutate state `{}` during render", owner, var),
            }),
            Op::StoreStoreSignal { store, field }
            | Op::StoreStoreSignalIndex { store, field } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot mutate store signal `{}.{}` during render",
                    owner, store, field
                ),
            }),
            Op::CallStoreAction { store, action, .. } => errors.push(TypeError {
                message: format!(
                    "`{}` cannot call store action `{}.{}` during render",
                    owner, store, action
                ),
            }),
            Op::NavigateRoute { .. } => errors.push(TypeError {
                message: format!("`{}` cannot call Route.go/replace during render", owner),
            }),
            Op::CreateDemand {
                source,
                query,
                arg_names,
                stream_ops,
            } => {
                check_demand_target(
                    bundle,
                    owner,
                    source,
                    query,
                    arg_names.iter().map(|s| s.as_str()).collect(),
                    errors,
                );
                for sop in stream_ops {
                    if let StreamOp::Fold { init, reducer, .. } = sop {
                        check_render_chunk(bundle, comp, owner, init, env, errors);
                        check_render_chunk(bundle, comp, owner, reducer, env, errors);
                    }
                }
            }
            Op::LoadStoreSignal { store, field } => {
                check_store_member_read(bundle, owner, store, field, errors);
            }
            Op::ListTransform { body, .. } => {
                check_render_chunk(bundle, comp, owner, body, env, errors);
            }
            Op::ListReduce { init, body, .. } => {
                check_render_chunk(bundle, comp, owner, init, env, errors);
                check_render_chunk(bundle, comp, owner, body, env, errors);
            }
            _ => {}
        }
    }
}

fn check_pure_function(
    bundle: &Bundle,
    comp: Option<&ComponentDef>,
    name: &str,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    check_expr_fields_and_calls(bundle, comp, name, chunk, env, errors);
    for op in &chunk.ops {
        match op {
            Op::StoreState(var) | Op::StoreStateIndex(var) => errors.push(TypeError {
                message: format!("pure function `{}` cannot mutate state `{}`", name, var),
            }),
            Op::StoreStoreSignal { store, field }
            | Op::StoreStoreSignalIndex { store, field } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot mutate store signal `{}.{}`",
                    name, store, field
                ),
            }),
            Op::CallStoreAction { store, action, .. } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot call store action `{}.{}`",
                    name, store, action
                ),
            }),
            Op::InvokeCommand {
                source, command, ..
            } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot invoke command `{}.{}`",
                    name, source, command
                ),
            }),
            Op::BindCommand { source, command } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot bind command `{}.{}`",
                    name, source, command
                ),
            }),
            Op::CallBoundCommand { var, .. } => errors.push(TypeError {
                message: format!("pure function `{}` cannot invoke bound command `{}`", name, var),
            }),
            Op::CreateDemand { source, query, .. } => errors.push(TypeError {
                message: format!(
                    "pure function `{}` cannot subscribe to source `{}.{}`",
                    name, source, query
                ),
            }),
            Op::NavigateRoute { .. } => errors.push(TypeError {
                message: format!("pure function `{}` cannot navigate routes", name),
            }),
            Op::LoadStoreSignal { store, field } => {
                check_store_member_read(bundle, name, store, field, errors);
            }
            Op::ListTransform { body, .. } => {
                check_pure_function(bundle, comp, name, body, env, errors);
            }
            Op::ListReduce { init, body, .. } => {
                check_pure_function(bundle, comp, name, init, env, errors);
                check_pure_function(bundle, comp, name, body, env, errors);
            }
            _ => {}
        }
    }
}

fn check_store_action_chunk(
    bundle: &Bundle,
    store: &StoreDef,
    derived_names: &BTreeSet<&str>,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    check_expr_fields_and_calls(bundle, None, &store.name, chunk, env, errors);
    for op in &chunk.ops {
        match op {
            Op::StoreState(var) | Op::StoreStateIndex(var) => {
                if derived_names.contains(var.as_str()) {
                    errors.push(TypeError {
                        message: format!(
                            "cannot assign to derived store signal `{}.{}` (declared with `=>`)",
                            store.name, var
                        ),
                    });
                }
            }
            Op::StoreStoreSignal {
                store: sname,
                field,
            }
            | Op::StoreStoreSignalIndex {
                store: sname,
                field,
            } => {
                check_store_member_write(bundle, &store.name, sname, field, errors);
            }
            Op::LoadStoreSignal {
                store: sname,
                field,
            } => {
                check_store_member_read(bundle, &store.name, sname, field, errors);
            }
            Op::CallStoreAction {
                store: sname,
                action,
                arg_count,
            } => {
                check_store_action_call(bundle, &store.name, sname, action, *arg_count, errors);
            }
            Op::CreateDemand { source, query, .. } => {
                errors.push(TypeError {
                    message: format!(
                        "store action in `{}` cannot subscribe to query/stream `{}.{}`",
                        store.name, source, query
                    ),
                });
            }
            _ => {}
        }
    }
}

fn check_handler_chunk(
    bundle: &Bundle,
    comp: &ComponentDef,
    derived_names: &BTreeSet<&str>,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    check_expr_fields_and_calls(bundle, Some(comp), &comp.name, chunk, env, errors);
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
            Op::StoreStoreSignal { store, field }
            | Op::StoreStoreSignalIndex { store, field } => {
                check_store_member_write(bundle, &comp.name, store, field, errors);
            }
            Op::LoadStoreSignal { store, field } => {
                check_store_member_read(bundle, &comp.name, store, field, errors);
            }
            Op::CallStoreAction {
                store,
                action,
                arg_count,
            } => {
                check_store_action_call(bundle, &comp.name, store, action, *arg_count, errors);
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
                    check_handler_chunk(bundle, comp, derived_names, ok_c, env, errors);
                }
                if let Some(err_c) = err_chunk {
                    check_handler_chunk(bundle, comp, derived_names, err_c, env, errors);
                }
            }
            _ => {}
        }
    }
}

/// Lightweight abstract type-stack evaluator: validates schema field accesses
/// (catching typos like `task.titel`) and function call arities.
fn check_expr_fields_and_calls(
    bundle: &Bundle,
    comp: Option<&ComponentDef>,
    owner: &str,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
    errors: &mut Vec<TypeError>,
) {
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut local_env = env.clone();

    for op in &chunk.ops {
        match op {
            Op::PushConst(v) => {
                let ty = match v {
                    crate::value::Value::Bool(_) => Some("Bool".into()),
                    crate::value::Value::Int(_) => Some("Int".into()),
                    crate::value::Value::Float(_) => Some("Float".into()),
                    crate::value::Value::String(_) => Some("String".into()),
                    _ => None,
                };
                stack.push(ty);
            }
            Op::LoadVar(name) => {
                stack.push(local_env.get(name).cloned());
            }
            Op::StoreLocal(name) => {
                let ty = stack.pop().flatten();
                if let Some(t) = ty {
                    local_env.insert(name.clone(), t);
                }
            }
            Op::StoreState(_) => {
                let top = stack.pop().flatten();
                stack.push(top);
            }
            Op::StoreStateIndex(_) | Op::StoreStoreSignalIndex { .. } => {
                let val = stack.pop().flatten();
                let _key = stack.pop();
                stack.push(val);
            }
            Op::StoreStoreSignal { .. } => {
                let top = stack.pop().flatten();
                stack.push(top);
            }
            Op::LoadStoreSignal { store, field } => {
                let ty = bundle.get_store(store).and_then(|st| {
                    st.signals
                        .iter()
                        .chain(st.derived.iter())
                        .find(|s| s.name == *field)
                        .map(|s| s.ty.clone())
                });
                stack.push(ty);
            }
            Op::LoadThemeToken(_) | Op::LoadRoutePath | Op::LoadRouteParam(_) => {
                stack.push(Some("String".into()));
            }
            Op::NavigateRoute { .. } => {
                let _ = stack.pop();
                stack.push(None);
            }
            Op::MatchRoute => {
                let _ = stack.pop();
                stack.push(Some("Bool".into()));
            }
            Op::IsVariant(_) | Op::TargetSupports => {
                let _ = stack.pop();
                stack.push(Some("Bool".into()));
            }
            Op::LoadTargetField(field) => {
                let ty = if field == "width" { "Int" } else { "String" };
                stack.push(Some(ty.into()));
            }
            Op::GetField(field) => {
                let target_ty = stack.pop().flatten();
                let mut result_ty = None;
                if let Some(ref ty_name) = target_ty {
                    if let Some(schema) = bundle.schemas.iter().find(|s| s.name == *ty_name) {
                        if !matches!(field.as_str(), "len" | "length" | "isEmpty") {
                            match schema.fields.iter().find(|f| f.name == *field) {
                                Some(fdef) => result_ty = Some(fdef.ty.clone()),
                                None => errors.push(TypeError {
                                    message: format!(
                                        "schema `{}` has no field named `{}` (in `{}`)",
                                        schema.name, field, owner
                                    ),
                                }),
                            }
                        }
                    }
                }
                stack.push(result_ty);
            }
            Op::Index => {
                let _idx = stack.pop();
                let target = stack.pop().flatten();
                let item_ty = target
                    .as_deref()
                    .and_then(|t| strip_generic(t, "List").map(|s| s.to_string()));
                stack.push(item_ty);
            }
            Op::MakeList(n) => {
                for _ in 0..*n {
                    let _ = stack.pop();
                }
                stack.push(None);
            }
            Op::MakeMap(n) => {
                for _ in 0..(*n * 2) {
                    let _ = stack.pop();
                }
                stack.push(None);
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod => {
                let _ = stack.pop();
                let a = stack.pop().flatten();
                stack.push(a);
            }
            Op::Neg | Op::Not => {
                let a = stack.pop().flatten();
                stack.push(a);
            }
            Op::Eq | Op::Neq | Op::Lt | Op::Lte | Op::Gt | Op::Gte | Op::And | Op::Or => {
                let _ = stack.pop();
                let _ = stack.pop();
                stack.push(Some("Bool".into()));
            }
            Op::Concat(n) => {
                for _ in 0..*n {
                    let _ = stack.pop();
                }
                stack.push(Some("String".into()));
            }
            Op::JumpIfFalse(_) => {
                let _ = stack.pop();
            }
            Op::Jump(_) => {}
            Op::CallFun { name, arg_count } => {
                check_fun_call_arity(bundle, comp, name, *arg_count, errors);
                for _ in 0..*arg_count {
                    let _ = stack.pop();
                }
                let ret = comp
                    .and_then(|c| c.functions.iter().find(|f| f.name == *name))
                    .or_else(|| bundle.get_function(name))
                    .map(|f| f.return_ty.clone());
                stack.push(ret);
            }
            Op::CallMethod { arg_count, .. } => {
                for _ in 0..*arg_count {
                    let _ = stack.pop();
                }
                let _recv = stack.pop();
                stack.push(None);
            }
            Op::ListTransform { kind, param, body } => {
                let recv_ty = stack.pop().flatten();
                let item_ty = recv_ty
                    .as_deref()
                    .and_then(|t| strip_generic(t, "List").map(|s| s.to_string()));
                let mut sub_env = local_env.clone();
                if let Some(it) = &item_ty {
                    sub_env.insert(param.clone(), it.clone());
                }
                check_expr_fields_and_calls(bundle, comp, owner, body, &sub_env, errors);
                let out_ty = match kind {
                    ListTransformKind::Filter
                    | ListTransformKind::SortBy
                    | ListTransformKind::SortByDesc => recv_ty,
                    ListTransformKind::Find => item_ty,
                    ListTransformKind::Any | ListTransformKind::All => Some("Bool".into()),
                    ListTransformKind::Map | ListTransformKind::FlatMap => {
                        infer_chunk_type(bundle, comp, body, &sub_env)
                            .map(|t| format!("List({})", t))
                    }
                };
                stack.push(out_ty);
            }
            Op::ListReduce {
                init,
                acc_var,
                item_var,
                body,
            } => {
                let recv_ty = stack.pop().flatten();
                let item_ty = recv_ty
                    .as_deref()
                    .and_then(|t| strip_generic(t, "List").map(|s| s.to_string()));
                check_expr_fields_and_calls(bundle, comp, owner, init, &local_env, errors);
                let mut sub_env = local_env.clone();
                if let Some(init_ty) = infer_chunk_type(bundle, comp, init, &local_env) {
                    sub_env.insert(acc_var.clone(), init_ty);
                }
                if let Some(it) = item_ty {
                    sub_env.insert(item_var.clone(), it);
                }
                check_expr_fields_and_calls(bundle, comp, owner, body, &sub_env, errors);
                stack.push(infer_chunk_type(bundle, comp, body, &sub_env));
            }
            Op::CallStoreAction { arg_count, .. } => {
                for _ in 0..*arg_count {
                    let _ = stack.pop();
                }
                stack.push(None);
            }
            Op::EmitEvent { arg_count, .. } => {
                for _ in 0..*arg_count {
                    let _ = stack.pop();
                }
            }
            Op::InvokeCommand {
                source,
                command,
                arg_names,
                ..
            } => {
                for _ in 0..arg_names.len() {
                    let _ = stack.pop();
                }
                let ty = bundle
                    .sources
                    .iter()
                    .find(|s| s.name == *source)
                    .and_then(|s| s.commands.iter().find(|c| c.name == *command))
                    .map(|c| format!("Signal(CommandState({}))", c.return_ty));
                stack.push(ty);
            }
            Op::BindCommand { source, command } => {
                let ty = bundle
                    .sources
                    .iter()
                    .find(|s| s.name == *source)
                    .and_then(|s| s.commands.iter().find(|c| c.name == *command))
                    .map(|c| format!("Signal(CommandState({}))", c.return_ty));
                stack.push(ty);
            }
            Op::CallBoundCommand { arg_names, .. } => {
                for _ in 0..arg_names.len() {
                    let _ = stack.pop();
                }
                stack.push(None);
            }
            Op::CreateDemand {
                source,
                query,
                arg_names,
                stream_ops,
            } => {
                for _ in 0..arg_names.len() {
                    let _ = stack.pop();
                }
                let base_ty = bundle
                    .sources
                    .iter()
                    .find(|s| s.name == *source)
                    .and_then(|s| {
                        s.queries
                            .iter()
                            .chain(s.streams.iter())
                            .find(|q| q.name == *query)
                    })
                    .map(|q| q.return_ty.clone());
                let ty = base_ty.map(|bt| {
                    let eff = if stream_ops.iter().any(|op| {
                        matches!(
                            op,
                            StreamOp::Collect | StreamOp::Window(_) | StreamOp::Keyed(_)
                        )
                    }) {
                        format!("List({})", bt)
                    } else {
                        bt
                    };
                    format!("Signal(QueryState({}))", eff)
                });
                stack.push(ty);
            }
            Op::Pop => {
                let _ = stack.pop();
            }
        }
    }
}

fn infer_chunk_type(
    bundle: &Bundle,
    comp: Option<&ComponentDef>,
    chunk: &Chunk,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let mut stack: Vec<Option<String>> = Vec::new();
    for op in &chunk.ops {
        match op {
            Op::PushConst(v) => stack.push(match v {
                crate::value::Value::Bool(_) => Some("Bool".into()),
                crate::value::Value::Int(_) => Some("Int".into()),
                crate::value::Value::Float(_) => Some("Float".into()),
                crate::value::Value::String(_) => Some("String".into()),
                _ => None,
            }),
            Op::LoadVar(name) => stack.push(env.get(name).cloned()),
            Op::LoadStoreSignal { store, field } => {
                let ty = bundle.get_store(store).and_then(|st| {
                    st.signals
                        .iter()
                        .chain(st.derived.iter())
                        .find(|s| s.name == *field)
                        .map(|s| s.ty.clone())
                });
                stack.push(ty);
            }
            Op::GetField(field) => {
                let target = stack.pop().flatten();
                let res = target.and_then(|t| {
                    bundle
                        .schemas
                        .iter()
                        .find(|s| s.name == t)
                        .and_then(|s| s.fields.iter().find(|f| f.name == *field))
                        .map(|f| f.ty.clone())
                });
                stack.push(res);
            }
            Op::CreateDemand {
                source,
                query,
                arg_names,
                stream_ops,
            } => {
                for _ in 0..arg_names.len() {
                    let _ = stack.pop();
                }
                let ty = bundle
                    .sources
                    .iter()
                    .find(|s| s.name == *source)
                    .and_then(|s| {
                        s.queries
                            .iter()
                            .chain(s.streams.iter())
                            .find(|q| q.name == *query)
                    })
                    .map(|q| {
                        let eff = if stream_ops.iter().any(|op| {
                            matches!(
                                op,
                                StreamOp::Collect | StreamOp::Window(_) | StreamOp::Keyed(_)
                            )
                        }) {
                            format!("List({})", q.return_ty)
                        } else {
                            q.return_ty.clone()
                        };
                        format!("Signal(QueryState({}))", eff)
                    });
                stack.push(ty);
            }
            Op::CallFun { name, arg_count } => {
                for _ in 0..*arg_count {
                    let _ = stack.pop();
                }
                let ret = comp
                    .and_then(|c| c.functions.iter().find(|f| f.name == *name))
                    .or_else(|| bundle.get_function(name))
                    .map(|f| f.return_ty.clone());
                stack.push(ret);
            }
            Op::ListTransform { kind, .. } => {
                let recv = stack.pop().flatten();
                let out = match kind {
                    ListTransformKind::Filter
                    | ListTransformKind::SortBy
                    | ListTransformKind::SortByDesc => recv,
                    ListTransformKind::Find => {
                        recv.and_then(|t| strip_generic(&t, "List").map(|s| s.to_string()))
                    }
                    ListTransformKind::Any | ListTransformKind::All => Some("Bool".into()),
                    ListTransformKind::Map | ListTransformKind::FlatMap => None,
                };
                stack.push(out);
            }
            Op::ListReduce { init, .. } => {
                let _ = stack.pop();
                stack.push(infer_chunk_type(bundle, comp, init, env));
            }
            _ => return None,
        }
    }
    stack.pop().flatten()
}

fn unwrap_variant_payload_type(ty: &str, variant: &str) -> Option<String> {
    let inner = strip_generic(ty, "Signal").unwrap_or(ty);
    if let Some(q) = strip_generic(inner, "QueryState") {
        if matches!(variant, "Ready" | "Stale") {
            return Some(q.to_string());
        }
    }
    if let Some(c) = strip_generic(inner, "CommandState") {
        let parts = split_top_level(c);
        if variant == "Succeeded" {
            let ok = parts.first().copied()?;
            return Some(strip_generic(ok, "Result").and_then(|r| split_top_level(r).first().copied()).unwrap_or(ok).to_string());
        }
        if variant == "Failed" {
            return parts.get(1).map(|s| s.to_string());
        }
    }
    None
}

fn strip_generic<'a>(ty: &'a str, wrapper: &str) -> Option<&'a str> {
    ty.trim()
        .strip_prefix(wrapper)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn split_top_level(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(s[start..].trim());
    parts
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
        if pname.starts_with("yuai:") {
            if !is_yuai_protocol_attr(pname) {
                errors.push(TypeError {
                    message: format!(
                        "unknown Yuai protocol attribute `{}` on `<{}>` (valid: {})",
                        pname,
                        name,
                        YUAI_PROTOCOL_ATTRS.join(", ")
                    ),
                });
            }
            continue;
        }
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
