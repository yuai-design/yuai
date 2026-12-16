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

        // String literal
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            push_tok(&mut out, "str", &src[start..i]);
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
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b':')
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
