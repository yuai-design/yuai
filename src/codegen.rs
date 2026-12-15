use crate::ir::{Bundle, BundleRequires, EnumDef, ParamDef, PortDef};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

pub const CONTRACT_SPEC_VERSION: u16 = 2;

/// Language-agnostic, fully parsed Contract Spec JSON emitted by `yuai spec`.
/// External language libraries (`yuai-js`, `yuai-crystal`, `yuai-swift`, `yuai-rust`, etc.)
/// consume this spec directly—core `yuai` has zero knowledge of host/target languages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractSpec {
    pub spec_version: u16,
    pub entry: String,
    pub requires: BundleRequires,
    pub schemas: Vec<SpecSchema>,
    #[serde(default)]
    pub enums: Vec<EnumDef>,
    #[serde(default)]
    pub widgets: Vec<SpecWidget>,
    #[serde(default)]
    pub ports: Vec<PortDef>,
    #[serde(default)]
    pub stores: Vec<SpecStore>,
    pub sources: Vec<SpecSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecWidget {
    pub name: String,
    pub properties: Vec<SpecParam>,
    pub events: Vec<SpecEvent>,
    pub has_fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecEvent {
    pub name: String,
    pub params: Vec<SpecParam>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecStore {
    pub name: String,
    pub signals: Vec<SpecField>,
    pub derived: Vec<SpecField>,
    pub actions: Vec<SpecOperation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecSchema {
    pub name: String,
    pub fields: Vec<SpecField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecField {
    pub name: String,
    pub ty: TypeRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecSource {
    pub name: String,
    pub queries: Vec<SpecOperation>,
    pub streams: Vec<SpecOperation>,
    pub commands: Vec<SpecCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecOperation {
    pub name: String,
    pub params: Vec<SpecParam>,
    pub returns: TypeRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecCommand {
    pub name: String,
    pub params: Vec<SpecParam>,
    pub returns: TypeRef,
    pub invalidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecParam {
    pub name: String,
    pub ty: TypeRef,
    pub optional: bool,
    pub default: Option<serde_json::Value>,
}

/// Structured, pre-parsed type reference so external generators never have to parse type strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypeRef {
    Primitive { name: String },
    Schema { name: String },
    List { item: Box<TypeRef> },
    Map { key: Box<TypeRef>, value: Box<TypeRef> },
    Option { item: Box<TypeRef> },
    Result { ok: Box<TypeRef>, err: Box<TypeRef> },
    Signal { inner: Box<TypeRef> },
    QueryState { item: Box<TypeRef> },
    CommandState { ok: Box<TypeRef>, err: Box<TypeRef> },
}

/// Build the language-agnostic `ContractSpec` from a compiled `Bundle`.
pub fn build_contract_spec(bundle: &Bundle) -> ContractSpec {
    let schemas = bundle
        .schemas
        .iter()
        .map(|s| SpecSchema {
            name: s.name.clone(),
            fields: s
                .fields
                .iter()
                .map(|f| SpecField {
                    name: f.name.clone(),
                    ty: parse_type_ref(&f.ty),
                })
                .collect(),
        })
        .collect();

    let widgets = bundle
        .widgets
        .iter()
        .map(|w| SpecWidget {
            name: w.name.clone(),
            properties: w
                .properties
                .iter()
                .map(|p| SpecParam {
                    name: p.name.clone(),
                    ty: parse_type_ref(&p.ty),
                    optional: p.default.is_some(),
                    default: None,
                })
                .collect(),
            events: w
                .events
                .iter()
                .map(|e| SpecEvent {
                    name: e.name.clone(),
                    params: e.params.iter().map(to_spec_param).collect(),
                })
                .collect(),
            has_fallback: !w.fallback.is_empty(),
        })
        .collect();

    let stores = bundle
        .stores
        .iter()
        .map(|st| SpecStore {
            name: st.name.clone(),
            signals: st
                .signals
                .iter()
                .map(|s| SpecField {
                    name: s.name.clone(),
                    ty: parse_type_ref(&s.ty),
                })
                .collect(),
            derived: st
                .derived
                .iter()
                .map(|d| SpecField {
                    name: d.name.clone(),
                    ty: parse_type_ref(&d.ty),
                })
                .collect(),
            actions: st
                .actions
                .iter()
                .map(|a| SpecOperation {
                    name: a.name.clone(),
                    params: a.params.iter().map(to_spec_param).collect(),
                    returns: parse_type_ref(&a.return_ty),
                })
                .collect(),
        })
        .collect();

    let sources = bundle
        .sources
        .iter()
        .map(|src| SpecSource {
            name: src.name.clone(),
            queries: src
                .queries
                .iter()
                .map(|q| SpecOperation {
                    name: q.name.clone(),
                    params: q.params.iter().map(to_spec_param).collect(),
                    returns: parse_type_ref(&q.return_ty),
                })
                .collect(),
            streams: src
                .streams
                .iter()
                .map(|s| SpecOperation {
                    name: s.name.clone(),
                    params: s.params.iter().map(to_spec_param).collect(),
                    returns: parse_type_ref(&s.return_ty),
                })
                .collect(),
            commands: src
                .commands
                .iter()
                .map(|c| SpecCommand {
                    name: c.name.clone(),
                    params: c.params.iter().map(to_spec_param).collect(),
                    returns: parse_type_ref(&c.return_ty),
                    invalidates: c.invalidates.clone(),
                })
                .collect(),
        })
        .collect();

    ContractSpec {
        spec_version: CONTRACT_SPEC_VERSION,
        entry: bundle.entry.clone(),
        requires: bundle.requires.clone(),
        schemas,
        enums: bundle.enums.clone(),
        widgets,
        ports: bundle.ports.clone(),
        stores,
        sources,
    }
}

pub fn contract_spec_json(bundle: &Bundle) -> Result<String, String> {
    serde_json::to_string_pretty(&build_contract_spec(bundle)).map_err(|e| e.to_string())
}

/// Pipe the JSON `ContractSpec` into any external codegen plugin executable (e.g. `yuai-codegen-ts`).
pub fn run_codegen_plugin(bundle: &Bundle, plugin_cmd: &str) -> Result<String, String> {
    let spec_json = contract_spec_json(bundle)?;
    let mut child = Command::new(plugin_cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn codegen plugin '{}': {}", plugin_cmd, e))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(spec_json.as_bytes())
            .map_err(|e| format!("failed to write spec to plugin stdin: {}", e))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting on plugin '{}': {}", plugin_cmd, e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("plugin '{}' failed: {}", plugin_cmd, stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn to_spec_param(p: &ParamDef) -> SpecParam {
    SpecParam {
        name: p.name.clone(),
        ty: parse_type_ref(&p.ty),
        optional: p.default.is_some(),
        default: p.default.as_ref().map(|v| v.to_json()),
    }
}

pub fn parse_type_ref(raw: &str) -> TypeRef {
    let t = raw.trim();
    if let Some(inner) = strip_generic(t, "List") {
        return TypeRef::List {
            item: Box::new(parse_type_ref(inner)),
        };
    }
    if let Some(inner) = strip_generic(t, "Map") {
        let parts = split_top_level_comma(inner);
        let key = parts.first().copied().unwrap_or("String");
        let value = parts.get(1).copied().unwrap_or("Any");
        return TypeRef::Map {
            key: Box::new(parse_type_ref(key)),
            value: Box::new(parse_type_ref(value)),
        };
    }
    if let Some(inner) = strip_generic(t, "Option") {
        return TypeRef::Option {
            item: Box::new(parse_type_ref(inner)),
        };
    }
    if let Some(inner) = strip_generic(t, "Result") {
        let parts = split_top_level_comma(inner);
        let ok = parts.first().copied().unwrap_or("Unit");
        let err = parts.get(1).copied().unwrap_or("String");
        return TypeRef::Result {
            ok: Box::new(parse_type_ref(ok)),
            err: Box::new(parse_type_ref(err)),
        };
    }
    if let Some(inner) = strip_generic(t, "Signal") {
        return TypeRef::Signal {
            inner: Box::new(parse_type_ref(inner)),
        };
    }
    if let Some(inner) = strip_generic(t, "QueryState") {
        return TypeRef::QueryState {
            item: Box::new(parse_type_ref(inner)),
        };
    }
    if let Some(inner) = strip_generic(t, "CommandState") {
        let parts = split_top_level_comma(inner);
        let ok = parts.first().copied().unwrap_or("Unit");
        let err = parts.get(1).copied().unwrap_or("Any");
        return TypeRef::CommandState {
            ok: Box::new(parse_type_ref(ok)),
            err: Box::new(parse_type_ref(err)),
        };
    }
    match t {
        "ID" | "String" | "Int" | "Float" | "Bool" | "Unit" | "Bytes" | "Handle" | "Any" => {
            TypeRef::Primitive {
                name: t.to_string(),
            }
        }
        other => TypeRef::Schema {
            name: other.to_string(),
        },
    }
}

fn strip_generic<'a>(ty: &'a str, wrapper: &str) -> Option<&'a str> {
    ty.strip_prefix(wrapper)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn split_top_level_comma(s: &str) -> Vec<&str> {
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
