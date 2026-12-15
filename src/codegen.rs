use crate::ir::{Bundle, BundleRequires, ParamDef, SourceDef};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

pub const CONTRACT_SPEC_VERSION: u16 = 1;

/// Language-agnostic, fully parsed Contract Spec JSON emitted by `yuai spec` / `yuai codegen --lang json`.
/// External integration libraries (Crystal, TypeScript, Rust, Swift, Go, etc.) consume this spec
/// directly without needing to parse Yuai syntax or type strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractSpec {
    pub spec_version: u16,
    pub entry: String,
    pub requires: BundleRequires,
    pub schemas: Vec<SpecSchema>,
    pub sources: Vec<SpecSource>,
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
    Option { item: Box<TypeRef> },
    Result { ok: Box<TypeRef>, err: Box<TypeRef> },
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
        sources,
    }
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
    if let Some(inner) = strip_generic(t, "Option") {
        return TypeRef::Option {
            item: Box::new(parse_type_ref(inner)),
        };
    }
    if let Some(inner) = strip_generic(t, "Result") {
        let mut parts = split_top_level_comma(inner);
        let ok = parts.first().copied().unwrap_or("Unit");
        let err = parts.get(1).copied().unwrap_or("String");
        let _ = &mut parts;
        return TypeRef::Result {
            ok: Box::new(parse_type_ref(ok)),
            err: Box::new(parse_type_ref(err)),
        };
    }
    match t {
        "ID" | "String" | "Int" | "Float" | "Bool" | "Unit" => TypeRef::Primitive {
            name: t.to_string(),
        },
        other => TypeRef::Schema {
            name: other.to_string(),
        },
    }
}

