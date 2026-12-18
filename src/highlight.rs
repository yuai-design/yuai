use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightToken {
    pub kind: String,
    pub text: String,
}

const YUAI_KEYWORDS: &[&str] = &[
    "use",
    "module",
    "target",
    "type",
    "schema",
    "enum",
    "theme",
    "store",
    "test",
    "widget",
    "port",
    "form",
    "capabilities",
    "provides",
    "normalizes",
    "fallback",
    "source",
    "query",
    "stream",
    "command",
    "invalidates",
    "component",
    "property",
    "state",
    "signal",
    "event",
    "emit",
    "let",
    "style",
    "fun",
    "render",
    "when",
    "for",
    "of",
    "in",
    "is",
    "bind",
    "key",
    "if",
    "else",
    "true",
    "false",
    "null",
];

/// Tokenize a `.yuai` or shell snippet into semantic syntax-highlighting tokens.
pub fn tokenize(source: &str, lang: &str) -> Vec<HighlightToken> {
    match lang.to_lowercase().as_str() {
        "sh" | "bash" | "shell" | "terminal" => tokenize_shell(source),
        _ => tokenize_yuai(source),
    }
}

fn push_tok(out: &mut Vec<HighlightToken>, kind: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.kind == kind {
            last.text.push_str(text);
            return;
        }
    }
    out.push(HighlightToken {
        kind: kind.to_string(),
        text: text.to_string(),
    });
}

fn tokenize_shell(src: &str) -> Vec<HighlightToken> {
    let mut out = Vec::new();
    for (idx, line) in src.split('\n').enumerate() {
        if idx > 0 {
            push_tok(&mut out, "plain", "\n");
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            push_tok(&mut out, "comment", line);
        } else if !trimmed.is_empty() {
            let mut parts = line.splitn(2, ' ');
            let cmd = parts.next().unwrap_or("");
            push_tok(&mut out, "kw", cmd);
            if let Some(rest) = parts.next() {
                push_tok(&mut out, "plain", " ");
                push_tok(&mut out, "plain", rest);
            }
        }
    }
    out
}

fn tokenize_interpolation(src: &str, mut i: usize, out: &mut Vec<HighlightToken>) -> usize {
    let bytes = src.as_bytes();
    push_tok(out, "interp", "#{");
    i += 2;
    let expr_start = i;
    let mut depth = 1usize;
    let mut in_str = false;
    while i < bytes.len() && depth > 0 {
        if in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                if bytes[i + 1] == b'"' {
                    // Legacy `\"...\"` inside `#{...}`
                    in_str = false;
                }
                i += 2;
            } else if bytes[i] == b'"' {
                in_str = false;
                i += 1;
            } else {
                let ch = src[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
        } else if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
            in_str = true;
            i += 2;
        } else if bytes[i] == b'"' {
            in_str = true;
            i += 1;
        } else if bytes[i] == b'{' {
            depth += 1;
            i += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                break;
            }
            i += 1;
        } else {
            let ch = src[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    let expr_end = i;
    if expr_end > expr_start {
        for tok in tokenize_yuai(&src[expr_start..expr_end]) {
            push_tok(out, &tok.kind, &tok.text);
        }
    }
    if i < bytes.len() && bytes[i] == b'}' {
        push_tok(out, "interp", "}");
        i += 1;
    }
    i
}

fn tokenize_yuai(src: &str) -> Vec<HighlightToken> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Line comment
        if src[i..].starts_with("//") {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            push_tok(&mut out, "comment", &src[start..i]);
            continue;
        }

        // Standalone `#{...}` interpolation (e.g., inside `style` property values)
        if bytes[i] == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            i = tokenize_interpolation(src, i, &mut out);
            continue;
        }

        // String literal with recursive `#{...}` interpolation support (including nested quotes & braces)
        if bytes[i] == b'"' {
            let mut seg_start = i;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let esc_ch = src[i + 1..].chars().next().unwrap();
                    i += 1 + esc_ch.len_utf8();
                } else if bytes[i] == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    if i > seg_start {
                        push_tok(&mut out, "str", &src[seg_start..i]);
                    }
                    i = tokenize_interpolation(src, i, &mut out);
                    seg_start = i;
                } else if bytes[i] == b'"' {
                    i += 1;
                    if i > seg_start {
                        push_tok(&mut out, "str", &src[seg_start..i]);
                    }
                    closed = true;
                    break;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            if !closed && i > seg_start {
                push_tok(&mut out, "str", &src[seg_start..i]);
            }
            continue;
        }

        // Opening or closing UI tag: `<Tag`, `</Tag`, `::style`
        if bytes[i] == b'<' {
            let start = i;
            let mut j = i + 1;
            if j < bytes.len() && bytes[j] == b'/' {
                j += 1;
            }
            let ident_start = j;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || bytes[j] == b'.'
                    || bytes[j] == b':')
            {
                j += 1;
            }
            if j > ident_start {
                if j < bytes.len() && bytes[j] == b'>' {
                    j += 1;
                }
                push_tok(&mut out, "tag", &src[start..j]);
                i = j;
                continue;
            }
        }

        // Tag closing `/>` or `>`
        if src[i..].starts_with("/>") {
            push_tok(&mut out, "tag", "/>");
            i += 2;
            continue;
        }
        if bytes[i] == b'>' && (i == 0 || bytes[i - 1] != b'=') {
            push_tok(&mut out, "tag", ">");
            i += 1;
            continue;
        }

        // Identifiers / keywords / types / functions
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            let word = &src[start..i];
            let next_is_paren = src[i..].starts_with('(');
            let kind = if YUAI_KEYWORDS.contains(&word) {
                "kw"
            } else if word.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                "ty"
            } else if next_is_paren {
                "fn"
            } else {
                "plain"
            };
            push_tok(&mut out, kind, word);
            continue;
        }

        // Numbers
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            push_tok(&mut out, "num", &src[start..i]);
            continue;
        }

        // Single char fallback (UTF-8 safe)
        let ch = src[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        push_tok(&mut out, "plain", &src[i..next]);
        i = next;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_string_interpolation_with_nested_quotes_and_expressions() {
        let src = r##""Aloha — #{compact ? "Compact" : "Wide"} (#{Target.port}, #{count + 1})""##;
        let toks = tokenize(src, "yuai");
        let joined: String = toks.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(joined, src, "tokenizer must preserve exact source text");
        assert!(toks.iter().any(|t| t.kind == "interp" && t.text == "#{"));
        assert!(toks.iter().any(|t| t.kind == "interp" && t.text == "}"));
        assert!(toks.iter().any(|t| t.kind == "str" && t.text == "\"Compact\""));
        assert!(toks.iter().any(|t| t.kind == "str" && t.text == "\"Wide\""));
        assert!(toks.iter().any(|t| t.kind == "ty" && t.text == "Target"));
        assert!(toks.iter().any(|t| t.kind == "num" && t.text == "1"));
    }

    #[test]
    fn highlights_style_interpolation_delimiters() {
        let src = r##"style pill { color: #{active ? "#fff" : "#000"}; }"##;
        let toks = tokenize(src, "yuai");
        let joined: String = toks.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(joined, src);
        assert!(toks.iter().any(|t| t.kind == "interp" && t.text == "#{"));
        assert!(toks.iter().any(|t| t.kind == "interp" && t.text == "}"));
        assert!(toks.iter().any(|t| t.kind == "str" && t.text == "\"#fff\""));
    }
}
