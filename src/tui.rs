use crate::ir::{Bundle, StyleValue};
use crate::protocol::RenderedNode;
use std::collections::BTreeMap;

/// ANSI / Unicode Terminal Output Driver.
/// Consumes the exact same `Bundle` and `RenderedNode` tree as `html.rs` — proving
/// renderer-agnostic portability across Web, Terminal, and Native targets.
pub fn render_tui(bundle: &Bundle, nodes: &[RenderedNode], color: bool) -> String {
    let mut lines = Vec::new();
    for node in nodes {
        lines.extend(render_node(bundle, node, color));
    }
    lines.join("\n")
}

fn resolve_styles(
    bundle: &Bundle,
    style_id: Option<&str>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(sid) = style_id {
        if let Some(sdef) = bundle.find_style(sid) {
            for prop in &sdef.props {
                if let StyleValue::Static(v) = &prop.value {
                    map.insert(prop.name.clone(), v.clone());
                }
            }
        }
    }
    for (k, v) in overrides {
        let base_key = k.rsplit("--").next().unwrap_or(k);
        map.insert(base_key.to_string(), v.clone());
    }
    map
}

fn render_node(bundle: &Bundle, node: &RenderedNode, color: bool) -> Vec<String> {
    match node {
        RenderedNode::Text { text, .. } => vec![text.clone()],
        RenderedNode::Element {
            id,
            tag,
            style_id,
            extra_style_ids: _,
            style_props,
            attrs,
            props: _,
            events,
            children,
        } => {
            let styles = resolve_styles(bundle, style_id.as_deref(), style_props);
            let is_interactive = !events.is_empty();

            let mut out = match tag.as_str() {
                "Heading" | "h1" | "h2" | "h3" => {
                    let text = collect_inline_text(bundle, children, &styles, color);
                    let styled = ansi_wrap(&text, &["1", "36"], color);
                    let underline = "─".repeat(visible_len(&text).max(4));
                    let ul = ansi_wrap(&underline, &["2", "36"], color);
                    vec![styled, ul]
                }
                "Input" | "input" => {
                    let val = attrs.get("value").map(String::as_str).unwrap_or("");
                    let ph = attrs.get("placeholder").map(String::as_str).unwrap_or("");
                    let inner = if val.is_empty() {
                        ansi_wrap(ph, &["2"], color)
                    } else {
                        val.to_string()
                    };
                    let width = visible_len(&inner).max(20);
                    let pad = " ".repeat(width.saturating_sub(visible_len(&inner)));
                    let hint = ansi_wrap(&format!("#{}", id), &["2"], color);
                    vec![format!("[ {}{} ] {}", inner, pad, hint)]
                }
                "Button" | "button" => {
                    let label = collect_inline_text(bundle, children, &styles, color);
                    let btn = format!("[ {} ]", label);
                    vec![ansi_wrap(&btn, &["1", "32"], color)]
                }
                "Item" | "li" => {
                    let text = collect_inline_text(bundle, children, &styles, color);
                    let bullet = if is_interactive { "▸" } else { "•" };
                    let styled = apply_text_styles(&text, &styles, color);
                    let hint = if is_interactive {
                        format!(" {}", ansi_wrap(&format!("(#{})", id), &["2"], color))
                    } else {
                        String::new()
                    };
                    vec![format!("  {} {}{}", bullet, styled, hint)]
                }
                "Row" => render_row(bundle, children, &styles, color),
                "Text" | "p" | "span" => {
                    let text = collect_inline_text(bundle, children, &styles, color);
                    vec![apply_text_styles(&text, &styles, color)]
                }
                _ => {
                    let is_row = styles.get("display").map(String::as_str) == Some("flex")
                        && styles.get("flex-direction").map(String::as_str) != Some("column")
                        && !matches!(tag.as_str(), "section" | "div" | "ul" | "List" | "Column" | "Box");
                    if is_row {
                        render_row(bundle, children, &styles, color)
                    } else {
                        let mut lines = Vec::new();
                        for child in children {
                            lines.extend(render_node(bundle, child, color));
                        }
                        lines
                    }
                }
            };

            if styles.contains_key("border") {
                out = draw_box(out, color);
            }
            out
        }
    }
}

fn render_row(
    bundle: &Bundle,
    children: &[RenderedNode],
    styles: &BTreeMap<String, String>,
    color: bool,
) -> Vec<String> {
    let gap = if styles.contains_key("gap") { "  " } else { " " };
    let parts: Vec<String> = children
        .iter()
        .map(|c| render_node(bundle, c, color).join(" "))
        .collect();
    vec![parts.join(gap)]
}

fn collect_inline_text(
    bundle: &Bundle,
    children: &[RenderedNode],
    _styles: &BTreeMap<String, String>,
    color: bool,
) -> String {
    let mut parts = Vec::new();
    for child in children {
        match child {
            RenderedNode::Text { text, .. } => parts.push(text.clone()),
            _ => parts.push(render_node(bundle, child, color).join(" ")),
        }
    }
    parts.join(" ")
}

fn apply_text_styles(text: &str, styles: &BTreeMap<String, String>, color: bool) -> String {
    let mut codes: Vec<&str> = Vec::new();
    if styles.get("text-decoration").map(String::as_str) == Some("line-through") {
        codes.push("9");
        codes.push("2");
    }
    if styles.get("font-weight").map(String::as_str) == Some("bold") {
        codes.push("1");
    }
    if let Some(c) = styles.get("color") {
        match c.as_str() {
            "red" => codes.push("31"),
            "green" => codes.push("32"),
            "yellow" => codes.push("33"),
            "blue" => codes.push("34"),
            "magenta" => codes.push("35"),
            "cyan" => codes.push("36"),
            "gray" | "grey" | "dim" => codes.push("2"),
            _ => {}
        }
    }
    if codes.is_empty() {
        text.to_string()
    } else {
        ansi_wrap(text, &codes, color)
    }
}

fn draw_box(lines: Vec<String>, color: bool) -> Vec<String> {
    let inner_w = lines.iter().map(|l| visible_len(l)).max().unwrap_or(10).max(10);
    let top = ansi_wrap(&format!("┌{}┐", "─".repeat(inner_w + 2)), &["2"], color);
    let bot = ansi_wrap(&format!("└{}┘", "─".repeat(inner_w + 2)), &["2"], color);
    let bar = ansi_wrap("│", &["2"], color);
    let mut out = Vec::with_capacity(lines.len() + 2);
    out.push(top);
    for line in lines {
        let pad = " ".repeat(inner_w.saturating_sub(visible_len(&line)));
        out.push(format!("{} {}{} {}", bar, line, pad, bar));
    }
    out.push(bot);
    out
}

fn ansi_wrap(text: &str, codes: &[&str], color: bool) -> String {
    if !color || codes.is_empty() {
        return text.to_string();
    }
    format!("\x1b[{}m{}\x1b[0m", codes.join(";"), text)
}

fn visible_len(s: &str) -> usize {
    let mut len = 0;
    let mut in_esc = false;
    for c in s.chars() {
        if in_esc {
            if c == 'm' {
                in_esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            in_esc = true;
            continue;
        }
        len += 1;
    }
    len
}