/// Pipe the JSON `ContractSpec` into any external codegen plugin executable (protoc-gen style).
pub fn run_codegen_plugin(bundle: &Bundle, plugin_cmd: &str) -> Result<String, String> {
    let spec_json = serde_json::to_string_pretty(&build_contract_spec(bundle))
        .map_err(|e| e.to_string())?;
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

/// Generate bindings using a built-in generator (`json`/`spec`, `crystal`, `ts`, `rust`, `swift`).
pub fn generate_bindings(bundle: &Bundle, lang: &str) -> Result<String, String> {
    match lang.to_lowercase().as_str() {
        "json" | "spec" => serde_json::to_string_pretty(&build_contract_spec(bundle))
            .map_err(|e| e.to_string()),
        "cr" | "crystal" => Ok(gen_crystal(bundle)),
        "ts" | "typescript" => Ok(gen_typescript(bundle)),
        "rs" | "rust" => Ok(gen_rust(bundle)),
        "swift" => Ok(gen_swift(bundle)),
        other => Err(format!(
            "unsupported codegen language '{}' (supported: json, crystal, ts, rust, swift; or use --plugin <cmd>)",
            other
        )),
    }
}

fn gen_crystal(bundle: &Bundle) -> String {
    let mut out = String::from(
        "# Generated by `yuai codegen --lang crystal` — do not edit manually.\nrequire \"json\"\n\nmodule YuaiContracts\n",
    );
    for schema in &bundle.schemas {
        out.push_str(&format!("  struct {}\n", schema.name));
        out.push_str("    include JSON::Serializable\n\n");
        for f in &schema.fields {
            out.push_str(&format!(
                "    getter {} : {}\n",
                f.name,
                map_crystal_type(&parse_type_ref(&f.ty))
            ));
        }
        out.push_str("\n    def initialize(");
        let init_params = schema
            .fields
            .iter()
            .map(|f| {
                format!(
                    "@{} : {}",
                    f.name,
                    map_crystal_type(&parse_type_ref(&f.ty))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&init_params);
        out.push_str(")\n    end\n  end\n\n");
    }

    for src in &bundle.sources {
        out.push_str(&format!("  module {}Provider\n", src.name));
        for q in &src.queries {
            let params = format_crystal_params(&q.params);
            out.push_str(&format!(
                "    abstract def query_{}({}) : {}\n",
                q.name,
                params,
                map_crystal_type(&parse_type_ref(&q.return_ty))
            ));
        }
        for s in &src.streams {
            let params = format_crystal_params(&s.params);
            out.push_str(&format!(
                "    abstract def stream_{}({}) : Channel({})\n",
                s.name,
                params,
                map_crystal_type(&parse_type_ref(&s.return_ty))
            ));
        }
        for c in &src.commands {
            let params = format_crystal_params(&c.params);
            out.push_str(&format!(
                "    abstract def command_{}({}) : {}\n",
                c.name,
                params,
                map_crystal_type(&parse_type_ref(&c.return_ty))
            ));
        }
        out.push_str("  end\n\n");
    }

    out.push_str("end\n");
    out
}

fn format_crystal_params(params: &[ParamDef]) -> String {
    params
        .iter()
        .map(|p| {
            let ty = map_crystal_type(&parse_type_ref(&p.ty));
            if p.default.is_some() {
                format!("{} : {}? = nil", p.name, ty)
            } else {
                format!("{} : {}", p.name, ty)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn map_crystal_type(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Primitive { name } => match name.as_str() {
            "ID" | "String" => "String".into(),
            "Int" => "Int64".into(),
            "Float" => "Float64".into(),
            "Bool" => "Bool".into(),
            "Unit" => "Nil".into(),
            other => other.into(),
        },
        TypeRef::Schema { name } => name.clone(),
        TypeRef::List { item } => format!("Array({})", map_crystal_type(item)),
        TypeRef::Option { item } => format!("{}?", map_crystal_type(item)),
        TypeRef::Result { ok, .. } => map_crystal_type(ok),
    }
}

fn gen_typescript(bundle: &Bundle) -> String {
    let mut out = String::from("// Generated by `yuai codegen --lang ts` — do not edit manually.\n\n");
    for schema in &bundle.schemas {
        out.push_str(&format!("export interface {} {{\n", schema.name));
        for f in &schema.fields {
            out.push_str(&format!("  {}: {};\n", f.name, map_ts_type(&parse_type_ref(&f.ty))));
        }
        out.push_str("}\n\n");
    }

    for src in &bundle.sources {
        out.push_str(&format!("export interface {}Provider {{\n", src.name));
        if !src.queries.is_empty() {
            out.push_str("  queries: {\n");
            for q in &src.queries {
                let args = format_ts_args(&q.params);
                let ret = map_ts_type(&parse_type_ref(&q.return_ty));
                out.push_str(&format!(
                    "    {}(args: {{ {} }}): {} | Promise<{}>;\n",
                    q.name, args, ret, ret
                ));
            }
            out.push_str("  };\n");
        }
        if !src.streams.is_empty() {
            out.push_str("  streams: {\n");
            for s in &src.streams {
                let args = format_ts_args(&s.params);
                let ret = map_ts_type(&parse_type_ref(&s.return_ty));
                out.push_str(&format!(
                    "    {}(args: {{ {} }}, push: (val: {}) => void): () => void;\n",
                    s.name, args, ret
                ));
            }
            out.push_str("  };\n");
        }
        if !src.commands.is_empty() {
            out.push_str("  commands: {\n");
            for c in &src.commands {
                let args = format_ts_args(&c.params);
                let ret = map_ts_type(&parse_type_ref(&c.return_ty));
                out.push_str(&format!(
                    "    {}(args: {{ {} }}): {} | Promise<{}>;\n",
                    c.name, args, ret, ret
                ));
            }
            out.push_str("  };\n");
        }
        out.push_str("}\n\n");
    }

    out.push_str("export interface YuaiSources {\n");
    for src in &bundle.sources {
        out.push_str(&format!("  {}: {}Provider;\n", src.name, src.name));
    }
    out.push_str("}\n");
    out
}

fn format_ts_args(params: &[ParamDef]) -> String {
    params
        .iter()
        .map(|p| {
            let opt = if p.default.is_some() { "?" } else { "" };
            format!("{}{}: {}", p.name, opt, map_ts_type(&parse_type_ref(&p.ty)))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn map_ts_type(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Primitive { name } => match name.as_str() {
            "ID" | "String" => "string".into(),
            "Int" | "Float" => "number".into(),
            "Bool" => "boolean".into(),
            "Unit" => "void".into(),
            other => other.into(),
        },
        TypeRef::Schema { name } => name.clone(),
        TypeRef::List { item } => format!("Array<{}>", map_ts_type(item)),
        TypeRef::Option { item } => format!("{} | null", map_ts_type(item)),
        TypeRef::Result { ok, .. } => map_ts_type(ok),
    }
}

fn gen_rust(bundle: &Bundle) -> String {
    let mut out = String::from(
        "// Generated by `yuai codegen --lang rust` — do not edit manually.\nuse serde::{Deserialize, Serialize};\n\n",
    );
    for schema in &bundle.schemas {
        out.push_str("#[derive(Debug, Clone, Serialize, Deserialize)]\n");
        out.push_str(&format!("pub struct {} {{\n", schema.name));
        for f in &schema.fields {
            out.push_str(&format!(
                "    pub {}: {},\n",
                f.name,
                map_rust_type(&parse_type_ref(&f.ty))
            ));
        }
        out.push_str("}\n\n");
    }

    for src in &bundle.sources {
        gen_rust_source(src, &mut out);
    }
    out
}

fn gen_rust_source(src: &SourceDef, out: &mut String) {
    out.push_str(&format!("pub trait {}Provider {{\n", src.name));
    for q in &src.queries {
        let params = q
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, map_rust_type(&parse_type_ref(&p.ty))))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "    fn query_{}(&self, {}) -> Result<{}, String>;\n",
            q.name,
            params,
            map_rust_type(&parse_type_ref(&q.return_ty))
        ));
    }
    for s in &src.streams {
        let params = s
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, map_rust_type(&parse_type_ref(&p.ty))))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "    fn subscribe_{}(&self, {}) -> Result<{}, String>;\n",
            s.name,
            params,
            map_rust_type(&parse_type_ref(&s.return_ty))
        ));
    }
    for c in &src.commands {
        let params = c
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, map_rust_type(&parse_type_ref(&p.ty))))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "    fn command_{}(&mut self, {}) -> Result<{}, String>;\n",
            c.name,
            params,
            map_rust_type(&parse_type_ref(&c.return_ty))
        ));
    }
    out.push_str("}\n\n");
}

