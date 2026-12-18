use std::borrow::Cow;
use crate::ir::{Bundle, PortDef, StyleProp, StyleValue, TargetDef, TargetPredicate};
use crate::protocol::RenderedNode;
use base64::Engine;

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Lower a renderer-agnostic `Bundle`'s themes and structured `StyleDef`s (including `when target` rules)
/// into a static CSS stylesheet with native `@media` queries for Web hosts.
pub fn compile_css(bundle: &Bundle) -> String {
    let mut css = String::new();
    // 1. Design system theme tokens (`theme { ... }`)
    for theme in &bundle.themes {
        if !theme.tokens.is_empty() {
            css.push_str(":root {\n");
            for (k, v) in &theme.tokens {
                css.push_str(&format!("  --y-theme-{}: {};\n", css_var_slug(k), v));
            }
            css.push_str("}\n");
        }
        for rule in &theme.rules {
            match lower_web_media(&rule.predicate, &bundle.targets, &bundle.ports) {
                WebMedia::Never => {}
                WebMedia::Always => {
                    css.push_str(":root {\n");
                    for (k, v) in &rule.tokens {
                        css.push_str(&format!("  --y-theme-{}: {};\n", css_var_slug(k), v));
                    }
                    css.push_str("}\n");
                }
                WebMedia::Media(query) => {
                    css.push_str(&format!("@media {} {{\n  :root {{\n", query));
                    for (k, v) in &rule.tokens {
                        css.push_str(&format!("    --y-theme-{}: {};\n", css_var_slug(k), v));
                    }
                    css.push_str("  }\n}\n");
                }
            }
        }
    }

    // 2. Module-level shared styles + component-local styles
    let all_styles = bundle
        .styles
        .iter()
        .chain(bundle.components.iter().flat_map(|c| c.styles.iter()));

    for style in all_styles {
        let style_slug = css_var_slug(&style.name);
        if !style.props.is_empty() {
            css.push('.');
            css.push_str(&style.class_name);
            css.push_str(" {\n");
            write_css_props(&style.props, &style_slug, "  ", &mut css);
            css.push_str("}\n");
        }
        for (rule_idx, rule) in style.rules.iter().enumerate() {
            match lower_web_media(&rule.predicate, &bundle.targets, &bundle.ports) {
                WebMedia::Never => {}
                WebMedia::Always => {
                    css.push('.');
                    css.push_str(&style.class_name);
                    css.push_str(" {\n");
                    write_css_props(&rule.props, &style_slug, "  ", &mut css);
                    css.push_str("}\n");
                }
                WebMedia::Media(query) => {
                    let rule_slug = format!("{}--r{}", style_slug, rule_idx);
                    css.push_str(&format!("@media {} {{\n", query));
                    css.push_str(&format!("  .{} {{\n", style.class_name));
                    write_css_props(&rule.props, &rule_slug, "    ", &mut css);
                    css.push_str("  }\n}\n");
                }
            }
        }
        for srule in &style.state_rules {
            let state_slug = format!("{}--{}", style_slug, css_var_slug(&srule.state));
            let pseudo = match srule.state.as_str() {
                "hover" => ":hover",
                "focus" => ":focus-visible",
                "active" => ":active",
                "disabled" => ":disabled",
                other => {
                    css.push_str(&format!(".{}:{} {{\n", style.class_name, other));
                    write_css_props(&srule.props, &state_slug, "  ", &mut css);
                    css.push_str("}\n");
                    continue;
                }
            };
            css.push_str(&format!(".{}{} {{\n", style.class_name, pseudo));
            write_css_props(&srule.props, &state_slug, "  ", &mut css);
            css.push_str("}\n");
        }
    }
    css
}

fn write_css_props(props: &[StyleProp], style_slug: &str, indent: &str, css: &mut String) {
    for prop in props {
        let css_name = map_css_prop_name(&prop.name);
        match &prop.value {
            StyleValue::Static(val) => {
                let resolved = expand_css_theme_tokens(val);
                css.push_str(&format!("{}{}: {};\n", indent, css_name, resolved));
            }
            StyleValue::Dynamic(_) => {
                css.push_str(&format!(
                    "{}{}: var(--y-{}--{});\n",
                    indent,
                    css_name,
                    style_slug,
                    css_var_slug(&prop.name)
                ));
            }
        }
    }
}

