use crate::{compiler, ports};
use serde_json::{json, Value as JsonValue};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

/// Minimal, zero-dependency JSON-RPC 2.0 Language Server (`yuai lsp`).
/// Provides real-time parse/typecheck/port-compatibility diagnostics, hover info,
/// and one-click `when target` quick-fixes powered by `ports::fix_source`.
pub fn run_stdio(default_targets: Vec<String>) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut docs: HashMap<String, String> = HashMap::new();

    while let Some(msg) = read_lsp_message(&mut reader)? {
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();

        match method {
            "initialize" => {
                if let Some(id) = id {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "capabilities": {
                                "textDocumentSync": 1,
                                "hoverProvider": true,
                                "codeActionProvider": true,
                                "completionProvider": {
                                    "triggerCharacters": [".", ":", "<"]
                                }
                            },
                            "serverInfo": {
                                "name": "yuai-lsp",
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }
                    });
                    write_lsp_message(&mut writer, &resp)?;
                }
            }
            "shutdown" => {
                if let Some(id) = id {
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": null }),
                    )?;
                }
            }
            "exit" => break,
            "textDocument/didOpen" => {
                if let Some(td) = msg.pointer("/params/textDocument") {
                    if let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(|u| u.as_str()),
                        td.get("text").and_then(|t| t.as_str()),
                    ) {
                        docs.insert(uri.to_string(), text.to_string());
                        publish_diagnostics(&mut writer, uri, text, &default_targets)?;
                    }
                }
            }
            "textDocument/didChange" => {
                let uri = msg
                    .pointer("/params/textDocument/uri")
                    .and_then(|u| u.as_str())
                    .unwrap_or("");
                if let Some(text) = msg
                    .pointer("/params/contentChanges/0/text")
                    .and_then(|t| t.as_str())
                {
                    docs.insert(uri.to_string(), text.to_string());
                    publish_diagnostics(&mut writer, uri, text, &default_targets)?;
                }
            }
            "textDocument/codeAction" => {
                if let Some(id) = id {
                    let uri = msg
                        .pointer("/params/textDocument/uri")
                        .and_then(|u| u.as_str())
                        .unwrap_or("");
                    let mut actions = Vec::new();
                    if let Some(text) = docs.get(uri) {
                        if let Ok(fixed) = ports::fix_source(text, &default_targets) {
                            if fixed.moved_props > 0 {
                                let line_count = text.lines().count() + 1;
                                actions.push(json!({
                                    "title": format!(
                                        "Yuai: Scope {} incompatible style rule(s) into `when target`",
                                        fixed.moved_props
                                    ),
                                    "kind": "quickfix",
                                    "edit": {
                                        "changes": {
                                            uri: [{
                                                "range": {
                                                    "start": { "line": 0, "character": 0 },
                                                    "end": { "line": line_count, "character": 0 }
                                                },
                                                "newText": fixed.rewritten
                                            }]
                                        }
                                    }
                                }));
                            }
                        }
                    }
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": actions }),
                    )?;
                }
            }
            "textDocument/hover" => {
                if let Some(id) = id {
                    let uri = msg
                        .pointer("/params/textDocument/uri")
                        .and_then(|u| u.as_str())
                        .unwrap_or("");
                    let line = msg
                        .pointer("/params/position/line")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let ch = msg
                        .pointer("/params/position/character")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;

                    let hover = docs
                        .get(uri)
                        .and_then(|text| hover_for_position(uri, text, line, ch));
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": hover }),
                    )?;
                }
            }
            "textDocument/completion" => {
                if let Some(id) = id {
                    let uri = msg
                        .pointer("/params/textDocument/uri")
                        .and_then(|u| u.as_str())
                        .unwrap_or("");
                    let items = docs
                        .get(uri)
                        .map(|text| completions_for_doc(text))
                        .unwrap_or_else(default_keyword_completions);
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": items }),
                    )?;
                }
            }
            _ => {
                if let Some(id) = id {
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": null }),
                    )?;
                }
            }
        }
    }

    Ok(())
}

