#[cfg(feature = "compiler")]
pub mod codegen;
#[cfg(feature = "compiler")]
pub mod compiler;
#[cfg(feature = "cli")]
pub mod dev;
pub mod ffi;
#[cfg(feature = "compiler")]
pub mod highlight;
pub mod html;
pub mod ir;
#[cfg(feature = "compiler")]
pub mod lsp;
#[cfg(feature = "compiler")]
pub mod ports;
pub mod protocol;
pub mod signing;
pub mod tui;
#[cfg(feature = "compiler")]
pub mod typecheck;
pub mod value;
pub mod vm;

#[cfg(feature = "wasm")]
pub mod wasm;

#[cfg(feature = "compiler")]
pub use compiler::{compile, compile_file, CompileError};
pub use ir::Bundle;
pub use protocol::{
    CommandInvoke, DemandKind, DemandOp, InputEvent, OutputBatch, Patch, RenderedNode, Route,
    Snapshot, Target,
};
pub use value::{QueryState, Value};
pub use vm::Vm;

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const TODO_SRC: &str = r#"
schema Todo {
  id: ID
  title: String
  done: Bool
}

source Todos {
  query list(filter: String = "") : List(Todo)
  command toggle(id: ID) : Result(Todo, String)
}

component TodoList {
  state filter : String = ""

  style item(done: Bool) {
    display: flex;
    text-decoration: #{done ? "line-through" : "none"};
  }

  fun render {
    <div>
      <input value={filter} onInput={v => filter = v} placeholder="Filter..." />
      {when Todos.list(filter: filter) {
        Pending => <p>"Loading..."</p>
        Failed(err) => <p>"Error: #{err}"</p>
        Ready(todos) =>
          <ul>
            {for todo of todos key todo.id {
              <li::item(todo.done) onClick={Todos.toggle(id: todo.id)}>
                {todo.title}
              </li>
            }}
          </ul>
      }}
    </div>
  }
}
"#;

    #[test]
    fn compile_ssr_snapshot_restore_and_events() {
        // 1. Compile source to immutable bytecode bundle (.ybc)
        let bundle = compile(TODO_SRC).expect("compile failed");
        assert_eq!(bundle.entry, "TodoList");
        let css = html::compile_css(&bundle);
        assert!(css.contains(".y-TodoList-item"));
        assert!(css.contains("var(--y-text-decoration)"));

        let bundle_bytes = bundle.to_bytes().expect("bundle serialize");
        let reloaded_bundle = Bundle::from_bytes(&bundle_bytes).expect("bundle deserialize");

        // 2. Boot VM -> emits initial data demand for Todos.list(filter: "")
        let (mut vm, init_out) = Vm::init(reloaded_bundle.clone(), Route::default());
        assert_eq!(init_out.demands.len(), 1);
        let demand_id = match &init_out.demands[0] {
            DemandOp::Subscribe {
                demand_id,
                source,
                query,
                ..
            } => {
                assert_eq!(source, "Todos");
                assert_eq!(query, "list");
                demand_id.clone()
            }
            other => panic!("expected subscribe, got {:?}", other),
        };

        // 3. Fulfill data demand (as SSR or client host would)
        let mut todo1 = BTreeMap::new();
        todo1.insert("id".into(), Value::Int(1));
        todo1.insert("title".into(), Value::String("Build Yuai".into()));
        todo1.insert("done".into(), Value::Bool(false));

        let mut todo2 = BTreeMap::new();
        todo2.insert("id".into(), Value::Int(2));
        todo2.insert("title".into(), Value::String("Ship Wasm".into()));
        todo2.insert("done".into(), Value::Bool(true));

        let data_out = vm.dispatch(InputEvent::DataResult {
            demand_id,
            ok: true,
            value: Value::List(vec![Value::Map(todo1), Value::Map(todo2)]),
        });
        assert!(!data_out.patches.is_empty());

        let ssr_html = html::render_nodes_html(&vm.rendered);
        assert!(ssr_html.contains("Build Yuai"));
        assert!(ssr_html.contains("Ship Wasm"));
        assert!(ssr_html.contains("--y-text-decoration: line-through"));

        // Verify the exact same VM tree renders cleanly to the Terminal (TUI) driver!
        let tui_out = tui::render_tui(&vm.bundle, &vm.rendered, false);
        assert!(tui_out.contains("Build Yuai"));
        assert!(tui_out.contains("Ship Wasm"));

        // 4. Snapshot and rematerialize a completely fresh VM instance
        let snap_bytes = vm.snapshot().expect("snapshot");
        let mut restored = Vm::restore(reloaded_bundle, &snap_bytes).expect("restore");

        // 5. Find the <input> node id and dispatch an onInput event -> updates state & emits new demand!
        let input_id = find_tag_id(&restored.rendered, "input").expect("input node");
        let input_out = restored.dispatch(InputEvent::UserEvent {
            node_id: input_id,
            event: "input".into(),
            payload: Value::String("Wasm".into()),
        });

        assert_eq!(
            restored.root_state().and_then(|s| s.get("filter")),
            Some(&Value::String("Wasm".into()))
        );
        // Should unsubscribe old filter="" and subscribe filter="Wasm"
        assert!(input_out.demands.iter().any(|d| matches!(d, DemandOp::Subscribe { .. })));
        assert!(input_out.demands.iter().any(|d| matches!(d, DemandOp::Unsubscribe { .. })));

        // 6. Click on first <li> from original snapshot -> emits Todos.toggle command!
        let mut restored2 = Vm::restore(bundle, &snap_bytes).expect("restore 2");
        let li_id = find_tag_id(&restored2.rendered, "li").expect("li node");
        let click_out = restored2.dispatch(InputEvent::UserEvent {
            node_id: li_id,
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(click_out.commands.len(), 1);
        assert_eq!(click_out.commands[0].source, "Todos");
        assert_eq!(click_out.commands[0].command, "toggle");
        assert_eq!(click_out.commands[0].args.get("id"), Some(&Value::Int(1)));
    }

    #[test]
    fn target_queries_in_styles_render_and_css_media() {
        let src = r#"
target compact = form(mobile) || width < 640

component Adaptive {
  style card {
    padding: 1rem;
    when target {
      port(ios) => { corner-radius: 16px; }
      port(tui) => { border: single; }
      compact   => { padding: 0.5rem; }
      scheme(dark) => { background: #1c1c1e; }
    }
  }

  fun render {
    <Column::card>
      {when target {
        form(mobile) => <Heading>"Mobile Layout"</Heading>
        port(tui)    => <Heading>"Terminal Layout"</Heading>
        _            => <Heading>"Desktop Layout"</Heading>
      }}
    </Column>
  }
}
"#;
        let bundle = compile(src).expect("compile adaptive");

        // 1. Web CSS lowers compact + scheme(dark) to native @media, and omits port(ios)/port(tui)
        let css = html::compile_css(&bundle);
        assert!(css.contains("@media (max-width: 639px)"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(!css.contains("border-radius: 16px"));
        assert!(!css.contains("border: single"));

        // 2. iOS Target gets Mobile Layout + corner-radius: 16px + padding: 0.5rem
        let (ios_vm, _) = Vm::init_with_target(bundle.clone(), Route::default(), Target::ios());
        let ios_html = html::render_nodes_html(&ios_vm.rendered);
        assert!(ios_html.contains("Mobile Layout"));
        assert!(ios_html.contains("--y-corner-radius: 16px"));
        assert!(ios_html.contains("--y-padding: 0.5rem"));

        // 3. Cross-device handoff: snapshot from iOS -> restore -> TargetChanged to TUI!
        let snap = ios_vm.snapshot().expect("snap");
        let mut tui_vm = Vm::restore(bundle, &snap).expect("restore");
        let _ = tui_vm.dispatch(InputEvent::TargetChanged {
            target: Target::tui(),
        });
        let tui_out = tui::render_tui(&tui_vm.bundle, &tui_vm.rendered, false);
        assert!(tui_out.contains("Terminal Layout"));
        assert!(tui_out.contains("┌"));
    }

    #[test]
    fn requires_provides_check_and_auto_fix() {
        let web_only = r#"
component Card {
  style box {
    padding: 1rem;
    corner-radius: 12px;
    box-shadow: 0 4px 12px rgba(0,0,0,0.1);
    backdrop-filter: blur(8px);
  }

  fun render {
    <Column::box>
      <Heading>"Hello"</Heading>
    </Column>
  }
}
"#;
        // 1. Single-target web: zero errors!
        let web_diags = ports::check_source(web_only, &["web".into()]).expect("check web");
        assert!(web_diags.is_empty());

        // 2. Multi-target web+ios+tui: pinpoints corner-radius (missing tui), box-shadow & backdrop-filter (missing ios, tui)
        let targets = vec!["web".into(), "ios".into(), "tui".into()];
        let multi_diags = ports::check_source(web_only, &targets).expect("check multi");
        assert_eq!(multi_diags.len(), 3);

        // 3. Precompiled .ybc bundle check against tui (zero rebuild!)
        let bundle = compile(web_only).expect("compile");
        let gaps = ports::check_bundle_against_port(&bundle, "tui").expect("bundle check");
        assert_eq!(gaps.len(), 3);

        // 4. Auto-fix rewrites incompatible properties into grouped `when target` arms!
        let fixed = ports::fix_source(web_only, &targets).expect("fix");
        assert_eq!(fixed.moved_props, 3);
        assert!(fixed.unfixable.is_empty());
        assert!(fixed.rewritten.contains("port(web) || port(ios)"));
        assert!(fixed.rewritten.contains("port(web) => {"));

        // 5. Re-checking the rewritten source passes cleanly with ZERO errors!
        let after_diags = ports::check_source(&fixed.rewritten, &targets).expect("recheck");
        assert!(
            after_diags.is_empty(),
            "expected 0 diagnostics after fix, got: {:?}",
            after_diags
        );
    }

    #[test]
    fn per_instance_state_children_slots_streams_invalidation_signing_and_codegen() {
        let src = r#"
schema Todo {
  id: ID
  title: String
  done: Bool
}

source Todos {
  query list() : List(Todo)
  stream onlineCount() : Int
  command toggle(id: ID) : Result(Todo, String) invalidates [list]
}

component Card {
  property title : String
  state clicks : Int = 0

  fun render {
    <Column a11y-role="region" a11y-label={title}>
      <Heading>{title}</Heading>
      <Button a11y-label="Increment" onClick={clicks = clicks + 1}>"Clicks: #{clicks}"</Button>
      <slot />
    </Column>
  }
}

component App {
  fun render {
    <Column>
      <Card title="First">
        <Text>"Slot A"</Text>
      </Card>
      <Card title="Second">
        {when Todos.onlineCount() {
          Pending => <Text>"..."</Text>
          Ready(n) => <Text>"Online: #{n}"</Text>
        }}
        {when Todos.list() {
          Pending => <Text>"Loading..."</Text>
          Stale(items) => <Text>"Refreshing (#{items.length})"</Text>
          Ready(items) => <Button onClick={Todos.toggle(id: 1)}>"Items: #{items.length}"</Button>
        }}
      </Card>
    </Column>
  }
}
"#;
        let bundle = compile(src).expect("compile full feature test");

        // 1. Language-agnostic Contract Spec JSON
        let spec_json = codegen::contract_spec_json(&bundle).expect("json spec");
        assert!(spec_json.contains("\"spec_version\": 1"));
        assert!(spec_json.contains("\"invalidates\""));
        assert!(spec_json.contains("\"onlineCount\""));

        // 2. Boot VM -> subscribes to both stream (DemandKind::Stream) and query (DemandKind::Query)
        let (mut vm, init_out) = Vm::init(bundle.clone(), Route::default());
        assert!(init_out
            .demands
            .iter()
            .any(|d| matches!(d, DemandOp::Subscribe { kind: DemandKind::Stream, query, .. } if query == "onlineCount")));
        assert!(init_out
            .demands
            .iter()
            .any(|d| matches!(d, DemandOp::Subscribe { kind: DemandKind::Query, query, .. } if query == "list")));

        // Verify <slot /> children & ARIA lowering rendered properly
        let html_init = html::render_nodes_html(&vm.rendered);
        assert!(html_init.contains("Slot A"));
        assert!(html_init.contains("role=\"region\""));
        assert!(html_init.contains("aria-label=\"First\""));

        // 3. Per-instance state: click button in First Card -> Second Card stays at 0!
        let buttons = find_all_tag_ids(&vm.rendered, "Button");
        assert_eq!(buttons.len(), 2);
        let _ = vm.dispatch(InputEvent::UserEvent {
            node_id: buttons[0],
            event: "click".into(),
            payload: Value::Null,
        });
        let html_after_click = html::render_nodes_html(&vm.rendered);
        assert!(html_after_click.contains("Clicks: 1"));
        assert!(html_after_click.contains("Clicks: 0"));

        // 4. Fulfill list query, invoke toggle command -> CommandResult invalidates [list] -> Stale(T) + Refresh!
        let list_demand_id = init_out
            .demands
            .iter()
            .find_map(|d| match d {
                DemandOp::Subscribe {
                    demand_id, query, ..
                } if query == "list" => Some(demand_id.clone()),
                _ => None,
            })
            .unwrap();
        let _ = vm.dispatch(InputEvent::DataResult {
            demand_id: list_demand_id,
            ok: true,
            value: Value::List(vec![Value::Int(1), Value::Int(2)]),
        });
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        let toggle_btn = *btns.last().unwrap();
        let cmd_out = vm.dispatch(InputEvent::UserEvent {
            node_id: toggle_btn,
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(cmd_out.commands.len(), 1);
        let cmd_id = cmd_out.commands[0].command_id;

        let inv_out = vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_id,
            ok: true,
            value: Value::Null,
        });
        assert!(inv_out
            .demands
            .iter()
            .any(|d| matches!(d, DemandOp::Refresh { query, .. } if query == "list")));
        let stale_html = html::render_nodes_html(&vm.rendered);
        assert!(stale_html.contains("Refreshing (2)"));

        // 5. HMAC-SHA256 snapshot signing & forgery detection
        let secret = b"super-secret-key";
        let mut signed = vm.snapshot_signed(secret).expect("sign");
        let restored = Vm::restore_signed(bundle.clone(), &signed, secret).expect("verify & restore");
        assert!(html::render_nodes_html(&restored.rendered).contains("Clicks: 1"));
        // Tamper with 1 byte -> must fail verification!
        let last = signed.len() - 1;
        signed[last] ^= 0xFF;
        assert!(Vm::restore_signed(bundle, &signed, secret).is_err());
    }

    #[test]
    fn typechecker_rejects_invalid_props_and_sources() {
        let bad = r#"
component Child { property label : String; fun render { <Text>{label}</Text> } }
component Main { fun render { <Child /> } }
"#;
        let err = compile(bad).unwrap_err();
        assert!(err.message.contains("missing required property `label`"));
    }

    #[test]
    fn directory_namespacing_use_and_inline_modules() {
        let dir = std::env::temp_dir().join("yuai_test_dir_namespaces");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("components")).unwrap();

        // Two components in `components/` reference each other directly without `use`!
        std::fs::write(
            dir.join("components/Badge.yuai"),
            r#"component Badge { fun render { <Text>"badge"</Text> } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("components/Hero.yuai"),
            r#"component Hero { fun render { <Column><Badge /><Text>"hero"</Text></Column> } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("components/Footer.yuai"),
            r#"component Footer { fun render { <Text>"footer"</Text> } }"#,
        )
        .unwrap();

        // Main uses destructured `use`, qualified `<components::Footer />`, and inline `module`!
        std::fs::write(
            dir.join("Main.yuai"),
            r#"
use components::{Hero}
use extras::Tag

module extras {
  component Tag { fun render { <Text>"inline-mod"</Text> } }
}

component Main {
  fun render {
    <Column>
      <Hero />
      <Tag />
      <components::Footer />
    </Column>
  }
}
"#,
        )
        .unwrap();

        let bundle = compile_file(&dir.join("Main.yuai")).expect("compile namespaced project");
        let (vm, _) = Vm::init(bundle, Route::default());
        let html = html::render_nodes_html(&vm.rendered);
        assert!(html.contains("badge"));
        assert!(html.contains("hero"));
        assert!(html.contains("inline-mod"));
        assert!(html.contains("footer"));

        // Unresolved `use` fails cleanly
        let bad = compile("use nope::Missing\ncomponent Main { fun render { <Text>\"x\"</Text> } }");
        assert!(bad.unwrap_err().message.contains("unresolved `use nope::Missing`"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn find_all_tag_ids(nodes: &[RenderedNode], target: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for n in nodes {
            if let RenderedNode::Element {
                id, tag, children, ..
            } = n
            {
                if tag == target {
                    out.push(*id);
                }
                out.extend(find_all_tag_ids(children, target));
            }
        }
        out
    }

    fn find_tag_id(nodes: &[RenderedNode], target: &str) -> Option<u32> {
        for n in nodes {
            if let RenderedNode::Element {
                id, tag, children, ..
            } = n
            {
                if tag == target {
                    return Some(*id);
                }
                if let Some(found) = find_tag_id(children, target) {
                    return Some(found);
                }
            }
        }
        None
    }
}
