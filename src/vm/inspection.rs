//! Compiler-enabled, opt-in observations. Keep these out of snapshots and the renderer ABI.
use super::*;

#[derive(Clone, Default)]
pub(crate) struct Node {
    pub name: String,
    pub props: BTreeMap<String, Value>,
    pub styles: Vec<String>,
    pub children: Vec<Node>,
    pub text: Option<String>,
    id: Option<u32>,
    bindings: BTreeMap<String, Box<BoundHandler>>,
}

#[derive(Default)]
pub(super) struct Inspection {
    pub nodes: Vec<Node>,
    pub cache: BTreeMap<String, Vec<Node>>,
    pub subject: Option<String>,
    pub events: Vec<(String, Vec<Value>)>,
}

impl Inspection {
    pub fn finish(&mut self, start: usize, mut node: Node) {
        node.children = self.nodes.split_off(start);
        self.nodes.push(node);
    }
    pub fn component(
        &mut self,
        path: &str,
        props: &BTreeMap<String, Value>,
        bindings: &BTreeMap<String, Box<BoundHandler>>,
        name: &str,
        styles: &[String],
    ) -> Node {
        if self.subject.is_none() {
            self.subject = Some(path.into())
        }
        Node {
            name: name.into(),
            props: props.clone(),
            bindings: bindings.clone(),
            styles: styles.to_vec(),
            ..Default::default()
        }
    }
    pub fn surface(&mut self, start: usize, name: &str, rendered: &RenderedNode) {
        let mut n = Node {
            name: name.into(),
            id: Some(rendered.id()),
            ..Default::default()
        };
        match rendered {
            RenderedNode::Text { text, .. } => n.text = Some(text.clone()),
            RenderedNode::Element {
                props,
                style_id,
                extra_style_ids,
                ..
            } => {
                n.props = props.clone();
                n.styles = style_id.iter().chain(extra_style_ids).cloned().collect();
            }
        }
        self.finish(start, n)
    }
    pub fn slot(&mut self, start: usize, name: &str) {
        self.finish(
            start,
            Node {
                name: "Slot".into(),
                props: BTreeMap::from([("name".into(), Value::String(name.into()))]),
                ..Default::default()
            },
        )
    }
}

impl Vm {
    pub(crate) fn inspected(bundle: Bundle, route: Route, target: Target) -> (Self, OutputBatch) {
        let mut vm = Self::new_unrendered(bundle, route, target);
        vm.inspection = Some(Box::default());
        let batch = vm.reconcile(vec![], vec![], vec![]);
        (vm, batch)
    }
    pub(crate) fn inspect(&self) -> &[Node] {
        &self.inspection.as_ref().unwrap().nodes
    }
    pub(crate) fn emissions(&self) -> &[(String, Vec<Value>)] {
        &self.inspection.as_ref().unwrap().events
    }

    pub(crate) fn send_test_event(
        &mut self,
        node: &Node,
        event: &str,
        args: &[Value],
    ) -> Result<OutputBatch, String> {
        let event = event.to_lowercase();
        let payload = match args {
            [] => Value::Null,
            [v] => v.clone(),
            args => Value::List(args.to_vec()),
        };
        if let Some(id) = node.id {
            if !self.handlers.contains_key(&(id, event.clone())) {
                return Err(format!("no bound {event} event on <{}>", node.name));
            }
            return Ok(self.dispatch(InputEvent::UserEvent {
                node_id: id,
                event,
                payload,
            }));
        }
        let handler = node
            .bindings
            .get(&event)
            .ok_or_else(|| format!("no parent binding for {}.{event}", node.name))?;
        self.dirty_signals.clear();
        let (mut commands, mut routes) = (vec![], vec![]);
        self.run_bound_handler(handler, payload, &mut commands, &mut routes);
        Ok(self.reconcile(commands, vec![], routes))
    }

    // Evaluate pure assertions without a mounted instance or any private state.
    pub(crate) fn test_function(
        bundle: &Bundle,
        subject: &str,
        name: &str,
        args: &[Value],
    ) -> Value {
        let mut vm = Self::new_unrendered(bundle.clone(), Route::default(), Target::default());
        let mut ops: Vec<_> = args.iter().cloned().map(Op::PushConst).collect();
        ops.push(Op::CallFun {
            name: name.into(),
            arg_count: args.len(),
        });
        vm.eval_chunk(
            "",
            subject,
            None,
            &Chunk { ops },
            &BTreeMap::new(),
            &BTreeMap::new(),
            &mut vec![],
            &mut vec![],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspection_preserves_wire_output_and_cache_hits() {
        let bundle = crate::compile(
            r#"
use generic.*
component Leaf { fun render { <Button>"A"</Button> } }
component Main {
  state count = 0
  fun render {
    <Leaf />
    <Button onClick={count = count + 1}>{count}</Button>
  }
}
"#,
        )
        .unwrap();
        let (mut normal, initial) = Vm::init(bundle.clone(), Route::default());
        let (mut traced, observed) = Vm::inspected(bundle, Route::default(), Target::default());
        assert!(normal.inspection.is_none());
        assert_eq!(observed.to_json(), initial.to_json());
        for _ in 0..2 {
            let input = InputEvent::UserEvent {
                node_id: normal.rendered[1].id(),
                event: "click".into(),
                payload: Value::Null,
            };
            assert_eq!(
                normal.dispatch(input.clone()).to_json(),
                traced.dispatch(input).to_json()
            );
            assert_eq!(normal.stats, traced.stats);
            assert_eq!(normal.snapshot().unwrap(), traced.snapshot().unwrap());
            assert_eq!(traced.inspect()[0].name, "Leaf");
            assert_eq!(
                traced.inspect()[0].children[0].children[0].text.as_deref(),
                Some("A")
            );
        }
        assert_eq!(traced.stats.skipped_component_renders, 2);
    }
}
