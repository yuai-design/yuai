use super::*;
use crate::protocol::StreamDeliveryOp;
use crate::test_runner::profile;
use crate::value::Value;

type Checked = Result<(), String>;
pub(super) fn check(b: &Bundle, errors: &mut Vec<TypeError>) {
    for test in &b.tests {
        let subject = test
            .subject
            .as_deref()
            .and_then(|name| b.get_component(name));
        let mut mounted = false;
        for (idx, step) in test.steps.iter().enumerate() {
            let result = match step {
                TestStep::Render { .. } | TestStep::Mount { .. } => {
                    mounted = true;
                    check_step(b, subject, step)
                }
                TestStep::Check {
                    observation: TestObservation::Function(..),
                    ..
                } => check_step(b, subject, step),
                _ if !mounted => Err("render a component first".into()),
                _ => check_step(b, subject, step),
            };
            if let Err(e) = result {
                errors.push(TypeError {
                    message: format!("test {:?} step {}: {e}", test.name, idx + 1),
                });
            }
        }
    }
}

fn value(b: &Bundle, ty: &str, v: &Value, partial: bool) -> Checked {
    let ty = ty.trim();
    let mismatch = || format!("expected {ty}, got {v:?}");
    if let Some(inner) = strip_generic(ty, "List") {
        let Value::List(items) = v else {
            return Err(mismatch());
        };
        for item in items {
            value(b, inner, item, partial)?
        }
        return Ok(());
    }
    if let Some(inner) = strip_generic(ty, "Map") {
        let Value::Map(items) = v else {
            return Err(mismatch());
        };
        if let Some(t) = split_top_level(inner).last() {
            for item in items.values() {
                value(b, t, item, partial)?
            }
        }
        return Ok(());
    }
    if let Some(schema) = b.schemas.iter().find(|s| s.name == ty) {
        let Value::Map(fields) = v else {
            return Err(mismatch());
        };
        for (name, item) in fields {
            let field = schema
                .fields
                .iter()
                .find(|f| f.name == *name)
                .ok_or_else(|| format!("unknown field {ty}.{name}"))?;
            value(b, &field.ty, item, partial).map_err(|e| format!("{ty}.{name}: {e}"))?;
        }
        if !partial {
            for f in &schema.fields {
                if !fields.contains_key(&f.name) {
                    return Err(format!("missing field {ty}.{}", f.name));
                }
            }
        }
        return Ok(());
    }
    let valid = match ty {
        "Int" => matches!(v, Value::Int(_)),
        "ID" => matches!(v, Value::Int(_) | Value::String(_)),
        "Float" | "Number" => matches!(v, Value::Int(_) | Value::Float(_)),
        "String" => matches!(v, Value::String(_)),
        "Bool" => matches!(v, Value::Bool(_)),
        "Unit" => matches!(v, Value::Null),
        "Bytes" => matches!(v, Value::Bytes(_)),
        "Handle" => matches!(v, Value::Handle { .. }),
        _ => b
            .enums
            .iter()
            .find(|e| e.name == ty)
            .is_none_or(|e| matches!(v,Value::String(s) if e.variants.contains(s))),
    };
    if valid {
        Ok(())
    } else {
        Err(mismatch())
    }
}

fn positional(b: &Bundle, name: &str, params: &[ParamDef], args: &[Value]) -> Checked {
    if args.len() > params.len() || params.iter().skip(args.len()).any(|p| p.default.is_none()) {
        return Err(format!("wrong argument count for {name}"));
    }
    for (param, v) in params.iter().zip(args) {
        value(b, &param.ty, v, false).map_err(|e| format!("{name}.{}: {e}", param.name))?
    }
    Ok(())
}

fn call(
    b: &Bundle,
    c: &TestCall,
    response: Option<(&Value, bool, Option<StreamDeliveryOp>)>,
) -> Checked {
    let source = b
        .sources
        .iter()
        .find(|s| s.name == c.source)
        .ok_or_else(|| format!("unknown source {}", c.source))?;
    let (params, ty, stream) = if let Some(q) = source.queries.iter().find(|q| q.name == c.op) {
        (&q.params, &q.return_ty, false)
    } else if let Some(q) = source.streams.iter().find(|q| q.name == c.op) {
        (&q.params, &q.return_ty, true)
    } else if let Some(q) = source.commands.iter().find(|q| q.name == c.op) {
        (&q.params, &q.return_ty, false)
    } else {
        return Err(format!("unknown operation {}.{}", c.source, c.op));
    };
    let label = format!("{}.{}", c.source, c.op);
    let mut errors = vec![];
    check_named_args(
        &label,
        params,
        c.args.keys().map(String::as_str).collect(),
        &mut errors,
    );
    if let Some(e) = errors.first() {
        return Err(e.message.clone());
    }
    for p in params {
        if let Some(v) = c.args.get(&p.name) {
            value(b, &p.ty, v, false).map_err(|e| format!("{label}({}): {e}", p.name))?
        }
    }
    if let Some((v, ok, op)) = response {
        if op.is_some() && !stream {
            return Err(format!("{label} is not a stream"));
        }
        let result = strip_generic(ty, "Result").map(split_top_level);
        let ty = if ok {
            result
                .as_ref()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(ty)
        } else {
            result
                .as_ref()
                .and_then(|p| p.get(1))
                .copied()
                .unwrap_or("Any")
        };
        match (op, v) {
            (Some(StreamDeliveryOp::Replace), Value::List(_))
                if strip_generic(ty, "List").is_none() =>
            {
                value(b, &format!("List({ty})"), v, false)?
            }
            (Some(StreamDeliveryOp::Patch), Value::Map(map))
                if map.contains_key("upsert") || map.contains_key("remove") =>
            {
                if let Some(items) = map.get("upsert") {
                    value(b, &format!("List({ty})"), items, false)?
                }
                if let Some(keys) = map.get("remove") {
                    value(b, "List(Any)", keys, false)?
                }
            }
            _ => value(b, ty, v, false)?,
        }
    }
    Ok(())
}