/// Replace `$token` references inside CSS property values with `var(--y-theme-token)`.
fn expand_css_theme_tokens(val: &str) -> String {
    if !val.contains('$') {
        return val.to_string();
    }
    let mut out = String::with_capacity(val.len() + 16);
    let bytes = val.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            if j > start {
                let tok = &val[start..j];
                out.push_str("var(--y-theme-");
                out.push_str(&css_var_slug(tok));
                out.push(')');
                i = j;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn map_css_prop_name(name: &str) -> &str {
    match name {
        "corner-radius" => "border-radius",
        other => other,
    }
}

pub(crate) enum WebMedia {
    Always,
    Never,
    Media(String),
}

pub(crate) fn lower_web_media(pred: &TargetPredicate, named: &[TargetDef], ports: &[PortDef]) -> WebMedia {
    match pred {
        TargetPredicate::Any => WebMedia::Always,
        TargetPredicate::Port(p) => {
            if p.eq_ignore_ascii_case("web") {
                WebMedia::Always
            } else {
                WebMedia::Never
            }
        }
        TargetPredicate::Pack(p) => {
            if ports
                .iter()
                .any(|d| d.name.eq_ignore_ascii_case(p) && d.is_compatible_with("web"))
            {
                WebMedia::Always
            } else {
                WebMedia::Never
            }
        }
        TargetPredicate::Form(f) => match f.to_lowercase().as_str() {
            "mobile" => WebMedia::Media("(max-width: 639px)".into()),
            "tablet" => WebMedia::Media("(min-width: 640px) and (max-width: 1023px)".into()),
            "desktop" => WebMedia::Media("(min-width: 1024px)".into()),
            _ => WebMedia::Never,
        },
        TargetPredicate::Scheme(s) => {
            WebMedia::Media(format!("(prefers-color-scheme: {})", s.to_lowercase()))
        }
        TargetPredicate::Supports(cap) => match cap.to_lowercase().as_str() {
            "hover" => WebMedia::Media("(hover: hover)".into()),
            "touch" => WebMedia::Media("(pointer: coarse)".into()),
            _ => WebMedia::Never,
        },
        TargetPredicate::WidthLt(w) => {
            WebMedia::Media(format!("(max-width: {}px)", w.saturating_sub(1)))
        }
        TargetPredicate::WidthGte(w) => WebMedia::Media(format!("(min-width: {}px)", w)),
        TargetPredicate::VersionGte(_)
        | TargetPredicate::VersionLt(_)
        | TargetPredicate::PackVersionGte(_, _)
        | TargetPredicate::PackVersionLt(_, _) => WebMedia::Always,
        TargetPredicate::Named(name) => named
            .iter()
            .find(|t| t.name == *name)
            .map(|t| lower_web_media(&t.predicate, named, ports))
            .unwrap_or(WebMedia::Never),
        TargetPredicate::Not(_) => WebMedia::Never,
        TargetPredicate::And(a, b) => match (
            lower_web_media(a, named, ports),
            lower_web_media(b, named, ports),
        ) {
            (WebMedia::Never, _) | (_, WebMedia::Never) => WebMedia::Never,
            (WebMedia::Always, x) | (x, WebMedia::Always) => x,
            (WebMedia::Media(ma), WebMedia::Media(mb)) => {
                WebMedia::Media(format!("{} and {}", ma, mb))
            }
        },
        TargetPredicate::Or(a, b) => match (
            lower_web_media(a, named, ports),
            lower_web_media(b, named, ports),
        ) {
            (WebMedia::Always, _) | (_, WebMedia::Always) => WebMedia::Always,
            (WebMedia::Never, x) | (x, WebMedia::Never) => x,
            (WebMedia::Media(ma), WebMedia::Media(mb)) => {
                if ma == mb {
                    WebMedia::Media(ma)
                } else {
                    WebMedia::Media(format!("{}, {}", ma, mb))
                }
            }
        },
    }
}

/// Map portable UI primitives, `web::*`, and pack components (`pack::Name` -> `<pack-name>`) to semantic HTML tags.
fn map_tag(tag: &str) -> (Cow<'_, str>, Option<&'static str>) {
    if let Some(native_html) = tag.strip_prefix("web::") {
        return (Cow::Borrowed(native_html), None);
    }
    if tag.contains("::") {
        return (Cow::Owned(tag.replace("::", "-").to_ascii_lowercase()), None);
    }
    let mapped = match tag {
        "Box" => ("div", None),
        "Column" => ("div", Some("display: flex; flex-direction: column")),
        "Row" => ("div", Some("display: flex; flex-direction: row")),
        "Spacer" => ("div", Some("flex: 1 1 auto")),
        "Heading" => ("h1", None),
        "Text" => ("p", None),
        "Span" => ("span", None),
        "Code" => ("pre", None),
        "Link" => ("a", None),
        "Button" => ("button", None),
        "Input" => ("input", None),
        "Textarea" => ("textarea", None),
        "Select" => ("select", None),
        "Option" => ("option", None),
        "Checkbox" => ("input", None),
        "Toggle" => ("input", None),
        "Form" => ("form", None),
        "List" => ("ul", None),
        "Item" => ("li", None),
        "Divider" => ("hr", None),
        "Layer" => ("div", Some("position: fixed; inset: 0; z-index: 1000")),
        "ScrollView" => ("div", Some("overflow: auto")),
        "VirtualList" => ("div", Some("overflow: auto")),
        other => (other, None),
    };
    (Cow::Borrowed(mapped.0), mapped.1)
}

/// Render a VM's current node tree to HTML with `data-y` anchors for hydration & delta patching.
pub fn render_nodes_html(nodes: &[RenderedNode]) -> String {
    let mut out = String::new();
    for node in nodes {
        render_node_html(node, &mut out);
    }
    out
}

/// Render a complete, SEO-indexable static HTML document that can seamlessly hydrate
/// into a live client-side Wasm VM from its embedded `.ysnap` snapshot.
pub fn render_static_document(
    nodes: &[RenderedNode],
    snapshot_bytes: &[u8],
    title: &str,
    description: &str,
    css_href: &str,
    hydrate_script: Option<&str>,
) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(snapshot_bytes);
    let body_html = render_nodes_html(nodes);
    let script_tag = match hydrate_script {
        Some(src) => format!(
            "\n  <script type=\"module\" src=\"{}\"></script>",
            escape_attr(src)
        ),
        None => String::new(),
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{title}</title>
  <meta name="description" content="{desc}" />
  <meta property="og:title" content="{title}" />
  <meta property="og:description" content="{desc}" />
  <meta property="og:type" content="website" />
  <link rel="stylesheet" href="{css}" />
</head>
<body>
  <div data-yuai-root>{body}</div>
  <script id="yuai-snapshot" type="application/yuai-snapshot">{snap}</script>{script}
</body>
</html>
"#,
        title = escape_html(title),
        desc = escape_attr(description),
        css = escape_attr(css_href),
        body = body_html,
        snap = b64,
        script = script_tag,
    )
}

/// Render a full HTML fragment including lowered `<style>` and optional embedded base64 snapshot.
pub fn render_ssr_fragment(
    bundle: &Bundle,
    nodes: &[RenderedNode],
    snapshot_bytes: Option<&[u8]>,
) -> String {
    let css = compile_css(bundle);
    let mut out = String::new();
    if !css.trim().is_empty() {
        out.push_str("<style data-yuai-css>");
        out.push_str(&css);
        out.push_str("</style>\n");
    }
    out.push_str("<div data-yuai-root>");
    out.push_str(&render_nodes_html(nodes));
    out.push_str("</div>");
    if let Some(bytes) = snapshot_bytes {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        out.push_str("\n<script type=\"application/yuai-snapshot\">");
        out.push_str(&b64);
        out.push_str("</script>");
    }
    out
}

const BOOLEAN_HTML_ATTRS: &[&str] = &[
    "disabled",
    "checked",
    "readonly",
    "hidden",
    "selected",
    "autofocus",
    "required",
    "multiple",
    "open",
];

fn render_node_html(node: &RenderedNode, out: &mut String) {
    match node {
        RenderedNode::Text { id, text } => {
            out.push_str(&format!(
                "<span data-y=\"{}\">{}</span>",
                id,
                escape_html(text)
            ));
        }
        RenderedNode::Element {
            id,
            tag,
            style_id,
            extra_style_ids,
            style_props,
            attrs,
            props,
            events,
            children,
        } => {
            let (html_tag, default_style) = map_tag(tag);
            out.push('<');
            out.push_str(&html_tag);
            out.push_str(&format!(" data-y=\"{}\"", id));
            if !events.is_empty() {
                out.push_str(&format!(" data-y-on=\"{}\"", events.join(",")));
            }

            // Combine style_id + extra_style_ids with any explicit class attribute
            let mut class_parts = Vec::new();
            if let Some(sid) = style_id {
                class_parts.push(sid.as_str());
            }
            for extra in extra_style_ids {
                class_parts.push(extra.as_str());
            }
            if let Some(c) = attrs.get("class") {
                class_parts.push(c.as_str());
            }
            if !class_parts.is_empty() {
                out.push_str(" class=\"");
                out.push_str(&escape_attr(&class_parts.join(" ")));
                out.push('"');
            }

            // Combine default primitive style + positioned Layer coordinates + dynamic style_props
            let mut inline_styles = Vec::new();
            if tag == "Layer" && (attrs.contains_key("x") || attrs.contains_key("y")) {
                let x = attrs.get("x").map(String::as_str).unwrap_or("0");
                let y = attrs.get("y").map(String::as_str).unwrap_or("0");
                inline_styles.push(format!(
                    "position: fixed; left: {}px; top: {}px; z-index: 1000",
                    x, y
                ));
            } else if let Some(ds) = default_style {
                inline_styles.push(ds.to_string());
            }
            for (k, v) in style_props {
                inline_styles.push(format!(
                    "--y-{}: {}",
                    css_var_slug(k),
                    sanitize_css_var_value(v)
                ));
            }
            if let Some(s) = attrs.get("style") {
                inline_styles.push(s.clone());
            }
            if !inline_styles.is_empty() {
                out.push_str(" style=\"");
                out.push_str(&escape_attr(&inline_styles.join("; ")));
                out.push('"');
            }

            if tag == "Checkbox" && !attrs.contains_key("type") {
                out.push_str(" type=\"checkbox\"");
            } else if tag == "Toggle" {
                if !attrs.contains_key("type") {
                    out.push_str(" type=\"checkbox\"");
                }
                if !attrs.contains_key("a11y-role") && !attrs.contains_key("role") {
                    out.push_str(" role=\"switch\"");
                }
            }

            for (k, v) in attrs {
                if k == "class"
                    || k == "style"
                    || k == "yuai:key"
                    || (tag == "Layer" && (k == "x" || k == "y"))
                {
                    continue;
                }
                // Lower Yuai first-class semantic protocol (`yuai:*`) & legacy a11y attributes to standard HTML/ARIA
                let html_attr = match k.as_str() {
                    "yuai:role" | "a11y-role" => "role",
                    "yuai:label" | "a11y-label" => "aria-label",
                    "yuai:hint" | "a11y-hint" => "aria-description",
                    "yuai:live" | "a11y-live" => "aria-live",
                    "yuai:expanded" => "aria-expanded",
                    "yuai:selected" => "aria-selected",
                    "yuai:disabled" => "aria-disabled",
                    "yuai:test-id" => "data-testid",
                    "yuai:tooltip" | "tooltip" => "title",
                    "yuai:autofocus" => "autofocus",
                    "yuai:focus-trap" => "data-yuai-focus-trap",
                    "tooltip-title" => "data-tooltip-title",
                    other => other,
                };
                if BOOLEAN_HTML_ATTRS.contains(&html_attr) {
                    let is_true = match props.get(k) {
                        Some(crate::value::Value::Bool(b)) => *b,
                        Some(crate::value::Value::Null) => false,
                        Some(other) => other.is_truthy(),
                        None => !v.is_empty() && v != "false",
                    };
                    if is_true {
                        out.push(' ');
                        out.push_str(html_attr);
                    }
                    continue;
                }
                let safe_v = if matches!(html_attr, "href" | "src" | "action" | "formaction") {
                    sanitize_url(v)
                } else {
                    v.as_str()
                };
                out.push(' ');
                out.push_str(html_attr);
                out.push_str("=\"");
                out.push_str(&escape_attr(safe_v));
                out.push('"');
            }

            if VOID_TAGS.contains(&html_tag.as_ref()) {
                out.push_str(" />");
                return;
            }
            out.push('>');
            for child in children {
                render_node_html(child, out);
            }
            out.push_str("</");
            out.push_str(&html_tag);
            out.push('>');
        }
    }
}

fn css_var_slug(prop: &str) -> String {
    prop.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '-' })
        .collect()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(s: &str) -> String {
    escape_html(s).replace('"', "&quot;")
}

/// Reject dangerous URL schemes (`javascript:`, `vbscript:`, `data:text/html`) in `href`/`src`/`action`.
pub fn sanitize_url(raw: &str) -> &str {
    let trimmed = raw.trim();
    let normalized: String = trimmed
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if normalized.starts_with("javascript:")
        || normalized.starts_with("vbscript:")
        || normalized.starts_with("data:text/html")
    {
        return "";
    }
    trimmed
}

/// Strip CSS declaration breakout characters (`;`, `{`, `}`, newlines, comments) from dynamic `--y-*` values.
pub fn sanitize_css_var_value(raw: &str) -> String {
    raw.replace("/*", "")
        .chars()
        .filter(|c| !matches!(c, ';' | '{' | '}' | '\r' | '\n'))
        .collect()
}