fn publish_diagnostics<W: Write>(
    writer: &mut W,
    uri: &str,
    text: &str,
    targets: &[String],
) -> io::Result<()> {
    let mut diags = Vec::new();
    let mut extra_ports = Vec::new();
    let mut effective_targets: Vec<String> = targets.to_vec();
    if let Some(path_str) = uri.strip_prefix("file://") {
        let p = std::path::Path::new(path_str);
        let cfg = ports::discover_project_config(p);
        extra_ports = cfg.ports;
        if !cfg.targets.is_empty() {
            effective_targets = cfg.targets;
        }
    }
    let compile_res = match compiler::compile_with_ports(text, &extra_ports) {
        Ok(b) => Ok(b),
        Err(single_err) => {
            if let Some(path_str) = uri.strip_prefix("file://") {
                let p = std::path::Path::new(path_str);
                if p.exists() {
                    compiler::compile_file_with_ports(p, &extra_ports)
                } else {
                    Err(single_err)
                }
            } else {
                Err(single_err)
            }
        }
    };
    match compile_res {
        Err(err) => {
            let line = err.line.saturating_sub(1);
            let col = err.col.saturating_sub(1);
            diags.push(json!({
                "range": {
                    "start": { "line": line, "character": col },
                    "end": { "line": line, "character": col + 1 }
                },
                "severity": 1,
                "source": "yuai",
                "message": err.message
            }));
        }
        Ok(_) => {
            let port_res = if let Some(path_str) = uri.strip_prefix("file://") {
                let p = std::path::Path::new(path_str);
                if p.exists() {
                    ports::check_file_with_ports(p, &effective_targets, &extra_ports)
                } else {
                    ports::check_source_with_ports(text, &effective_targets, &extra_ports)
                }
            } else {
                ports::check_source_with_ports(text, &effective_targets, &extra_ports)
            };
            if let Ok(port_diags) = port_res {
                for d in port_diags {
                    let line = d.line.saturating_sub(1);
                    let col = d.col.saturating_sub(1);
                    let msg = match d.code {
                        "E0104" => format!(
                            "target component `<{}>` is not provided by: {} (provided by: {})",
                            d.prop_name,
                            d.missing_on.join(", "),
                            d.supported_on.join(", ")
                        ),
                        "E0105" | "E0106" => d.detail.clone().unwrap_or_else(|| {
                            format!("style property `{}` invalid on {}", d.prop_name, d.missing_on.join(", "))
                        }),
                        _ => format!(
                            "style property `{}` is not provided by: {} (provided by: {})",
                            d.prop_name,
                            d.missing_on.join(", "),
                            d.supported_on.join(", ")
                        ),
                    };
                    diags.push(json!({
                        "range": {
                            "start": { "line": line, "character": col },
                            "end": { "line": line, "character": col + d.line_text.trim().len().max(1) }
                        },
                        "severity": 1,
                        "code": d.code,
                        "source": "yuai-ports",
                        "message": msg
                    }));
                }
            }
        }
    }

    write_lsp_message(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": diags
            }
        }),
    )
}