fn map_rust_type(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Primitive { name } => match name.as_str() {
            "ID" | "String" => "String".into(),
            "Int" => "i64".into(),
            "Float" => "f64".into(),
            "Bool" => "bool".into(),
            "Unit" => "()".into(),
            other => other.into(),
        },
        TypeRef::Schema { name } => name.clone(),
        TypeRef::List { item } => format!("Vec<{}>", map_rust_type(item)),
        TypeRef::Option { item } => format!("Option<{}>", map_rust_type(item)),
        TypeRef::Result { ok, .. } => map_rust_type(ok),
    }
}

fn gen_swift(bundle: &Bundle) -> String {
    let mut out = String::from("// Generated by `yuai codegen --lang swift` — do not edit manually.\nimport Foundation\n\n");
    for schema in &bundle.schemas {
        out.push_str(&format!("public struct {}: Codable, Sendable {{\n", schema.name));
        for f in &schema.fields {
            out.push_str(&format!(
                "    public let {}: {}\n",
                f.name,
                map_swift_type(&parse_type_ref(&f.ty))
            ));
        }
        out.push_str("}\n\n");
    }

    for src in &bundle.sources {
        out.push_str(&format!("public protocol {}Provider {{\n", src.name));
        for q in &src.queries {
            let params = q
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, map_swift_type(&parse_type_ref(&p.ty))))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "    func query_{}({}) throws -> {}\n",
                q.name,
                params,
                map_swift_type(&parse_type_ref(&q.return_ty))
            ));
        }
        for s in &src.streams {
            let params = s
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, map_swift_type(&parse_type_ref(&p.ty))))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "    func stream_{}({}) -> AsyncStream<{}>\n",
                s.name,
                params,
                map_swift_type(&parse_type_ref(&s.return_ty))
            ));
        }
        for c in &src.commands {
            let params = c
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, map_swift_type(&parse_type_ref(&p.ty))))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "    func command_{}({}) throws -> {}\n",
                c.name,
                params,
                map_swift_type(&parse_type_ref(&c.return_ty))
            ));
        }
        out.push_str("}\n\n");
    }
    out
}

fn map_swift_type(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Primitive { name } => match name.as_str() {
            "ID" | "String" => "String".into(),
            "Int" => "Int".into(),
            "Float" => "Double".into(),
            "Bool" => "Bool".into(),
            "Unit" => "Void".into(),
            other => other.into(),
        },
        TypeRef::Schema { name } => name.clone(),
        TypeRef::List { item } => format!("[{}]", map_swift_type(item)),
        TypeRef::Option { item } => format!("{}?", map_swift_type(item)),
        TypeRef::Result { ok, .. } => map_swift_type(ok),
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