fn pattern(b: &Bundle, subject: Option<&ComponentDef>, p: &TestPattern, mount: bool) -> Checked {
    if p.text.is_some() {
        return Ok(());
    }
    let name = &p.name;
    let props = b
        .get_component(name)
        .map(|c| &c.properties)
        .or_else(|| b.get_widget(name).map(|w| &w.properties));
    let prim_name = name.strip_prefix("generic::").unwrap_or(name);
    if props.is_none() && !is_portable_primitive(prim_name) && name != "Slot" {
        return Err(format!("unknown component <{name}>"));
    }
    if name == "Slot" && !matches!(p.props.get("name"), Some(Value::String(_))) {
        return Err("Slot requires a name".into());
    }
    for style in &p.styles {
        if !subject.is_some_and(|s| b.resolve_style(s, style).is_some())
            && !b.styles.iter().any(|s| s.name == *style)
        {
            return Err(format!("unknown style ::{style}"));
        }
    }
    for (key, v) in &p.props {
        if key.starts_with("yuai:") {
            if !is_yuai_protocol_attr(key) {
                return Err(format!("unknown protocol attribute {key}"));
            }
            let ty = match key.as_str() {
                "yuai:disabled" | "yuai:expanded" | "yuai:selected" | "yuai:autofocus"
                | "yuai:focus-trap" => "Bool",
                "yuai:key" => "Any",
                _ => "String",
            };
            value(b, ty, v, !mount)?;
        } else if let Some(props) = props {
            let prop = props
                .iter()
                .find(|d| d.name == *key)
                .ok_or_else(|| format!("<{name}> has no property {key}"))?;
            value(b, &prop.ty, v, !mount).map_err(|e| format!("<{name}>.{key}: {e}"))?;
        }
    }
    if let Some(props) = props.filter(|_| mount) {
        for d in props {
            if d.default.is_none() && !p.props.contains_key(&d.name) {
                return Err(format!("<{name}> missing required property {}", d.name));
            }
        }
    }
    for child in &p.children {
        pattern(b, subject, child, mount)?
    }
    Ok(())
}

fn check_step(b: &Bundle, subject: Option<&ComponentDef>, step: &TestStep) -> Checked {
    use TestStep::*;
    match step {
        Mount {
            root,
            target,
            packs,
            ..
        } => {
            if b.get_component(&root.name).is_none()
                && b.get_widget(&root.name).is_none()
                && !is_portable_primitive(root.name.strip_prefix("generic::").unwrap_or(&root.name))
            {
                return Err(format!("unknown component {}", root.name));
            }
            profile(b, target.as_deref(), packs)?;
            pattern(b, subject, root, true)
        }
        Render {
            component, target, ..
        } => {
            profile(b, target.as_deref(), &[])?;
            if b.get_component(component).is_none() {
                return Err(format!("unknown component {component}"));
            }
            Ok(())
        }
        SetTarget(name, packs) => profile(b, Some(name), packs).map(|_| ()),
        Within(p, body) => {
            pattern(b, subject, p, false)?;
            for child in body {
                if matches!(child, Mount { .. } | Render { .. }) {
                    return Err("cannot render inside within".into());
                }
                check_step(b, subject, child)?
            }
            Ok(())
        }
        Send(event, args, p) => {
            pattern(b, subject, p, false)?;
            if let Some(events) = b
                .get_component(&p.name)
                .map(|c| &c.events)
                .or_else(|| b.get_widget(&p.name).map(|w| &w.events))
            {
                let decl = events
                    .iter()
                    .find(|e| e.name == *event)
                    .ok_or_else(|| format!("unknown event {}.{event}", p.name))?;
                positional(b, event, &decl.params, args)?;
            }
            Ok(())
        }
        Deliver {
            call: c,
            value: v,
            ok,
            delivery,
        } => call(b, c, Some((v, *ok, *delivery))),
        Check { observation, .. } => match observation {
            TestObservation::Pattern(p, _) => pattern(b, subject, p, false),
            TestObservation::Request(c) => call(b, c, None),
            TestObservation::Event(name, args) => {
                let e = subject
                    .and_then(|c| c.events.iter().find(|e| e.name == *name))
                    .ok_or_else(|| format!("unknown subject event {name}"))?;
                positional(b, name, &e.params, args)
            }
            TestObservation::Function(name, args, expected) => {
                let f = subject
                    .and_then(|c| c.functions.iter().find(|f| f.name == *name))
                    .or_else(|| b.get_function(name))
                    .ok_or_else(|| format!("unknown pure function {name}"))?;
                positional(b, name, &f.params, args)?;
                value(b, &f.return_ty, expected, false)
            }
        },
        _ => Ok(()),
    }
}