fn hover_for_position(uri: &str, text: &str, line: usize, ch: usize) -> Option<JsonValue> {
    let line_str = text.lines().nth(line)?;
    let word = extract_word_at(line_str, ch)?;
    let extra_ports = uri
        .strip_prefix("file://")
        .map(|p| ports::discover_project_config(std::path::Path::new(p)).ports)
        .unwrap_or_default();
    let bundle = compiler::compile_with_ports(text, &extra_ports).ok()?;

    // Hover for target-provided components & widgets (matches both `gtk4::HeaderBar` and `HeaderBar`)
    if let Some(w) = bundle
        .widgets
        .iter()
        .find(|w| w.name == word || w.name.rsplit("::").next() == Some(word.as_str()))
    {
        let mut md = if let Some(pack) = &w.provider_pack {
            format!(
                "**pack component `{}`** *(pack `{}` for target `{}`)*\n",
                w.name,
                pack,
                w.provider_port.as_deref().unwrap_or("any")
            )
        } else if let Some(port) = &w.provider_port {
            format!("**target component `{}`** *(provided by target `{}`)*\n", w.name, port)
        } else {
            format!("**widget `{}`**\n", w.name)
        };
        if !w.style_groups.is_empty() {
            md.push_str(&format!("\n**Style groups:** `{}`\n", w.style_groups.join("`, `")));
        }
        if let Some(doc) = &w.doc {
            md.push_str(&format!("\n{}\n", doc));
        }
        if !w.properties.is_empty() {
            md.push_str("\n**Properties:**\n");
            for p in &w.properties {
                let req = if p.default.is_none() { " *(required)*" } else { "" };
                md.push_str(&format!("- `{}`: `{}`{}\n", p.name, p.ty, req));
            }
        }
        if !w.events.is_empty() {
            md.push_str("\n**Events:**\n");
            for ev in &w.events {
                let ps: Vec<String> = ev.params.iter().map(|p| format!("{}: {}", p.name, p.ty)).collect();
                md.push_str(&format!("- `{}({})`\n", ev.name, ps.join(", ")));
            }
        }
        if let Some(slots) = &w.slots {
            let mut list = Vec::new();
            if slots.default { list.push("default".to_string()); }
            for n in &slots.named { list.push(format!("`{}`", n)); }
            if !list.is_empty() {
                md.push_str(&format!("\n**Slots:** {}\n", list.join(", ")));
            }
        }
        return Some(json!({ "contents": { "kind": "markdown", "value": md } }));
    }

    if let Some(builtin_hover) = match word.as_str() {
        "type" => Some("**`type`** — Declare a record (`type Todo { id: ID }`) or tagged union (`type LoadError = Offline | Http(code: Int)`)."),
        "signal" => Some("**`signal`** — Reactive primitive: writable (`signal x = 0`), derived (`signal y => x * 2`), query/stream (`signal q => Src.query()`), or bound command (`signal cmd = Src.cmd`)."),
        "render" => Some("**`render { ... }`** — Component view block returning the declarative UI tree."),
        "Target" => Some("**`Target`** — Host target signal (`Target.port`, `Target.form`, `Target.scheme`, `Target.width`, `Target.supports(\"hover\")`)."),
        "is" => Some("**`is`** — Variant check operator (`toggle is Running`, `items is Ready`, `err is Unauthorized`)."),
        "bind" => Some("**`bind={signal}`** — Two-way input binding sugar (desugars to `value`/`checked` + `onInput`/`onChange`)."),
        _ => None,
    } {
        return Some(json!({ "contents": { "kind": "markdown", "value": builtin_hover } }));
    }

    if let Some(s) = bundle.schemas.iter().find(|s| s.name == word) {
        let fields = s
            .fields
            .iter()
            .map(|f| format!("  {}: {}", f.name, f.ty))
            .collect::<Vec<_>>()
            .join("\n");
        return Some(json!({
            "contents": { "kind": "markdown", "value": format!("```yuai\ntype {} {{\n{}\n}}\n```", s.name, fields) }
        }));
    }
    if let Some(en) = bundle.enums.iter().find(|e| e.name == word) {
        let variants = en
            .variants
            .iter()
            .map(|v| {
                if let Some(fields) = en.variant_payloads.get(v) {
                    let fs = fields
                        .iter()
                        .map(|f| format!("{}: {}", f.name, f.ty))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{}({})", v, fs)
                } else {
                    v.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" | ");
        return Some(json!({
            "contents": { "kind": "markdown", "value": format!("```yuai\ntype {} = {}\n```", en.name, variants) }
        }));
    }
    if let Some(src) = bundle.sources.iter().find(|s| s.name == word) {
        return Some(json!({
            "contents": {
                "kind": "markdown",
                "value": format!(
                    "**source `{}`**: {} queries, {} streams, {} commands",
                    src.name,
                    src.queries.len(),
                    src.streams.len(),
                    src.commands.len()
                )
            }
        }));
    }
    if let Some(comp) = bundle.components.iter().find(|c| c.name == word) {
        return Some(json!({
            "contents": {
                "kind": "markdown",
                "value": format!(
                    "**component `{}`**: {} properties, {} signals, {} derived, {} styles",
                    comp.name,
                    comp.properties.len(),
                    comp.states.len(),
                    comp.derived.len(),
                    comp.styles.len()
                )
            }
        }));
    }
    None
}

fn default_keyword_completions() -> Vec<JsonValue> {
    [
        ("type", "Declare a record or tagged union"),
        ("signal", "Declare a writable, derived, query, or bound-command signal"),
        ("component", "Declare a UI component"),
        ("render", "Component render block"),
        ("module", "Declare a module (can hold shared signals and functions)"),
        ("source", "Declare an external data source"),
        ("target", "Declare a named Target predicate"),
        ("Target", "Host target signal (port, form, scheme, width, supports)"),
        ("when", "Pattern-match a signal, tagged union, or target"),
        ("is", "Variant check operator"),
        ("bind", "Two-way input binding sugar"),
        ("test", "Declare an inline component or integration test"),
    ]
    .into_iter()
    .map(|(label, detail)| json!({ "label": label, "kind": 14, "detail": detail }))
    .collect()
}

fn completions_for_doc(text: &str) -> Vec<JsonValue> {
    let mut items = default_keyword_completions();
    if let Ok(bundle) = compiler::compile(text) {
        for s in &bundle.schemas {
            items.push(json!({ "label": s.name, "kind": 22, "detail": "type (record)" }));
        }
        for e in &bundle.enums {
            items.push(json!({ "label": e.name, "kind": 13, "detail": "type (union)" }));
        }
        for src in &bundle.sources {
            items.push(json!({ "label": src.name, "kind": 9, "detail": "source" }));
        }
        for st in &bundle.stores {
            items.push(json!({ "label": st.name, "kind": 9, "detail": "module (signals)" }));
        }
        for c in &bundle.components {
            items.push(json!({ "label": c.name, "kind": 7, "detail": "component" }));
        }
    }
    items
}

fn extract_word_at(line: &str, ch: usize) -> Option<String> {
    let bytes = line.as_bytes();
    if ch >= bytes.len() {
        return None;
    }
    let is_w = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !is_w(bytes[ch]) {
        return None;
    }
    let mut start = ch;
    while start > 0 && is_w(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = ch;
    while end < bytes.len() && is_w(bytes[end]) {
        end += 1;
    }
    Some(line[start..end].to_string())
}

fn read_lsp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<JsonValue>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
    }
    let len = match content_length {
        Some(l) => l,
        None => return Ok(None),
    };
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let val: JsonValue = serde_json::from_slice(&buf).unwrap_or(JsonValue::Null);
    Ok(Some(val))
}

fn write_lsp_message<W: Write>(writer: &mut W, msg: &JsonValue) -> io::Result<()> {
    let body = msg.to_string();
    write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    writer.flush()
}
