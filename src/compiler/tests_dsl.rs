use super::*;
use crate::protocol::StreamDeliveryOp;
use std::collections::BTreeMap;

type Parsed<T> = Result<T, CompileError>;

pub(super) fn resolve(
    test: &mut TestDef,
    scope: &BTreeMap<String, String>,
    symbols: &BTreeSet<String>,
) {
    fn pattern(p: &mut TestPattern, scope: &BTreeMap<String, String>, symbols: &BTreeSet<String>) {
        if p.text.is_some() {
            return;
        }
        // Resolve the longest declared prefix before interpreting ::style.
        let mut name = p.name.as_str();
        while !symbols.contains(name)
            && !name
                .strip_prefix("generic::")
                .is_some_and(crate::ir::is_portable_primitive)
        {
            let Some((prefix, style)) = name.rsplit_once("::") else {
                break;
            };
            p.styles.insert(0, style.to_owned());
            name = prefix;
        }
        let resolved = resolve_name(name, scope);
        p.name = if symbols.contains(resolved.as_str()) {
            resolved
        } else {
            resolved
                .strip_prefix("generic::")
                .filter(|prim| crate::ir::is_portable_primitive(prim))
                .map(str::to_string)
                .unwrap_or(resolved)
        };
        for c in &mut p.children {
            pattern(c, scope, symbols)
        }
    }
    fn visit(steps: &mut [TestStep], scope: &BTreeMap<String, String>, symbols: &BTreeSet<String>) {
        use TestStep::*;
        for step in steps {
            match step {
                Render { component, .. } => *component = resolve_name(component, scope),
                Mount { root, .. }
                | Send(_, _, root)
                | Check {
                    observation: TestObservation::Pattern(root, _),
                    ..
                } => pattern(root, scope, symbols),
                Within(p, body) => {
                    pattern(p, scope, symbols);
                    visit(body, scope, symbols)
                }
                Check {
                    observation: TestObservation::Function(name, ..),
                    ..
                } => *name = resolve_name(name, scope),
                Check {
                    observation: TestObservation::Request(call),
                    ..
                }
                | Deliver { call, .. } => call.source = resolve_name(&call.source, scope),
                Provide { source, .. } | Stream { source, .. } | Reply { source, .. } => {
                    *source = resolve_name(source, scope)
                }
                _ => {}
            }
        }
    }
    if let Some(name) = &mut test.subject {
        *name = resolve_name(name, scope)
    }
    visit(&mut test.steps, scope, symbols);
}

