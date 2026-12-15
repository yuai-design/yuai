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

    // 2. Validate components
    for comp in &bundle.components {
        check_ui_nodes(bundle, comp, &comp.render, &mut errors);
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
    nodes: &[UiNode],
    errors: &mut Vec<TypeError>,
) {
    for node in nodes {
        match node {
            UiNode::Element {
                style_ref,
                events,
                children,
                ..
            } => {
                if let Some(sref) = style_ref {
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
                }
                for ev in events {
                    check_chunk_commands(bundle, comp, &ev.handler, errors);
                }
                check_ui_nodes(bundle, comp, children, errors);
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
                match bundle.sources.iter().find(|s| s.name == *source) {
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
                            .find(|q| q.name == *query);
                        match qdef {
                            None => errors.push(TypeError {
                                message: format!(
                                    "source `{}` has no query or stream named `{}`",
                                    source, query
                                ),
                            }),
                            Some(qdef) => {
                                check_named_args(
                                    &format!("{}.{}", source, query),
                                    &qdef.params,
                                    args.iter().map(|(k, _)| k.as_str()).collect(),
                                    errors,
                                );
                            }
                        }
                    }
                }
                check_ui_nodes(bundle, comp, pending, errors);
                check_ui_nodes(bundle, comp, failed, errors);
                check_ui_nodes(bundle, comp, stale, errors);
                check_ui_nodes(bundle, comp, ready, errors);
            }
            UiNode::WhenTarget { arms } => {
                for (_, body) in arms {
                    check_ui_nodes(bundle, comp, body, errors);
                }
            }
            UiNode::For { body, .. } => check_ui_nodes(bundle, comp, body, errors),
            UiNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                check_ui_nodes(bundle, comp, then_branch, errors);
                check_ui_nodes(bundle, comp, else_branch, errors);
            }
            UiNode::ComponentRef {
                name,
                props,
                children,
            } => {
                match bundle.get_component(name) {
                    None => errors.push(TypeError {
                        message: format!(
                            "component `{}` references undefined component `<{}>`",
                            comp.name, name
                        ),
                    }),
                    Some(target_comp) => {
                        let valid_props: BTreeSet<&str> = target_comp
                            .properties
                            .iter()
                            .map(|p| p.name.as_str())
                            .collect();
                        for (pname, _) in props {
                            if !valid_props.contains(pname.as_str()) {
                                errors.push(TypeError {
                                    message: format!(
                                        "component `<{}>` has no property named `{}`",
                                        name, pname
                                    ),
                                });
                            }
                        }
                        for prop_decl in &target_comp.properties {
                            if prop_decl.default.is_none()
                                && !props.iter().any(|(k, _)| k == &prop_decl.name)
                            {
                                errors.push(TypeError {
                                    message: format!(
                                        "component `<{}>` is missing required property `{}`",
                                        name, prop_decl.name
                                    ),
                                });
                            }
                        }
                    }
                }
                check_ui_nodes(bundle, comp, children, errors);
            }
            UiNode::Slot | UiNode::TextStatic(_) | UiNode::TextExpr(_) => {}
        }
    }
}

fn check_chunk_commands(
    bundle: &Bundle,
    comp: &ComponentDef,
    chunk: &Chunk,
    errors: &mut Vec<TypeError>,
) {
    for op in &chunk.ops {
        if let Op::InvokeCommand {
            source,
            command,
            arg_names,
        } = op
        {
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
