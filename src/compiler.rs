use crate::ir::*;
use crate::typecheck;
use crate::value::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CompileError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "compile error at {}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for CompileError {}

/// Compile a `.yuai` source string into a typechecked `Bundle`.
pub fn compile(source: &str) -> Result<Bundle, CompileError> {
    let mut parser = Parser::new(source);
    let (bundle, _imports) = parser.parse_program()?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

/// Compile a `.yuai` file from disk, resolving relative `import "..."` modules recursively.
pub fn compile_file(path: &Path) -> Result<Bundle, CompileError> {
    let mut visited = BTreeSet::new();
    let (bundle, _) = compile_file_recursive(path, &mut visited)?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

fn validate_bundle(bundle: &Bundle) -> Result<(), CompileError> {
    if let Err(errs) = typecheck::typecheck(bundle) {
        let joined = errs
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
            .join("; ");
        return Err(CompileError {
            message: format!("type error: {}", joined),
            line: 1,
            col: 1,
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ImportDecl {
    path: String,
    /// `Some(names)` for selective `import { A, B } from "./file.yuai"`, `None` for wildcard.
    names: Option<Vec<String>>,
}

fn compile_file_recursive(
    path: &Path,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<(Bundle, BTreeSet<String>), CompileError> {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let src = std::fs::read_to_string(path).map_err(|e| CompileError {
        message: format!("failed to read '{}': {}", path.display(), e),
        line: 1,
        col: 1,
    })?;
    if !visited.insert(canon.clone()) {
        return Ok((
            Bundle {
                version: BUNDLE_VERSION,
                entry: String::new(),
                targets: Vec::new(),
                requires: BundleRequires::default(),
                schemas: Vec::new(),
                sources: Vec::new(),
                components: Vec::new(),
            },
            BTreeSet::new(),
        ));
    }

    let mut parser = Parser::new(&src);
    let (mut main_bundle, imports) = parser.parse_program()?;

    // Record symbols directly defined by this file
    let mut direct_exports: BTreeSet<String> = BTreeSet::new();
    for t in &main_bundle.targets {
        direct_exports.insert(t.name.clone());
    }
    for s in &main_bundle.schemas {
        direct_exports.insert(s.name.clone());
    }
    for s in &main_bundle.sources {
        direct_exports.insert(s.name.clone());
    }
    for c in &main_bundle.components {
        direct_exports.insert(c.name.clone());
    }

    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut merged_targets: Vec<TargetDef> = Vec::new();
    let mut merged_schemas: Vec<SchemaDef> = Vec::new();
    let mut merged_sources: Vec<SourceDef> = Vec::new();
    let mut merged_components: Vec<ComponentDef> = Vec::new();

    for imp in imports {
        let imp_path = base_dir.join(&imp.path);
        let mut branch_visited = visited.clone();
        let (imp_bundle, imp_direct) = compile_file_recursive(&imp_path, &mut branch_visited)?;

        if let Some(ref requested) = imp.names {
            for name in requested {
                if !imp_direct.contains(name) {
                    return Err(CompileError {
                        message: format!(
                            "imported symbol '{}' not found in '{}'",
                            name, imp.path
                        ),
                        line: 1,
                        col: 1,
                    });
                }
            }
        }

        // Keep requested direct symbols AND transitive dependencies required by imported symbols
        let keep_symbol = |name: &String| -> bool {
            match imp.names.as_ref() {
                None => true,
                Some(req) => !imp_direct.contains(name) || req.contains(name),
            }
        };

        for t in imp_bundle.targets {
            if keep_symbol(&t.name) && !merged_targets.iter().any(|x| x.name == t.name) {
                merged_targets.push(t);
            }
        }
        for s in imp_bundle.schemas {
            if keep_symbol(&s.name) && !merged_schemas.iter().any(|x| x.name == s.name) {
                merged_schemas.push(s);
            }
        }
        for s in imp_bundle.sources {
            if keep_symbol(&s.name) && !merged_sources.iter().any(|x| x.name == s.name) {
                merged_sources.push(s);
            }
        }
        for c in imp_bundle.components {
            if keep_symbol(&c.name) && !merged_components.iter().any(|x| x.name == c.name) {
                merged_components.push(c);
            }
        }
    }

    for t in main_bundle.targets {
        if !merged_targets.iter().any(|x| x.name == t.name) {
            merged_targets.push(t);
        }
    }
    for s in main_bundle.schemas {
        if !merged_schemas.iter().any(|x| x.name == s.name) {
            merged_schemas.push(s);
        }
    }
    for s in main_bundle.sources {
        if !merged_sources.iter().any(|x| x.name == s.name) {
            merged_sources.push(s);
        }
    }
    for c in main_bundle.components {
        if !merged_components.iter().any(|x| x.name == c.name) {
            merged_components.push(c);
        }
    }

    main_bundle.targets = merged_targets;
    main_bundle.schemas = merged_schemas;
    main_bundle.sources = merged_sources;
    main_bundle.components = merged_components;
    main_bundle.requires = crate::ports::compute_requires(&main_bundle);
    Ok((main_bundle, direct_exports))
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, CompileError> {
        Err(CompileError {
            message: msg.into(),
            line: self.line,
            col: self.col,
        })
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_str(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws(&mut self) {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek_str("//") {
                while let Some(c) = self.advance() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn consume_str(&mut self, s: &str) -> bool {
        self.skip_ws();
        if self.peek_str(s) {
            for _ in s.chars() {
                self.advance();
            }
            true
        } else {
            false
        }
    }

    fn expect_str(&mut self, s: &str) -> Result<(), CompileError> {
        if self.consume_str(s) {
            Ok(())
        } else {
            self.err(format!("expected '{}'", s))
        }
    }

    fn parse_ident(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                if self.pos == start && (c.is_ascii_digit() || c == '-') {
                    break;
                }
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            self.err("expected identifier")
        } else {
            Ok(self.src[start..self.pos].to_string())
        }
    }

    fn parse_type_expr(&mut self) -> Result<String, CompileError> {
        self.skip_ws();
        let start = self.pos;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '(' => {
                    depth += 1;
                    self.advance();
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    self.advance();
                }
                c if depth == 0
                    && (c.is_whitespace()
                        || c == ','
                        || c == '='
                        || c == '{'
                        || c == '}'
                        || c == ';'
                        || c == ')') =>
                {
                    break;
                }
                _ => {
                    self.advance();
                }
            }
        }
        let ty = self.src[start..self.pos].trim().to_string();
        if ty.is_empty() {
            self.err("expected type expression")
        } else {
            Ok(ty)
        }
    }

    fn parse_program(&mut self) -> Result<(Bundle, Vec<ImportDecl>), CompileError> {
        let mut imports = Vec::new();
        let mut targets = Vec::new();
        let mut schemas = Vec::new();
        let mut sources = Vec::new();
        let mut components = Vec::new();

        loop {
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "import" => imports.push(self.parse_import_decl()?),
                "target" => targets.push(self.parse_target_def()?),
                "schema" => schemas.push(self.parse_schema()?),
                "source" => sources.push(self.parse_source()?),
                "component" => components.push(self.parse_component()?),
                other => return self.err(format!("unexpected top-level keyword '{}'", other)),
            }
        }

        let entry = components
            .iter()
            .find(|c| c.name == "Main" || c.name == "App")
            .or_else(|| components.first())
            .map(|c| c.name.clone())
            .unwrap_or_default();

        let mut bundle = Bundle {
            version: BUNDLE_VERSION,
            entry,
            targets,
            requires: BundleRequires::default(),
            schemas,
            sources,
            components,
        };
        bundle.requires = crate::ports::compute_requires(&bundle);
        Ok((bundle, imports))
    }

    fn parse_import_decl(&mut self) -> Result<ImportDecl, CompileError> {
        self.skip_ws();
        if self.consume_str("{") {
            let mut names = Vec::new();
            loop {
                self.skip_ws();
                if self.consume_str("}") {
                    break;
                }
                names.push(self.parse_ident()?);
                if !self.consume_str(",") {
                    self.expect_str("}")?;
                    break;
                }
            }
            let from_kw = self.parse_ident()?;
            if from_kw != "from" {
                return self.err(format!("expected 'from' after import list, got '{}'", from_kw));
            }
            let path = self.parse_raw_string()?;
            let _ = self.consume_str(";");
            Ok(ImportDecl {
                path,
                names: Some(names),
            })
        } else {
            let path = self.parse_raw_string()?;
            let _ = self.consume_str(";");
            Ok(ImportDecl { path, names: None })
        }
    }

    fn parse_target_def(&mut self) -> Result<TargetDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("=")?;
        let predicate = self.parse_target_predicate()?;
        let _ = self.consume_str(";");
        Ok(TargetDef { name, predicate })
    }

    fn parse_target_predicate(&mut self) -> Result<TargetPredicate, CompileError> {
        let mut lhs = self.parse_target_and()?;
        while self.consume_str("||") {
            let rhs = self.parse_target_and()?;
            lhs = TargetPredicate::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_target_and(&mut self) -> Result<TargetPredicate, CompileError> {
        let mut lhs = self.parse_target_primary()?;
        while self.consume_str("&&") {
            let rhs = self.parse_target_primary()?;
            lhs = TargetPredicate::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_target_primary(&mut self) -> Result<TargetPredicate, CompileError> {
        self.skip_ws();
        if self.consume_str("!") {
            let inner = self.parse_target_primary()?;
            return Ok(TargetPredicate::Not(Box::new(inner)));
        }
        if self.consume_str("(") {
            let inner = self.parse_target_predicate()?;
            self.expect_str(")")?;
            return Ok(inner);
        }
        if self.consume_str("_") {
            return Ok(TargetPredicate::Any);
        }
        let ident = self.parse_ident()?;
        match ident.as_str() {
            "port" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Port(v))
            }
            "form" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Form(v))
            }
            "scheme" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Scheme(v))
            }
            "supports" => {
                self.expect_str("(")?;
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Ok(TargetPredicate::Supports(v))
            }
            "width" => {
                if self.consume_str("<") {
                    let n = self.parse_u32_px()?;
                    Ok(TargetPredicate::WidthLt(n))
                } else if self.consume_str(">=") {
                    let n = self.parse_u32_px()?;
                    Ok(TargetPredicate::WidthGte(n))
                } else {
                    self.err("expected '<' or '>=' after 'width'")
                }
            }
            other => Ok(TargetPredicate::Named(other.to_string())),
        }
    }

    fn parse_u32_px(&mut self) -> Result<u32, CompileError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.advance();
            } else {
                break;
            }
        }
        let num_str = &self.src[start..self.pos];
        let val: u32 = num_str.parse().map_err(|_| CompileError {
            message: format!("expected integer width, got '{}'", num_str),
            line: self.line,
            col: self.col,
        })?;
        // Optional "px" unit suffix
        if self.peek_str("px") {
            self.advance();
            self.advance();
        }
        Ok(val)
    }

    fn parse_schema(&mut self) -> Result<SchemaDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut fields = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let fname = self.parse_ident()?;
            self.expect_str(":")?;
            let ty = self.parse_type_expr()?;
            let _ = self.consume_str(",");
            let _ = self.consume_str(";");
            fields.push(FieldDef { name: fname, ty });
        }
        Ok(SchemaDef { name, fields })
    }

    fn parse_source(&mut self) -> Result<SourceDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut queries = Vec::new();
        let mut streams = Vec::new();
        let mut commands = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kind = self.parse_ident()?;
            match kind.as_str() {
                "query" | "stream" => {
                    let qname = self.parse_ident()?;
                    let params = self.parse_param_list()?;
                    self.expect_str(":")?;
                    let return_ty = self.parse_type_expr()?;
                    let _ = self.consume_str(";");
                    let def = QueryDef {
                        name: qname,
                        params,
                        return_ty,
                    };
                    if kind == "stream" {
                        streams.push(def);
                    } else {
                        queries.push(def);
                    }
                }
                "command" => {
                    let cname = self.parse_ident()?;
                    let params = self.parse_param_list()?;
                    let return_ty = if self.consume_str(":") {
                        self.parse_type_expr()?
                    } else {
                        "Unit".to_string()
                    };
                    let mut invalidates = Vec::new();
                    let save = (self.pos, self.line, self.col);
                    if let Ok(kw) = self.parse_ident() {
                        if kw == "invalidates" {
                            self.expect_str("[")?;
                            loop {
                                self.skip_ws();
                                if self.consume_str("]") {
                                    break;
                                }
                                invalidates.push(self.parse_ident()?);
                                if !self.consume_str(",") {
                                    self.expect_str("]")?;
                                    break;
                                }
                            }
                        } else {
                            self.pos = save.0;
                            self.line = save.1;
                            self.col = save.2;
                        }
                    } else {
                        self.pos = save.0;
                        self.line = save.1;
                        self.col = save.2;
                    }
                    let _ = self.consume_str(";");
                    commands.push(CommandDef {
                        name: cname,
                        params,
                        return_ty,
                        invalidates,
                    });
                }
                other => return self.err(format!("unexpected item '{}' in source", other)),
            }
        }
        Ok(SourceDef {
            name,
            queries,
            streams,
            commands,
        })
    }

    fn parse_param_list(&mut self) -> Result<Vec<ParamDef>, CompileError> {
        self.expect_str("(")?;
        let mut params = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            let name = self.parse_ident()?;
            self.expect_str(":")?;
            let ty = self.parse_type_expr()?;
            let default = if self.consume_str("=") {
                Some(self.parse_literal_value()?)
            } else {
                None
            };
            params.push(ParamDef { name, ty, default });
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(params)
    }

    fn parse_component(&mut self) -> Result<ComponentDef, CompileError> {
        let name = self.parse_ident()?;
        self.expect_str("{")?;
        let mut properties = Vec::new();
        let mut states = Vec::new();
        let mut styles = Vec::new();
        let mut render = Vec::new();

        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let kw = self.parse_ident()?;
            match kw.as_str() {
                "property" => {
                    let decl = self.parse_state_decl()?;
                    properties.push(decl);
                }
                "state" => {
                    let decl = self.parse_state_decl()?;
                    states.push(decl);
                }
                "style" => {
                    let style = self.parse_style(&name)?;
                    styles.push(style);
                }
                "fun" => {
                    let fname = self.parse_ident()?;
                    if fname != "render" {
                        return self.err(format!("only 'fun render' is supported in v0.1, got '{}'", fname));
                    }
                    // Optional ()
                    if self.consume_str("(") {
                        self.expect_str(")")?;
                    }
                    self.expect_str("{")?;
                    render = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
                }
                other => return self.err(format!("unexpected member '{}' in component {}", other, name)),
            }
        }

        Ok(ComponentDef {
            name,
            properties,
            states,
            styles,
            render,
        })
    }

    fn parse_state_decl(&mut self) -> Result<StateDecl, CompileError> {
        let name = self.parse_ident()?;
        let ty = if self.consume_str(":") {
            self.parse_type_expr()?
        } else {
            "Any".to_string()
        };
        let default = if self.consume_str("=") {
            Some(self.parse_expr_chunk()?)
        } else {
            None
        };
        let _ = self.consume_str(";");
        Ok(StateDecl { name, ty, default })
    }

    fn parse_style(&mut self, comp_name: &str) -> Result<StyleDef, CompileError> {
        let name = self.parse_ident()?;
        let params = if self.peek_ws_char() == Some('(') {
            self.parse_param_list()?
        } else {
            Vec::new()
        };
        self.expect_str("{")?;

        let class_name = format!("y-{}-{}", comp_name, name);
        let mut props = Vec::new();
        let mut rules = Vec::new();

        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            // Support `when target { pred => { prop: val; ... } ... }` inside style blocks!
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "when" {
                    let subject = self.parse_ident()?;
                    if subject != "target" {
                        return self.err(format!("expected 'when target' in style block, got 'when {}'", subject));
                    }
                    self.expect_str("{")?;
                    loop {
                        self.skip_ws();
                        if self.consume_str("}") {
                            break;
                        }
                        let predicate = self.parse_target_predicate()?;
                        self.expect_str("=>")?;
                        self.expect_str("{")?;
                        let rule_props = self.parse_style_props_until_brace()?;
                        rules.push(StyleRule {
                            predicate,
                            props: rule_props,
                        });
                    }
                    continue;
                }
            }
            self.pos = save.0;
            self.line = save.1;
            self.col = save.2;

            if let Some(prop) = self.parse_single_style_prop()? {
                props.push(prop);
            } else {
                break;
            }
        }

        Ok(StyleDef {
            name,
            class_name,
            params,
            props,
            rules,
        })
    }

    fn parse_style_props_until_brace(&mut self) -> Result<Vec<StyleProp>, CompileError> {
        let mut props = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            if let Some(prop) = self.parse_single_style_prop()? {
                props.push(prop);
            } else {
                break;
            }
        }
        Ok(props)
    }

    fn parse_single_style_prop(&mut self) -> Result<Option<StyleProp>, CompileError> {
        self.skip_ws();
        let prop_start = self.pos;
        while let Some(c) = self.peek() {
            if c == ':' || c == '}' {
                break;
            }
            self.advance();
        }
        let prop = self.src[prop_start..self.pos].trim().to_string();
        if prop.is_empty() {
            return Ok(None);
        }
        self.expect_str(":")?;
        self.skip_ws();

        let val_start = self.pos;
        let mut brace_depth = 0usize;
        while let Some(c) = self.peek() {
            if c == '{' {
                brace_depth += 1;
            } else if c == '}' {
                if brace_depth == 0 {
                    break;
                }
                brace_depth -= 1;
            } else if c == ';' && brace_depth == 0 {
                break;
            }
            self.advance();
        }
        let raw_val = self.src[val_start..self.pos].trim().to_string();
        let _ = self.consume_str(";");

        let value = if raw_val.contains("#{") {
            StyleValue::Dynamic(self.compile_interpolated_string(&raw_val)?)
        } else {
            StyleValue::Static(raw_val)
        };
        Ok(Some(StyleProp { name: prop, value }))
    }

    fn peek_ws_char(&self) -> Option<char> {
        let mut idx = self.pos;
        while idx < self.bytes.len() {
            let c = self.src[idx..].chars().next()?;
            if c.is_whitespace() {
                idx += c.len_utf8();
            } else {
                return Some(c);
            }
        }
        None
    }

    // ---- UI Template Parsing ----

    fn parse_ui_nodes_until(&mut self, stop: &str) -> Result<Vec<UiNode>, CompileError> {
        let mut nodes = Vec::new();
        loop {
            self.skip_ws();
            if self.is_eof() || self.peek_str(stop) {
                break;
            }
            nodes.push(self.parse_ui_node()?);
        }
        Ok(nodes)
    }

    fn parse_ui_node(&mut self) -> Result<UiNode, CompileError> {
        self.skip_ws();
        if self.peek_str("<") {
            self.parse_element()
        } else if self.peek_str("{") {
            self.parse_brace_ui()
        } else if self.peek_str("\"") {
            let chunk = self.parse_string_expr_chunk()?;
            if chunk.ops.len() == 1 {
                if let Op::PushConst(Value::String(s)) = &chunk.ops[0] {
                    return Ok(UiNode::TextStatic(s.clone()));
                }
            }
            Ok(UiNode::TextExpr(chunk))
        } else {
            // Bare text until <, {, or }
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == '<' || c == '{' || c == '}' {
                    break;
                }
                self.advance();
            }
            let text = self.src[start..self.pos].trim().to_string();
            if text.is_empty() {
                self.err("unexpected token in UI template")
            } else {
                Ok(UiNode::TextStatic(text))
            }
        }
    }

    fn parse_element(&mut self) -> Result<UiNode, CompileError> {
        self.expect_str("<")?;
        let tag = self.parse_ident()?;

        // Optional ::styleName(args)
        let style_ref = if self.peek_str("::") {
            self.advance();
            self.advance();
            let sname = self.parse_ident()?;
            let mut args = Vec::new();
            if self.peek_str("(") {
                self.advance();
                loop {
                    self.skip_ws();
                    if self.consume_str(")") {
                        break;
                    }
                    args.push(self.parse_expr_chunk()?);
                    if !self.consume_str(",") {
                        self.expect_str(")")?;
                        break;
                    }
                }
            }
            Some(StyleRef { name: sname, args })
        } else {
            None
        };

        let mut attrs = Vec::new();
        let mut events = Vec::new();
        let mut props = Vec::new();
        let is_component = tag.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
            && !is_portable_primitive(&tag);

        loop {
            self.skip_ws();
            if self.peek_str("/>") || self.peek_str(">") {
                break;
            }
            let attr_name = self.parse_ident()?;
            self.expect_str("=")?;
            self.skip_ws();

            if attr_name.starts_with("on") && attr_name.len() > 2 && attr_name.chars().nth(2).unwrap().is_uppercase() {
                let event = attr_name[2..].to_lowercase();
                self.expect_str("{")?;
                let (param, handler) = self.parse_event_handler()?;
                self.expect_str("}")?;
                events.push(EventBinding { event, param, handler });
            } else {
                let value = if self.peek_str("\"") {
                    self.parse_string_expr_chunk()?
                } else if self.consume_str("{") {
                    let chunk = self.parse_expr_chunk()?;
                    self.expect_str("}")?;
                    chunk
                } else {
                    return self.err(format!("expected string or {{expr}} for attribute '{}'", attr_name));
                };
                if is_component {
                    props.push((attr_name, value));
                } else {
                    attrs.push(AttrBinding { name: attr_name, value });
                }
            }
        }

        if self.consume_str("/>") {
            if tag == "slot" {
                return Ok(UiNode::Slot);
            }
            if is_component {
                return Ok(UiNode::ComponentRef {
                    name: tag,
                    props,
                    children: Vec::new(),
                });
            }
            return Ok(UiNode::Element {
                tag,
                style_ref,
                attrs,
                events,
                children: Vec::new(),
            });
        }

        self.expect_str(">")?;
        let close_tag = format!("</{}", tag);
        let children = self.parse_ui_nodes_until(&close_tag)?;
        self.expect_str(&close_tag)?;
        self.expect_str(">")?;

        if tag == "slot" {
            Ok(UiNode::Slot)
        } else if is_component {
            Ok(UiNode::ComponentRef {
                name: tag,
                props,
                children,
            })
        } else {
            Ok(UiNode::Element {
                tag,
                style_ref,
                attrs,
                events,
                children,
            })
        }
    }

    fn parse_event_handler(&mut self) -> Result<(Option<String>, Chunk), CompileError> {
        self.skip_ws();
        // Check for arrow lambda `v => expr`
        let save = (self.pos, self.line, self.col);
        if let Ok(ident) = self.parse_ident() {
            if self.consume_str("=>") {
                let chunk = self.parse_handler_body()?;
                return Ok((Some(ident), chunk));
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        let chunk = self.parse_handler_body()?;
        Ok((None, chunk))
    }

    fn parse_handler_body(&mut self) -> Result<Chunk, CompileError> {
        self.skip_ws();
        // Check for state assignment: `ident = expr`
        let save = (self.pos, self.line, self.col);
        if let Ok(target) = self.parse_ident() {
            self.skip_ws();
            if self.peek_str("=") && !self.peek_str("==") {
                self.advance();
                let mut chunk = self.parse_expr_chunk()?;
                chunk.ops.push(Op::StoreState(target));
                return Ok(chunk);
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        self.parse_expr_chunk()
    }

    fn parse_brace_ui(&mut self) -> Result<UiNode, CompileError> {
        self.expect_str("{")?;
        self.skip_ws();

        // Lookahead for keywords: when, for, if
        let save = (self.pos, self.line, self.col);
        if let Ok(kw) = self.parse_ident() {
            match kw.as_str() {
                "when" => {
                    let node = self.parse_when()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                "for" => {
                    let node = self.parse_for()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                "if" => {
                    let node = self.parse_if_ui()?;
                    self.expect_str("}")?;
                    return Ok(node);
                }
                _ => {}
            }
        }

        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;
        let chunk = self.parse_expr_chunk()?;
        self.expect_str("}")?;
        Ok(UiNode::TextExpr(chunk))
    }

    fn parse_when(&mut self) -> Result<UiNode, CompileError> {
        let first = self.parse_ident()?;
        if first == "target" {
            self.expect_str("{")?;
            let mut arms = Vec::new();
            loop {
                self.skip_ws();
                if self.consume_str("}") {
                    break;
                }
                let pred = self.parse_target_predicate()?;
                self.expect_str("=>")?;
                let body_node = self.parse_ui_node()?;
                arms.push((pred, vec![body_node]));
            }
            return Ok(UiNode::WhenTarget { arms });
        }

        let source = first;
        self.expect_str(".")?;
        let query = self.parse_ident()?;
        let args = self.parse_named_args()?;
        self.expect_str("{")?;

        let mut pending = Vec::new();
        let mut failed_var = None;
        let mut failed = Vec::new();
        let mut stale_var = None;
        let mut stale = Vec::new();
        let mut ready_var = None;
        let mut ready = Vec::new();

        loop {
            self.skip_ws();
            if self.consume_str("}") {
                break;
            }
            let arm = self.parse_ident()?;
            let binding = if self.consume_str("(") {
                let v = self.parse_ident()?;
                self.expect_str(")")?;
                Some(v)
            } else {
                None
            };
            self.expect_str("=>")?;
            let body_node = self.parse_ui_node()?;
            match arm.as_str() {
                "Pending" => pending = vec![body_node],
                "Failed" => {
                    failed_var = binding;
                    failed = vec![body_node];
                }
                "Stale" => {
                    stale_var = binding;
                    stale = vec![body_node];
                }
                "Ready" => {
                    ready_var = binding;
                    ready = vec![body_node];
                }
                other => return self.err(format!("unknown when branch '{}'", other)),
            }
        }

        Ok(UiNode::When {
            source,
            query,
            args,
            pending,
            failed_var,
            failed,
            stale_var,
            stale,
            ready_var,
            ready,
        })
    }

    fn parse_for(&mut self) -> Result<UiNode, CompileError> {
        let item_var = self.parse_ident()?;
        let kw = self.parse_ident()?;
        if kw != "of" && kw != "in" {
            return self.err(format!("expected 'of' or 'in' in for loop, got '{}'", kw));
        }
        let list_expr = self.parse_expr_chunk()?;
        let key_expr = {
            let save = (self.pos, self.line, self.col);
            if let Ok(k) = self.parse_ident() {
                if k == "key" {
                    Some(self.parse_expr_chunk()?)
                } else {
                    self.pos = save.0;
                    self.line = save.1;
                    self.col = save.2;
                    None
                }
            } else {
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                None
            }
        };
        self.expect_str("{")?;
        let body = self.parse_ui_nodes_until("}")?;
        self.expect_str("}")?;
        Ok(UiNode::For {
            item_var,
            list_expr,
            key_expr,
            body,
        })
    }

    fn parse_if_ui(&mut self) -> Result<UiNode, CompileError> {
        let cond = self.parse_expr_chunk()?;
        self.expect_str("{")?;
        let then_branch = self.parse_ui_nodes_until("}")?;
        self.expect_str("}")?;
        let else_branch = {
            let save = (self.pos, self.line, self.col);
            if let Ok(kw) = self.parse_ident() {
                if kw == "else" {
                    self.expect_str("{")?;
                    let nodes = self.parse_ui_nodes_until("}")?;
                    self.expect_str("}")?;
                    nodes
                } else {
                    self.pos = save.0;
                    self.line = save.1;
                    self.col = save.2;
                    Vec::new()
                }
            } else {
                self.pos = save.0;
                self.line = save.1;
                self.col = save.2;
                Vec::new()
            }
        };
        Ok(UiNode::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    fn parse_named_args(&mut self) -> Result<Vec<(String, Chunk)>, CompileError> {
        self.expect_str("(")?;
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_str(")") {
                break;
            }
            let name = self.parse_ident()?;
            self.expect_str(":")?;
            let val = self.parse_expr_chunk()?;
            args.push((name, val));
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(args)
    }

    // ---- Expression Compiler ----

    fn parse_expr_chunk(&mut self) -> Result<Chunk, CompileError> {
        let mut chunk = Chunk::default();
        self.compile_ternary(&mut chunk)?;
        Ok(chunk)
    }

    fn compile_ternary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_or(chunk)?;
        if self.consume_str("?") {
            let jmp_false_idx = chunk.ops.len();
            chunk.ops.push(Op::JumpIfFalse(0));
            self.compile_or(chunk)?;
            self.expect_str(":")?;
            let jmp_end_idx = chunk.ops.len();
            chunk.ops.push(Op::Jump(0));
            let else_start = chunk.ops.len();
            self.compile_ternary(chunk)?;
            let end = chunk.ops.len();
            chunk.ops[jmp_false_idx] = Op::JumpIfFalse(else_start);
            chunk.ops[jmp_end_idx] = Op::Jump(end);
        }
        Ok(())
    }

    fn compile_or(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_and(chunk)?;
        while self.consume_str("||") {
            self.compile_and(chunk)?;
            chunk.ops.push(Op::Or);
        }
        Ok(())
    }

    fn compile_and(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_eq(chunk)?;
        while self.consume_str("&&") {
            self.compile_eq(chunk)?;
            chunk.ops.push(Op::And);
        }
        Ok(())
    }

    fn compile_eq(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_add(chunk)?;
        loop {
            if self.consume_str("==") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Eq);
            } else if self.consume_str("!=") {
                self.compile_add(chunk)?;
                chunk.ops.push(Op::Neq);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_add(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.compile_unary(chunk)?;
        loop {
            if self.consume_str("+") {
                self.compile_unary(chunk)?;
                chunk.ops.push(Op::Add);
            } else if self.consume_str("-") {
                self.compile_unary(chunk)?;
                chunk.ops.push(Op::Sub);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn compile_unary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        if self.consume_str("!") {
            self.compile_unary(chunk)?;
            chunk.ops.push(Op::Not);
            Ok(())
        } else {
            self.compile_postfix(chunk)
        }
    }

    fn compile_postfix(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.skip_ws();
        // Check for Source.command(arg: val)
        let save = (self.pos, self.line, self.col);
        if let Ok(first) = self.parse_ident() {
            if first.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) && self.peek_str(".") {
                self.advance();
                let cmd = self.parse_ident()?;
                if self.peek_ws_char() == Some('(') {
                    let args = self.parse_named_args()?;
                    let mut arg_names = Vec::with_capacity(args.len());
                    for (name, mut arg_chunk) in args {
                        arg_names.push(name);
                        chunk.ops.append(&mut arg_chunk.ops);
                    }
                    chunk.ops.push(Op::InvokeCommand {
                        source: first,
                        command: cmd,
                        arg_names,
                    });
                    return Ok(());
                }
            }
        }
        self.pos = save.0;
        self.line = save.1;
        self.col = save.2;

        self.compile_primary(chunk)?;
        while self.consume_str(".") {
            let field = self.parse_ident()?;
            chunk.ops.push(Op::GetField(field));
        }
        Ok(())
    }

    fn compile_primary(&mut self, chunk: &mut Chunk) -> Result<(), CompileError> {
        self.skip_ws();
        if self.consume_str("(") {
            self.compile_ternary(chunk)?;
            self.expect_str(")")?;
            return Ok(());
        }
        if self.peek_str("\"") {
            let mut str_chunk = self.parse_string_expr_chunk()?;
            chunk.ops.append(&mut str_chunk.ops);
            return Ok(());
        }
        if let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                let val = self.parse_number_literal()?;
                chunk.ops.push(Op::PushConst(val));
                return Ok(());
            }
        }
        let ident = self.parse_ident()?;
        match ident.as_str() {
            "true" => chunk.ops.push(Op::PushConst(Value::Bool(true))),
            "false" => chunk.ops.push(Op::PushConst(Value::Bool(false))),
            "null" => chunk.ops.push(Op::PushConst(Value::Null)),
            _ => chunk.ops.push(Op::LoadVar(ident)),
        }
        Ok(())
    }

    fn parse_literal_value(&mut self) -> Result<Value, CompileError> {
        self.skip_ws();
        if self.peek_str("\"") {
            let s = self.parse_raw_string()?;
            Ok(Value::String(s))
        } else if let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '-' {
                self.parse_number_literal()
            } else {
                let ident = self.parse_ident()?;
                match ident.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "null" => Ok(Value::Null),
                    _ => self.err(format!("expected literal value, got '{}'", ident)),
                }
            }
        } else {
            self.err("expected literal value")
        }
    }

    fn parse_number_literal(&mut self) -> Result<Value, CompileError> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some('-') {
            self.advance();
        }
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.advance();
            } else if c == '.' && !is_float {
                is_float = true;
                self.advance();
            } else {
                break;
            }
        }
        let s = &self.src[start..self.pos];
        if is_float {
            s.parse::<f64>()
                .map(Value::Float)
                .map_err(|_| CompileError {
                    message: format!("invalid float '{}'", s),
                    line: self.line,
                    col: self.col,
                })
        } else {
            s.parse::<i64>()
                .map(Value::Int)
                .map_err(|_| CompileError {
                    message: format!("invalid int '{}'", s),
                    line: self.line,
                    col: self.col,
                })
        }
    }

    fn parse_raw_string(&mut self) -> Result<String, CompileError> {
        self.expect_str("\"")?;
        let mut out = String::new();
        while let Some(c) = self.advance() {
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let esc = self.advance().ok_or_else(|| CompileError {
                        message: "unterminated string escape".into(),
                        line: self.line,
                        col: self.col,
                    })?;
                    match esc {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        self.err("unterminated string literal")
    }

    fn parse_string_expr_chunk(&mut self) -> Result<Chunk, CompileError> {
        let raw = self.parse_raw_string()?;
        self.compile_interpolated_string(&raw)
    }

    fn compile_interpolated_string(&self, raw: &str) -> Result<Chunk, CompileError> {
        let mut chunk = Chunk::default();
        if !raw.contains("#{") {
            chunk.ops.push(Op::PushConst(Value::String(raw.to_string())));
            return Ok(chunk);
        }

        let mut parts = 0usize;
        let mut rest = raw;
        while let Some(start) = rest.find("#{") {
            if start > 0 {
                chunk
                    .ops
                    .push(Op::PushConst(Value::String(rest[..start].to_string())));
                parts += 1;
            }
            let after = &rest[start + 2..];
            let end = after.find('}').ok_or_else(|| CompileError {
                message: "unterminated string interpolation '#{...}'".into(),
                line: self.line,
                col: self.col,
            })?;
            let expr_src = &after[..end];
            let mut sub = Parser::new(expr_src);
            let mut sub_chunk = sub.parse_expr_chunk()?;
            let offset = chunk.ops.len();
            for op in &mut sub_chunk.ops {
                match op {
                    Op::Jump(target) | Op::JumpIfFalse(target) => *target += offset,
                    _ => {}
                }
            }
            chunk.ops.append(&mut sub_chunk.ops);
            parts += 1;
            rest = &after[end + 1..];
        }
        if !rest.is_empty() {
            chunk
                .ops
                .push(Op::PushConst(Value::String(rest.to_string())));
            parts += 1;
        }
        if parts > 1 {
            chunk.ops.push(Op::Concat(parts));
        } else if parts == 0 {
            chunk.ops.push(Op::PushConst(Value::String(String::new())));
        }
        Ok(chunk)
    }
}