impl Parser<'_> {
    fn test_word(&mut self, word: &str) -> bool {
        let saved = (self.pos, self.line, self.col);
        if self.parse_ident().as_deref().ok() == Some(word) {
            true
        } else {
            (self.pos, self.line, self.col) = saved;
            false
        }
    }
    fn test_packs(&mut self) -> Parsed<Vec<String>> {
        self.expect_str("[")?;
        let mut names = vec![];
        while !self.consume_str("]") {
            names.push(self.parse_ident()?);
            if !self.consume_str(",") {
                self.expect_str("]")?;
                break;
            }
        }
        Ok(names)
    }
    fn test_args(&mut self) -> Parsed<Vec<Value>> {
        self.expect_str("(")?;
        let mut args = vec![];
        while !self.consume_str(")") {
            args.push(self.parse_test_value()?);
            if !self.consume_str(",") {
                self.expect_str(")")?;
                break;
            }
        }
        Ok(args)
    }
    fn test_call(&mut self, source: String) -> Parsed<TestCall> {
        self.expect_str(".")?;
        let op = self.parse_ident()?;
        let args = if self.peek_ws_char() == Some('(') {
            self.parse_test_named_values()?
        } else {
            BTreeMap::new()
        };
        Ok(TestCall { source, op, args })
    }
    // Patterns accept literals only. No application expressions or state reads.
    fn test_pattern(&mut self) -> Parsed<TestPattern> {
        let mut p = TestPattern::component("");
        if self.peek_ws_char() == Some('"') {
            p.text = Some(self.parse_raw_string()?);
            return Ok(p);
        }
        self.expect_str("<")?;
        p.name = self.parse_closing_tag_name()?;
        while !self.consume_str(">") {
            if self.consume_str("/>") {
                return Ok(p);
            }
            let k = self.parse_attr_name()?;
            let v = if self.consume_str("=") {
                if self.consume_str("{") {
                    let v = self.parse_test_value()?;
                    self.expect_str("}")?;
                    v
                } else {
                    Value::String(self.parse_raw_string()?)
                }
            } else {
                Value::Bool(true)
            };
            if p.props.insert(k.clone(), v).is_some() {
                return self.err(format!("duplicate property {k}"));
            }
        }
        while !self.consume_str("</") {
            p.children.push(self.test_pattern()?)
        }
        let closing = self.parse_closing_tag_name()?;
        if p.name != closing && !p.name.starts_with(&format!("{closing}::")) {
            return self.err(format!("expected closing tag for {}", p.name));
        }
        self.expect_str(">")?;
        Ok(p)
    }
    pub(super) fn parse_test_def(&mut self, subject: Option<&str>) -> Parsed<TestDef> {
        let name = self.parse_raw_string()?;
        let mut steps = self.test_block(subject)?;
        if let Some(name) = subject {
            if !steps.iter().any(|s| matches!(s, TestStep::Mount { .. })) {
                if let Some(pos) = steps.iter().position(|s| {
                    !matches!(
                        s,
                        TestStep::Check {
                            observation: TestObservation::Function(..),
                            ..
                        }
                    )
                }) {
                    steps.insert(
                        pos,
                        TestStep::Mount {
                            root: TestPattern::component(name),
                            target: None,
                            packs: vec![],
                            route: None,
                        },
                    );
                }
            }
        }
        Ok(TestDef {
            name,
            steps,
            subject: subject.map(str::to_owned),
        })
    }
    fn test_block(&mut self, subject: Option<&str>) -> Parsed<Vec<TestStep>> {
        use TestStep::*;
        self.expect_str("{")?;
        let mut steps = vec![];
        while !self.consume_str("}") {
            let kw = self.parse_ident()?;
            let step = match kw.as_str() {
                "render" => {
                    let legacy = subject.is_none() && self.peek_ws_char() != Some('<');
                    let mut root = if let Some(name) = subject {
                        let mut p = TestPattern::component(name);
                        if self.peek_ws_char() == Some('(') {
                            p.props = self.parse_test_named_values()?
                        }
                        p
                    } else if legacy {
                        TestPattern::component(&self.parse_closing_tag_name()?)
                    } else {
                        self.test_pattern()?
                    };
                    let (mut route, mut target, mut packs) = (None, None, vec![]);
                    loop {
                        if self.test_word("target") {
                            target = Some(self.parse_ident()?)
                        } else if self.test_word("route") {
                            route = Some(self.parse_raw_string()?)
                        } else if self.test_word("packs") {
                            packs = self.test_packs()?
                        } else if subject.is_some() && self.consume_str("{") {
                            while !self.consume_str("}") {
                                root.children.push(self.test_pattern()?)
                            }
                        } else {
                            break;
                        }
                    }
                    if legacy && packs.is_empty() {
                        Render {
                            component: root.name,
                            target,
                            route,
                        }
                    } else {
                        Mount {
                            root,
                            target,
                            packs,
                            route,
                        }
                    }
                }
                "within" => Within(self.test_pattern()?, self.test_block(subject)?),
                "send" => {
                    let event = self.parse_ident()?;
                    if event == "target" {
                        self.expect_str("(")?;
                        let port = self.parse_ident()?;
                        let packs = if self.consume_str(",") {
                            self.expect_str("packs")?;
                            self.expect_str(":")?;
                            self.test_packs()?
                        } else {
                            vec![]
                        };
                        self.expect_str(")")?;
                        SetTarget(port, packs)
                    } else {
                        let args = self.test_args()?;
                        match (event.as_str(), args.as_slice(), self.peek_ws_char()) {
                            ("shortcut", [Value::String(s)], c) if c != Some('<') => {
                                Shortcut { spec: s.clone() }
                            }
                            ("route", [Value::String(s)], c) if c != Some('<') => {
                                Navigate { path: s.clone() }
                            }
                            _ => Send(event, args, self.test_pattern()?),
                        }
                    }
                }
                "expect" | "expect_not" => {
                    let negative = kw == "expect_not";
                    let observation = match self.peek_ws_char() {
                        Some('"') => {
                            let text = self.parse_raw_string()?;
                            steps.push(if negative {
                                ExpectNot { text }
                            } else {
                                Expect { text }
                            });
                            self.consume_str(";");
                            continue;
                        }
                        Some('<') => {
                            let p = self.test_pattern()?;
                            let count = if self.consume_str("==") {
                                Some(self.parse_u32_px()? as usize)
                            } else {
                                None
                            };
                            TestObservation::Pattern(p, count)
                        }
                        _ => {
                            let name = self.parse_colon_path()?;
                            if self.peek_ws_char() == Some('.') {
                                TestObservation::Request(self.test_call(name)?)
                            } else {
                                let args = self.test_args()?;
                                if self.consume_str("==") {
                                    TestObservation::Function(name, args, self.parse_test_value()?)
                                } else {
                                    TestObservation::Event(name, args)
                                }
                            }
                        }
                    };
                    Check {
                        observation,
                        negative,
                    }
                }
                "provide" | "provide_err" | "stream" | "reply" | "reply_err" => {
                    let source = self.parse_colon_path()?;
                    let call = self.test_call(source)?;
                    let failed = self.test_word("Failed");
                    let delivery = if failed {
                        None
                    } else if self.test_word("Replace") {
                        Some(StreamDeliveryOp::Replace)
                    } else if self.test_word("Append") {
                        Some(StreamDeliveryOp::Append)
                    } else if self.test_word("Patch") {
                        Some(StreamDeliveryOp::Patch)
                    } else if self.test_word("Delta") {
                        Some(StreamDeliveryOp::Delta)
                    } else {
                        None
                    };
                    let wrapped = failed || delivery.is_some();
                    if wrapped {
                        self.expect_str("(")?
                    }
                    let value = self.parse_test_value()?;
                    if wrapped {
                        self.expect_str(")")?
                    }
                    match kw.as_str() {
                        "stream" => Stream {
                            source: call.source,
                            stream: call.op,
                            args: call.args,
                            value,
                        },
                        "reply" | "reply_err" => Reply {
                            source: call.source,
                            command: call.op,
                            ok: kw == "reply",
                            value,
                        },
                        _ => Deliver {
                            call,
                            value,
                            ok: !failed && kw == "provide",
                            delivery,
                        },
                    }
                }
                "expect_renders" => {
                    self.expect_str("<=")?;
                    ExpectRendersLte {
                        max: self.parse_u32_px()? as usize,
                    }
                }
                "click" => Click {
                    label: self.parse_raw_string()?,
                },
                "input" => Input {
                    label: self.parse_raw_string()?,
                    value: self.parse_raw_string()?,
                },
                "shortcut" => Shortcut {
                    spec: self.parse_raw_string()?,
                },
                "submit" => Submit,
                "navigate" => Navigate {
                    path: self.parse_raw_string()?,
                },
                _ => return self.err(format!("unknown test step '{kw}'")),
            };
            steps.push(step);
            self.consume_str(";");
        }
        Ok(steps)
    }
}
