#[cfg(feature = "compiler")]
pub mod codegen;
#[cfg(feature = "compiler")]
pub mod compiler;
#[cfg(feature = "compiler")]
pub mod conformance;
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
#[cfg(feature = "compiler")]
pub mod test_runner;
pub mod tui;
#[cfg(feature = "compiler")]
pub mod typecheck;
pub mod value;
pub mod vm;

#[cfg(feature = "wasm")]
pub mod wasm;

#[cfg(feature = "compiler")]
pub use compiler::{compile, compile_file, compile_file_with_ports, compile_with_ports, CompileError};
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
    <web.div>
      <web.input value={filter} onInput={v => filter = v} placeholder="Filter..." />
      {when Todos.list(filter: filter) {
        Pending => <web.p>"Loading..."</web.p>
        Failed(err) => <web.p>"Error: #{err}"</web.p>
        Ready(todos) =>
          <web.ul>
            {for todo of todos key todo.id {
              <web.li::item(todo.done) onClick={Todos.toggle(id: todo.id)}>
                {todo.title}
              </web.li>
            }}
          </web.ul>
      }}
    </web.div>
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
        assert!(css.contains("var(--y-item--text-decoration)"));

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
        assert!(ssr_html.contains("--y-item--text-decoration: line-through"));

        // Verify the exact same VM tree renders cleanly to the Terminal (TUI) driver!
        let tui_out = tui::render_tui(&vm.bundle, &vm.rendered, false);
        assert!(tui_out.contains("Build Yuai"));
        assert!(tui_out.contains("Ship Wasm"));

        // 4. Snapshot and rematerialize a completely fresh VM instance
        let snap_bytes = vm.snapshot().expect("snapshot");
        let mut restored = Vm::restore(reloaded_bundle, &snap_bytes).expect("restore");

        // 5. Find the <input> node id and dispatch an onInput event -> updates state & emits new demand!
        let input_id = find_tag_id(&restored.rendered, "web::input").expect("input node");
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
        let li_id = find_tag_id(&restored2.rendered, "web::li").expect("li node");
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
use generic.*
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
        assert!(ios_html.contains("--y-card--corner-radius: 16px"));
        assert!(ios_html.contains("--y-card--padding: 0.5rem"));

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
use generic.*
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
use generic.*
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
        assert!(spec_json.contains("\"spec_version\": 2"));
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
use generic.*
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
            r#"use generic.*
component Badge { fun render { <Text>"badge"</Text> } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("components/Hero.yuai"),
            r#"use generic.*
component Hero { fun render { <Column><Badge /><Text>"hero"</Text></Column> } }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("components/Footer.yuai"),
            r#"use generic.*
component Footer { fun render { <Text>"footer"</Text> } }"#,
        )
        .unwrap();

        // Main uses destructured `use`, qualified `<components::Footer />`, and inline `module`!
        std::fs::write(
            dir.join("Main.yuai"),
            r#"
use generic.*
use components::{Hero}
use extras::Tag

module extras {
  use generic.*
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

    #[test]
    fn open_ports_widgets_binary_handles_and_semantic_normalization() {
        let src = r#"
use generic.*
port garnet {
  form: desktop
  capabilities: [hover, gpu_canvas]
  provides primitives { Box, Column, Row, Text, Button, Layer }
  provides widgets { TimeSeriesChart }
  provides styles { padding, color, background }
  provides events { click, hover }
  normalizes { Heading => Text }
}

port bare_tui {
  form: terminal
  capabilities: [keyboard]
  provides primitives { Box, Column, Text }
  provides styles { padding, color }
  provides events { key }
  normalizes { Heading => Text }
}

widget TimeSeriesChart {
  property data : Handle
  property yUnit : String = "%"
  event onHover(point: Any)
  fallback {
    <Text>"Chart fallback"</Text>
  }
}

source Telemetry {
  query buffer(pid: Int) : Handle
}

component Main {
  fun render {
    <Column>
      <Heading>"Panopticon"</Heading>
      {when Telemetry.buffer(pid: 42) {
        Pending => <Text>"Loading..."</Text>
        Ready(buf) => <TimeSeriesChart data={buf} yUnit="ms" />
      }}
    </Column>
  }
}
"#;
        let bundle = compile(src).expect("compile open port + widget");
        assert!(ports::check_bundle_against_port(&bundle, "garnet").unwrap().is_empty());
        assert!(ports::check_bundle_against_port(&bundle, "bare_tui").unwrap().is_empty());

        // Bidirectional `.port.json` <-> `.yuai` port manifest generation
        let garnet_def = bundle.get_port("garnet").unwrap();
        let json = serde_json::to_string_pretty(garnet_def).unwrap();
        let parsed = ports::port_def_from_json(&json).unwrap();
        assert_eq!(parsed.name, "garnet");
        assert!(parsed.widgets.contains("TimeSeriesChart"));
        let yuai_src = ports::port_def_to_yuai(&parsed);
        assert!(yuai_src.contains("port garnet"));
        assert!(yuai_src.contains("TimeSeriesChart"));

        // On garnet port: renders TimeSeriesChart with typed Handle prop and normalizes Heading -> Text
        let garnet_target = Target {
            port: "garnet".into(),
            form: "desktop".into(),
            scheme: "dark".into(),
            width: 1440,
            capabilities: vec!["hover".into(), "gpu_canvas".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        };
        let (mut vm, batch) = Vm::init_with_target(bundle.clone(), Route::default(), garnet_target);
        let did = match &batch.demands[0] {
            DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
            _ => panic!("expected subscribe"),
        };
        let handle = Value::Handle {
            kind: "SeriesBuffer".into(),
            id: 7,
            version: 3,
        };
        vm.dispatch(InputEvent::DataResult {
            demand_id: did.clone(),
            ok: true,
            value: handle.clone(),
        });

        let RenderedNode::Element { children, .. } = &vm.rendered[0] else {
            panic!("expected root Column");
        };
        // Heading normalized to Text on garnet
        assert!(matches!(&children[0], RenderedNode::Element { tag, .. } if tag == "Text"));
        // TimeSeriesChart receives typed Handle value in `props`
        match &children[1] {
            RenderedNode::Element { tag, props, .. } => {
                assert_eq!(tag, "TimeSeriesChart");
                assert_eq!(props.get("data"), Some(&handle));
                assert_eq!(props.get("yUnit"), Some(&Value::String("ms".into())));
            }
            other => panic!("expected TimeSeriesChart widget, got {:?}", other),
        }

        // On bare_tui port (doesn't provide TimeSeriesChart): renders fallback automatically!
        let tui_target = Target {
            port: "bare_tui".into(),
            form: "terminal".into(),
            scheme: "dark".into(),
            width: 80,
            capabilities: vec!["keyboard".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        };
        let (mut vm_tui, _) = Vm::init_with_target(bundle, Route::default(), tui_target);
        vm_tui.dispatch(InputEvent::DataResult {
            demand_id: did,
            ok: true,
            value: handle,
        });
        let html = html::render_nodes_html(&vm_tui.rendered);
        assert!(html.contains("Chart fallback"));
    }

    #[test]
    fn consumer_stream_combinators_window_collect_keyed_and_fold() {
        let src = r#"
use generic.*
source Telemetry {
  stream metric(pid: Int) : Any
  stream fibers(pid: Int) : Any
}

component Main {
  fun render {
    <Column>
      {when Telemetry.metric(pid: 1) {
        Ready(m) => <Text>"latest:#{m.cpu}"</Text>
      }}
      {when Telemetry.metric(pid: 1).window(2) {
        Ready(pts) => <Text>"win:#{pts.len}:#{pts[0].cpu},#{pts[1].cpu}"</Text>
      }}
      {when Telemetry.metric(pid: 1).fold(0, (peak, m) => m.cpu > peak ? m.cpu : peak) {
        Ready(peak) => <Text>"peak:#{peak}"</Text>
      }}
      {when Telemetry.fibers(pid: 1).keyed("id") {
        Ready(fs) => <Text>"fibers:#{fs.len}:#{fs[0].name}"</Text>
      }}
    </Column>
  }
}
"#;
        let bundle = compile(src).expect("compile stream combinators");
        let (mut vm, batch) = Vm::init(bundle, Route::default());
        // Three consumers on Telemetry.metric(pid: 1) share ONE subscription + one for fibers
        assert_eq!(batch.demands.len(), 2);

        let metric_id = crate::vm::make_demand_id(
            "Telemetry",
            "metric",
            &[("pid".into(), Value::Int(1))].into_iter().collect(),
        );
        let fibers_id = crate::vm::make_demand_id(
            "Telemetry",
            "fibers",
            &[("pid".into(), Value::Int(1))].into_iter().collect(),
        );

        for cpu in [20, 85, 40] {
            let mut m = std::collections::BTreeMap::new();
            m.insert("cpu".into(), Value::Int(cpu));
            vm.dispatch(InputEvent::StreamDelta {
                demand_id: metric_id.clone(),
                op: crate::protocol::StreamDeliveryOp::Delta,
                value: Value::Map(m),
            });
        }

        // Keyed upsert + remove patch
        let patch1 = Value::from_json(&serde_json::json!({
            "upsert": [
                { "id": "f1", "name": "main" },
                { "id": "f2", "name": "gc" }
            ]
        }));
        vm.dispatch(InputEvent::StreamDelta {
            demand_id: fibers_id.clone(),
            op: crate::protocol::StreamDeliveryOp::Patch,
            value: patch1,
        });
        let patch2 = Value::from_json(&serde_json::json!({
            "remove": ["f1"],
            "upsert": [{ "id": "f2", "name": "gc-sweep" }]
        }));
        vm.dispatch(InputEvent::StreamDelta {
            demand_id: fibers_id,
            op: crate::protocol::StreamDeliveryOp::Patch,
            value: patch2,
        });

        let html = html::render_nodes_html(&vm.rendered);
        assert!(html.contains("latest:40"), "got: {}", html);
        assert!(html.contains("win:2:85,40"), "got: {}", html);
        assert!(html.contains("peak:85"), "got: {}", html);
        assert!(html.contains("fibers:1:gc-sweep"), "got: {}", html);
    }

    #[test]
    fn language_expressiveness_commands_host_listeners_and_slots() {
        let src = r##"
use generic.*
enum Severity { Info, Warn, Critical }

fun formatKb(bytes: Int) : String {
  let kb = bytes / 1024;
  "#{kb} KB"
}

source Runtime {
  command gc(pid: Int) : Result(String, String)
}

component Panel {
  property title : String
  event pick(name: String)

  style btn {
    color: #111;
    when state {
      hover => { color: #e8744a; }
    }
  }

  fun render {
    <Column>
      <slot name="header" />
      <Button::btn tooltip="Select panel" onClick={emit pick(title)}>{title}</Button>
      <slot />
    </Column>
  }
}

component Main {
  state palette : Bool = false
  state picked : String = ""
  state toast : String = ""
  state sev : String = "Critical"
  signal gc = Idle

  fun render {
    <Column>
      <Host onShortcut("mod+k")={palette = !palette} />
      {if palette {
        <Layer kind="modal">
          <Host onShortcut("escape")={palette = false} />
          <Text>"Palette Open"</Text>
        </Layer>
      }}
      {let mem = formatKb(4096);
        <Text>"Mem:#{mem} Route:#{Route.path}"</Text>
      }
      {when sev {
        Critical => <Text>"SEV:CRIT"</Text>
        _ => <Text>"SEV:OTHER"</Text>
      }}
      <Panel title="Heap" onPick={n => { picked = n; toast = "Picked #{n}" }}>
        <Slot name="header"><Text>"HDR"</Text></Slot>
        <Text>"BODY"</Text>
      </Panel>
      <Button disabled={gc.isRunning} onClick={
        gc = Runtime.gc(pid: 9) {
          ok(msg) => { toast = "OK:#{msg}" }
          err(e) => { toast = "ERR:#{e}" }
        }
      }>"GC"</Button>
      {when gc {
        Idle => <Text>"GC:idle"</Text>
        Running => <Text>"GC:running"</Text>
        Succeeded(v) => <Text>"GC:ok:#{v}"</Text>
        Failed(e) => <Text>"GC:err:#{e}"</Text>
      }}
      <Text>"picked:#{picked} toast:#{toast}"</Text>
    </Column>
  }
}
"##;
        let bundle = compile(src).expect("compile full v2 expressiveness");
        // Verify `when state { hover => ... }` lowers to CSS `:hover`
        let css = html::compile_css(&bundle);
        assert!(css.contains(".y-Panel-btn:hover"), "css: {}", css);

        let route = Route {
            path: "/process/9".into(),
            params: Default::default(),
        };
        let (mut vm, batch) = Vm::init(bundle, route);
        // `<Host onShortcut("mod+k") />` registered 1 listener
        assert_eq!(batch.listeners.len(), 1);
        let mod_k_id = match &batch.listeners[0] {
            crate::protocol::ListenerOp::Register { listener_id, kind, spec } => {
                assert_eq!(kind, "shortcut");
                assert_eq!(spec.as_deref(), Some("mod+k"));
                listener_id.clone()
            }
            _ => panic!("expected register"),
        };

        let html0 = html::render_nodes_html(&vm.rendered);
        assert!(html0.contains("Mem:4 KB Route:/process/9"), "{}", html0);
        assert!(html0.contains("SEV:CRIT"), "{}", html0);
        assert!(html0.contains("HDR") && html0.contains("BODY"), "{}", html0);
        assert!(html0.contains("title=\"Select panel\""), "{}", html0);
        assert!(html0.contains("GC:idle"), "{}", html0);

        // Trigger HostEvent mod+k -> opens palette & registers escape shortcut
        let b_open = vm.dispatch(InputEvent::HostEvent {
            listener_id: mod_k_id,
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("Palette Open"));
        let esc_id = b_open
            .listeners
            .iter()
            .find_map(|l| match l {
                crate::protocol::ListenerOp::Register { listener_id, spec, .. } if spec.as_deref() == Some("escape") => {
                    Some(listener_id.clone())
                }
                _ => None,
            })
            .expect("escape listener registered");

        // Trigger escape -> closes palette & unregisters escape listener
        let b_close = vm.dispatch(InputEvent::HostEvent {
            listener_id: esc_id.clone(),
            payload: Value::Null,
        });
        assert!(!html::render_nodes_html(&vm.rendered).contains("Palette Open"));
        assert!(b_close
            .listeners
            .iter()
            .any(|l| matches!(l, crate::protocol::ListenerOp::Unregister { listener_id } if listener_id == &esc_id)));

        // Click Panel button -> child `emit pick(title)` -> parent multi-statement handler
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        vm.dispatch(InputEvent::UserEvent {
            node_id: btns[0],
            event: "click".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("picked:Heap toast:Picked Heap"));

        // Click GC button -> Command Running -> CommandResult error -> Failed + inline err handler!
        let b_cmd = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("GC:running"));
        let cmd_id = b_cmd.commands[0].command_id;
        vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_id,
            ok: false,
            value: Value::String("denied".into()),
        });
        let html_err = html::render_nodes_html(&vm.rendered);
        assert!(html_err.contains("GC:err:denied"), "{}", html_err);
        assert!(html_err.contains("toast:ERR:denied"), "{}", html_err);

        // Pure helper enforcement: mutating state inside `fun` fails typecheck
        let impure = r##"
use generic.*
component Bad {
  state x : Int = 0
  fun bump() : Int { x = 1; x }
  fun render { <Text>"#{bump()}"</Text> }
}
"##;
        assert!(compile(impure).unwrap_err().message.contains("cannot mutate state"));
    }

    #[test]
    fn unified_signals_commands_loops_derived_and_streams() {
        let src = r##"
use generic.*
source Runtime {
  stream cpu(pid: Int) : Float
  command gc(pid: Int) : Result(String, Any)
}

component JobBadge {
  property label : String
  property status : Signal(CommandState(String, Any))

  fun render {
    {when status {
      Idle => <Text>"#{label}:idle"</Text>
      Running => <Text>"#{label}:running"</Text>
      Succeeded(msg) => <Text>"#{label}:ok:#{msg}"</Text>
      Failed(e) => <Text>"#{label}:err:#{e}"</Text>
    }}
  }
}

component CpuSummary {
  property samples : Signal(QueryState(List(Float)))

  fun render {
    {when samples {
      Pending => <Text>"CPU:pending"</Text>
      Ready(pts) => <Text>"CPU:count=#{pts.len}"</Text>
      Failed(e) => <Text>"CPU:err:#{e}"</Text>
    }}
  }
}

component Main {
  signal activePid : Int = 9
  signal pidLabel => "PID-#{activePid}"
  signal cpu => Runtime.cpu(pid: activePid).window(2)
  signal mainGc : Signal(CommandState(String, Any)) = Idle
  signal jobs = {}

  fun render {
    <Column>
      <Text>{pidLabel}</Text>
      <CpuSummary samples={cpu} />
      {when cpu {
        Pending => <Text>"INLINE:pending"</Text>
        Ready(pts) => <Text>"INLINE:last=#{pts[pts.len - 1]}"</Text>
        Failed(e) => <Text>"INLINE:err:#{e}"</Text>
      }}
      <Button onClick={activePid = 10}>"Switch"</Button>
      <Button onClick={mainGc = Runtime.gc(pid: activePid)}>"MainGC"</Button>
      <JobBadge label="Main" status={mainGc} />
      {for pid of [9, 10] key pid {
        <Row>
          <Button onClick={jobs[pid] = Runtime.gc(pid: pid)}>"GC-#{pid}"</Button>
          <JobBadge label="Row-#{pid}" status={jobs[pid]} />
        </Row>
      }}
    </Column>
  }
}
"##;
        let bundle = compile(src).expect("compile unified signals");
        let (mut vm, batch) = Vm::init(bundle.clone(), Route::default());

        // Single host subscription for `signal cpu => Runtime.cpu(pid: 9).window(2)` shared by child + inline when
        assert_eq!(batch.demands.len(), 1);
        let demand_pid9 = match &batch.demands[0] {
            DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
            _ => panic!("expected subscribe"),
        };
        let html0 = html::render_nodes_html(&vm.rendered);
        assert!(html0.contains("PID-9"), "{}", html0);
        assert!(html0.contains("CPU:pending"), "{}", html0);
        assert!(html0.contains("INLINE:pending"), "{}", html0);
        assert!(html0.contains("Main:idle"), "{}", html0);
        assert!(html0.contains("Row-9:idle"), "{}", html0);
        assert!(html0.contains("Row-10:idle"), "{}", html0);

        // Stream ticks update BOTH CpuSummary child and inline `when cpu` from one rolling window
        for v in [10.0, 20.0, 30.0] {
            vm.dispatch(InputEvent::StreamDelta {
                demand_id: demand_pid9.clone(),
                op: crate::protocol::StreamDeliveryOp::Append,
                value: Value::Float(v),
            });
        }
        let html_stream = html::render_nodes_html(&vm.rendered);
        assert!(html_stream.contains("CPU:count=2"), "{}", html_stream);
        assert!(html_stream.contains("INLINE:last=30"), "{}", html_stream);

        // Per-row command signals in loop are completely isolated!
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        // btns: [0]=Switch, [1]=MainGC, [2]=GC-9, [3]=GC-10
        let b_row9 = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[2],
            event: "click".into(),
            payload: Value::Null,
        });
        let cmd_row9 = b_row9.commands[0].command_id;
        let html_r9 = html::render_nodes_html(&vm.rendered);
        assert!(html_r9.contains("Row-9:running"), "{}", html_r9);
        assert!(html_r9.contains("Row-10:idle"), "{}", html_r9);
        assert!(html_r9.contains("Main:idle"), "{}", html_r9);

        // Fire Row-10 concurrently while Row-9 is still running
        let b_row10 = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[3],
            event: "click".into(),
            payload: Value::Null,
        });
        let cmd_row10 = b_row10.commands[0].command_id;
        assert_ne!(cmd_row9, cmd_row10);

        // Complete Row-9 with success and Row-10 with error
        vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_row9,
            ok: true,
            value: Value::String("freed 8MB".into()),
        });
        vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_row10,
            ok: false,
            value: Value::String("busy".into()),
        });
        let html_done = html::render_nodes_html(&vm.rendered);
        assert!(html_done.contains("Row-9:ok:freed 8MB"), "{}", html_done);
        assert!(html_done.contains("Row-10:err:busy"), "{}", html_done);
        assert!(html_done.contains("Main:idle"), "{}", html_done);

        // Race safety: invoke MainGC twice; stale first result must NOT clobber second invocation!
        let b_m1 = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        let cmd_m1 = b_m1.commands[0].command_id;
        let b_m2 = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        let cmd_m2 = b_m2.commands[0].command_id;
        vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_m1,
            ok: false,
            value: Value::String("stale-error".into()),
        });
        // Main must STILL be running because `mainGc` now holds `cmd_m2`!
        assert!(html::render_nodes_html(&vm.rendered).contains("Main:running"));
        // Stale cmd_m1 should have been GC'd from command_states
        assert!(!vm.command_states.contains_key(&cmd_m1));

        // Snapshot + restore preserves active command signal state
        let snap = vm.snapshot().expect("snapshot");
        let mut restored = Vm::restore(bundle, &snap).expect("restore");
        assert!(html::render_nodes_html(&restored.rendered).contains("Row-9:ok:freed 8MB"));
        assert!(html::render_nodes_html(&restored.rendered).contains("Row-10:err:busy"));
        assert!(html::render_nodes_html(&restored.rendered).contains("Main:running"));

        // Completing cmd_m2 on the original VM transitions Main from Running -> Succeeded
        vm.dispatch(InputEvent::CommandResult {
            command_id: cmd_m2,
            ok: true,
            value: Value::String("ok2".into()),
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("Main:ok:ok2"));

        // Changing derived dependency `activePid = 10` unsubscribes pid 9 and subscribes pid 10
        let b_switch = restored.dispatch(InputEvent::UserEvent {
            node_id: btns[0],
            event: "click".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&restored.rendered).contains("PID-10"));
        assert!(b_switch.demands.iter().any(|d| matches!(d, DemandOp::Unsubscribe { demand_id } if demand_id == &demand_pid9)));
        assert!(b_switch.demands.iter().any(|d| matches!(d, DemandOp::Subscribe { source, query, .. } if source == "Runtime" && query == "cpu")));

        // Verify compile-time diagnostics for old global command observation and invalid signal mutation
        let old_global = r#"
use generic.*
source Runtime { command gc(pid: Int) : Result(String, Any) }
component Bad {
  fun render {
    {when Runtime.gc { Idle => <Text>"x"</Text> }}
  }
}
"#;
        let err_global = compile(old_global).unwrap_err();
        assert!(err_global.message.contains("bind it to a signal"), "{}", err_global.message);

        let bad_mutate_derived = r#"
use generic.*
component Bad {
  signal count = 0
  signal doubled => count * 2
  fun render {
    <Button onClick={doubled = 5}>"No"</Button>
  }
}
"#;
        let err_derived = compile(bad_mutate_derived).unwrap_err();
        assert!(err_derived.message.contains("derived signal"), "{}", err_derived.message);

        let bad_eq_demand = r##"
use generic.*
source S { query q() : Int }
component Bad {
  signal x = S.q()
  fun render { <Text>"#{x.value}"</Text> }
}
"##;
        let err_eq = compile(bad_eq_demand).unwrap_err();
        assert!(err_eq.message.contains("use `signal x => S.q(...)`"), "{}", err_eq.message);
    }

    #[test]
    fn ergonomics_boolean_attrs_control_flow_list_transforms_and_css_scoping() {
        let src = r##"
use generic.*
enum Severity { Info, Warn, Critical }

fun severityLabel(s: Severity) : String {
  when s {
    Critical => "HIGH"
    Warn => "MED"
    Info => "LOW"
  }
}

component Main {
  signal busy : Bool = false
  signal draft : String = ""
  signal items = [
    { name: "db", cpu: 85 },
    { name: "web", cpu: 12 },
    { name: "worker", cpu: 48 }
  ]

  style tone(c: String) { color: #{c}; }
  style accent(c: String) { color: #{c}; }

  fun render {
    <Column>
      <Box::tone("red")::accent("blue")>
        <Text>"#{severityLabel(Critical)}"</Text>
      </Box>
      <Button disabled={busy} onClick={
        if draft.trim().len > 0 {
          busy = true
          draft = ""
        } else {
          busy = false
        }
      }>"Submit"</Button>
      <Input value={draft} onInput={v => draft = v} />
      {let hot = items.filter(p => p.cpu > 20).sortByDesc(p => p.cpu).map(p => p.name);
        <Text>"Hot:#{hot.join(\",\")}"</Text>
      }
      {when busy {
        true => {
          <Heading>"Working"</Heading>
          <Text>"Please wait"</Text>
        }
        false => {
          <Heading>"Ready"</Heading>
          <Text>"Idle"</Text>
        }
      }}
    </Column>
  }
}
"##;
        let bundle = compile(src).expect("compile ergonomics");
        let css = html::compile_css(&bundle);
        assert!(css.contains("var(--y-tone--color)"), "{}", css);
        assert!(css.contains("var(--y-accent--color)"), "{}", css);

        let (mut vm, _) = Vm::init(bundle, Route::default());
        let html0 = html::render_nodes_html(&vm.rendered);
        assert!(html0.contains("HIGH"), "{}", html0);
        assert!(html0.contains("Hot:db,worker"), "{}", html0);
        assert!(html0.contains("Ready") && html0.contains("Idle"), "{}", html0);
        // Boolean attribute `disabled={false}` MUST be omitted in HTML!
        assert!(!html0.contains("disabled"), "should omit disabled=false: {}", html0);
        // Scoped CSS vars do not collide
        assert!(html0.contains("--y-tone--color: red"), "{}", html0);
        assert!(html0.contains("--y-accent--color: blue"), "{}", html0);

        // Clicking Submit while draft is empty takes `else` branch (busy stays false -> zero-change skip!)
        let btn_id = find_tag_id(&vm.rendered, "Button").unwrap();
        let before_exec = vm.stats.executed_component_renders;
        let _ = vm.dispatch(InputEvent::UserEvent {
            node_id: btn_id,
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(vm.stats.executed_component_renders, before_exec);
        assert!(vm.stats.skipped_reconciles >= 1);

        // Type draft then Submit -> `if` branch sets busy=true -> bare `disabled` attribute emitted!
        let inp_id = find_tag_id(&vm.rendered, "Input").unwrap();
        vm.dispatch(InputEvent::UserEvent {
            node_id: inp_id,
            event: "input".into(),
            payload: Value::String("go".into()),
        });
        vm.dispatch(InputEvent::UserEvent {
            node_id: btn_id,
            event: "click".into(),
            payload: Value::Null,
        });
        let html1 = html::render_nodes_html(&vm.rendered);
        assert!(html1.contains(" disabled>"), "expected bare disabled attr: {}", html1);
        assert!(html1.contains("Working") && html1.contains("Please wait"), "{}", html1);
    }

    #[test]
    fn stores_themes_shared_styles_routes_and_signal_selective_rerender() {
        let src = r##"
use generic.*
theme {
  accent: "#0ea5e9"
  surface: "#ffffff"
  when target {
    scheme(dark) => {
      surface: "#0b1120"
    }
  }
}

style panel {
  background: $surface;
  padding: 1rem;
}

store Workspace {
  signal selectedPid : Int = 9
  signal countA : Int = 0
  signal countB : Int = 0
  signal selectedLabel => "PID:#{selectedPid}"

  fun select(pid: Int) {
    selectedPid = pid
  }
  fun bumpA() {
    countA = countA + 1
  }
}

component PaneA {
  fun render {
    <Box::panel>
      <Text>"A:#{Workspace.countA} #{Workspace.selectedLabel}"</Text>
      <Button onClick={Workspace.bumpA()}>"BumpA"</Button>
    </Box>
  }
}

component PaneB {
  fun render {
    <Box>
      <Text>"B:#{Workspace.countB} #{theme.surface}"</Text>
    </Box>
  }
}

component ChildRow {
  property id : Int
  signal clicks : Int = 0
  fun render {
    <Button onClick={clicks = clicks + 1}>"Row#{id}:#{clicks}"</Button>
  }
}

component Main {
  signal showExtra : Bool = true
  fun render {
    <Column>
      <Text>"Route:#{Route.path} Match:#{Route.matches(\"/process/:pid\")}"</Text>
      <Button onClick={Route.go("/process/42")}>"Go42"</Button>
      <Button onClick={showExtra = !showExtra}>"Toggle"</Button>
      <PaneA />
      <PaneB />
      {if showExtra {
        <ChildRow id={1} />
      }}
    </Column>
  }
}
"##;
        let bundle = compile(src).expect("compile stores/themes/routes");
        let css = html::compile_css(&bundle);
        assert!(css.contains("--y-theme-accent: #0ea5e9"), "{}", css);
        assert!(css.contains("var(--y-theme-surface)"), "{}", css);
        assert!(css.contains("@media (prefers-color-scheme: dark)"), "{}", css);

        let (mut vm, _) = Vm::init(bundle.clone(), Route { path: "/".into(), params: Default::default() });
        let html0 = html::render_nodes_html(&vm.rendered);
        assert!(html0.contains("A:0 PID:9"), "{}", html0);
        assert!(html0.contains("B:0 #ffffff"), "{}", html0);
        assert!(html0.contains("Match:false"), "{}", html0);
        assert!(vm.instance_state.len() >= 4); // root, PaneA, PaneB, ChildRow

        // 1. Click BumpA -> Workspace.countA changes:
        //    PaneA MUST re-render, while PaneB & ChildRow MUST BE SKIPPED by signal-driven cache!
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        // btns: [0]=Go42, [1]=Toggle, [2]=BumpA, [3]=Row#1
        let skipped_before = vm.stats.skipped_component_renders;
        let exec_before = vm.stats.executed_component_renders;
        vm.dispatch(InputEvent::UserEvent {
            node_id: btns[2],
            event: "click".into(),
            payload: Value::Null,
        });
        let html1 = html::render_nodes_html(&vm.rendered);
        assert!(html1.contains("A:1 PID:9"), "{}", html1);
        // Root + PaneA re-rendered (2), PaneB + ChildRow were skipped (2)!
        assert_eq!(vm.stats.executed_component_renders - exec_before, 2);
        assert_eq!(vm.stats.skipped_component_renders - skipped_before, 2);

        // 2. Navigate via Route.go("/process/42") -> emits RouteOp + updates Route.matches!
        let nav_batch = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[0],
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(nav_batch.routes.len(), 1);
        assert_eq!(
            nav_batch.routes[0],
            crate::protocol::RouteOp::Navigate {
                path: "/process/42".into(),
                replace: false
            }
        );
        assert!(html::render_nodes_html(&vm.rendered).contains("Match:true"));

        // 3. Unmount GC: toggle showExtra=false -> ChildRow instance_state & node_ids are pruned!
        let states_before = vm.instance_state.len();
        let nodes_before = vm.node_ids.len();
        vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        assert!(vm.instance_state.len() < states_before);
        assert!(vm.node_ids.len() < nodes_before);

        // 4. Snapshot + restore preserves Store state (`countA == 1`)!
        let snap = vm.snapshot().expect("snapshot");
        let restored = Vm::restore(bundle, &snap).expect("restore");
        assert!(html::render_nodes_html(&restored.rendered).contains("A:1 PID:9"));
    }

    #[test]
    fn typecheck_schema_fields_exhaustiveness_contract_spec_v2_and_yuai_test_runner() {
        // 1. Schema field typo caught at compile time!
        let bad_field = r##"
use generic.*
schema Task { id: ID, title: String }
source Tasks { query list() : List(Task) }
component Main {
  fun render {
    {when Tasks.list() {
      Ready(items) => {for t of items { <Text>{t.titel}</Text> }}
    }}
  }
}
"##;
        let err = compile(bad_field).unwrap_err();
        assert!(err.message.contains("no field named `titel`"), "{}", err.message);

        // 2. Non-exhaustive enum `when` caught at compile time!
        let bad_enum = r#"
use generic.*
enum Mode { Fast, Safe, Turbo }
component Main {
  property mode : Mode = Fast
  fun render {
    {when mode {
      Fast => <Text>"F"</Text>
      Safe => <Text>"S"</Text>
    }}
  }
}
"#;
        let err = compile(bad_enum).unwrap_err();
        assert!(err.message.contains("missing variant(s) Turbo"), "{}", err.message);

        // 3. Custom port checking in `ports::check_source` + v2 ContractSpec + declarative `test` block!
        let full = r##"
use generic.*
enum Status { Ok, Err }
schema Metric { ts: Int, raw: Bytes, buf: Handle }

port garnet {
  form: desktop
  provides styles { padding, color, gpu-blur }
  provides widgets { Chart }
  provides events { click }
}

widget Chart {
  property data : Handle
  fallback { <Text>"No chart"</Text> }
}

store Ui {
  signal count : Int = 0
  fun inc() { count = count + 1 }
}

source Runtime {
  query metrics() : Map(String, Metric)
  command gc(pid: Int) : Result(String, Any)
}

component Main {
  signal gc : Signal(CommandState(String, Any)) = Idle
  style box {
    padding: 4px;
    when target {
      port(garnet) => { gpu-blur: 8px; }
    }
  }
  fun render {
    <Column::box>
      <Text>"Count:#{Ui.count}"</Text>
      <Button onClick={Ui.inc()}>"Inc"</Button>
      <Button onClick={gc = Runtime.gc(pid: 9)}>"Collect"</Button>
      {when gc {
        Idle => <Text>"Waiting"</Text>
        Running => <Text>"Running"</Text>
        Succeeded(v) => <Text>"Done:#{v}"</Text>
        Failed(e) => <Text>"Err:#{e}"</Text>
      }}
    </Column>
  }
}

test "store action and command signal flow" {
  render Main
  expect "Count:0"
  expect "Waiting"
  click "Inc"
  expect "Count:1"
  click "Collect"
  expect "Running"
  reply Runtime.gc "freed 4MB"
  expect "Done:freed 4MB"
}
"##;
        // Custom port check (`web,garnet`) passes with zero diagnostics!
        let diags = ports::check_source(full, &["web".into(), "garnet".into()]).expect("check_source");
        assert!(diags.is_empty(), "unexpected diags: {:?}", diags);

        // v2 ContractSpec includes enums, widgets, ports, stores, Bytes, Handle, Map!
        let bundle = compile(full).expect("compile full");
        let spec = codegen::build_contract_spec(&bundle);
        assert_eq!(spec.spec_version, 2);
        assert_eq!(spec.enums.len(), 1);
        assert_eq!(spec.widgets.len(), 1);
        assert_eq!(spec.ports.len(), 1);
        assert_eq!(spec.stores.len(), 1);
        assert_eq!(
            spec.schemas[0].fields[1].ty,
            codegen::TypeRef::Primitive { name: "Bytes".into() }
        );
        assert_eq!(
            spec.schemas[0].fields[2].ty,
            codegen::TypeRef::Primitive { name: "Handle".into() }
        );
        assert!(matches!(
            spec.sources[0].queries[0].returns,
            codegen::TypeRef::Map { .. }
        ));

        // Declarative `yuai test` runner executes all `test "..." { ... }` blocks!
        let outcomes = test_runner::run_bundle_tests(&bundle);
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].passed, "{:?}", outcomes[0].error);
    }

    #[test]
    fn prismatic_readiness_desktop_primitives_multi_arg_events_reduce_narrow_capture_and_ffi() {
        let src = r##"
use generic.*
theme {
  surface: "#ffffff"
  accent: "#0ea5e9"
  when target {
    scheme(dark) => {
      surface: "#0b1120"
    }
  }
}

style flexCard {
  display: flex;
  flex-direction: column;
  flex-grow: 1;
  flex-shrink: 0;
  min-height: 0;
  overflow: hidden;
  font-family: mono;
  background: $surface;
  when state {
    hover => { border: 1px solid $accent; }
  }
}

store Workspace {
  signal focused : String = ""
  fun focus(id: String, name: String) {
    focused = "#{id}:#{name}"
  }
}

source Metrics {
  stream cpu() : Float
}

component Sidebar {
  event pick(id: String, name: String)

  fun render {
    <Column::flexCard>
      <Button onClick={emit pick("f-42", "worker-1")}>"PickFiber"</Button>
      <Spacer />
      <Select value="60">
        <Option value="30">"30s"</Option>
        <Option value="60">"1m"</Option>
      </Select>
      <Toggle checked={true} />
    </Column>
  }
}

component Main {
  signal cpu => Metrics.cpu()
  signal hoverX : Int = 120
  signal hoverY : Int = 84

  fun render {
    <Row>
      <Host onShortcut("mod+k")={hoverX = 200} />
      <Sidebar onPick={(id, name) => Workspace.focus(id, name)} />
      {let nums = [[1, 2], [3, 4]].flatMap(g => g);
        let total = nums.reduce(0, (acc, n) => acc + n);
        let clamped = clamp(max(total, 5), 0, 8);
        let label = "fiber-main".replace("-", "_");
        <Text tooltip-title="Summary" tooltip="Details">"Sum:#{total} Clamp:#{clamped} Label:#{label} Starts:#{label.startsWith(\"fiber\")}"</Text>
      }
      {when cpu {
        Pending => <Text>"CPU:pending"</Text>
        Ready(v) => <Text>"CPU:#{v}"</Text>
      }}
      <Text>"Focused:#{Workspace.focused}"</Text>
      <Layer kind="popover" x={hoverX} y={hoverY}>
        <Text>"Floating"</Text>
      </Layer>
    </Row>
  }
}
"##;
        // 1. All desktop flex/typography styles pass 4-target check cleanly!
        let diags = ports::check_source(
            src,
            &["web".into(), "ios".into(), "macos".into(), "tui".into()],
        )
        .expect("check_source");
        assert!(diags.is_empty(), "unexpected style diags: {:?}", diags);

        let bundle = compile(src).expect("compile prismatic readiness");
        let (mut vm, batch) = Vm::init(bundle.clone(), Route::default());
        let html0 = html::render_nodes_html(&vm.rendered);
        assert!(html0.contains("Sum:10 Clamp:8 Label:fiber_main Starts:true"), "{}", html0);
        assert!(html0.contains("left: 120px; top: 84px"), "{}", html0);
        assert!(html0.contains("data-tooltip-title=\"Summary\""), "{}", html0);
        assert!(html0.contains("<select"), "{}", html0);
        assert!(html0.contains("role=\"switch\""), "{}", html0);

        // 2. Multi-arg event `(id, name) => Workspace.focus(id, name)` unpacks both args!
        let btn_id = find_tag_id(&vm.rendered, "Button").unwrap();
        vm.dispatch(InputEvent::UserEvent {
            node_id: btn_id,
            event: "click".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("Focused:f-42:worker-1"));

        // 3. Narrow callback capture: 60Hz CPU stream ticks in Main MUST SKIP Sidebar
        //    even though Sidebar has an `onPick` callback passed from Main!
        let demand_id = match &batch.demands[0] {
            DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
            _ => panic!("expected cpu subscribe"),
        };
        let skipped_before = vm.stats.skipped_component_renders;
        vm.dispatch(InputEvent::DataResult {
            demand_id: demand_id.clone(),
            ok: true,
            value: Value::Float(42.5),
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("CPU:42.5"));
        assert_eq!(vm.stats.skipped_component_renders, skipped_before + 1);

        vm.dispatch(InputEvent::DataResult {
            demand_id,
            ok: true,
            value: Value::Float(67.0),
        });
        assert_eq!(vm.stats.skipped_component_renders, skipped_before + 2);

        // 4. C FFI: `yuai_vm_init_with_target` + `yuai_vm_tree_json` + `yuai_vm_set_target` + `yuai_vm_stats_json`
        let bundle_bytes = bundle.to_bytes().unwrap();
        let route_c = std::ffi::CString::new(r#"{"path":"/","params":{}}"#).unwrap();
        let dark_c = std::ffi::CString::new(
            r#"{"port":"garnet","form":"desktop","scheme":"dark","width":1460,"capabilities":["hover","pointer","gpu"]}"#,
        )
        .unwrap();
        let mut init_batch_ptr: *mut std::os::raw::c_char = std::ptr::null_mut();
        let handle = crate::ffi::yuai_vm_init_with_target(
            bundle_bytes.as_ptr(),
            bundle_bytes.len(),
            route_c.as_ptr(),
            dark_c.as_ptr(),
            &mut init_batch_ptr,
        );
        assert!(!handle.is_null());
        if !init_batch_ptr.is_null() {
            crate::ffi::yuai_string_free(init_batch_ptr);
        }

        let tree_ptr = crate::ffi::yuai_vm_tree_json(handle);
        let tree_str = unsafe { std::ffi::CStr::from_ptr(tree_ptr) }.to_str().unwrap().to_string();
        crate::ffi::yuai_string_free(tree_ptr);
        let tree_json: serde_json::Value = serde_json::from_str(&tree_str).unwrap();
        // Dark theme resolved `$surface` to `#0b1120` in both `theme` and shared `styles` + `style_states` + `active_listeners`!
        assert_eq!(tree_json["theme"]["surface"], "#0b1120");
        assert_eq!(tree_json["styles"]["y-shared-flexCard"]["background"], "#0b1120");
        assert_eq!(
            tree_json["style_states"]["y-shared-flexCard"]["hover"]["border"],
            "1px solid #0ea5e9"
        );
        assert_eq!(tree_json["active_listeners"].as_array().unwrap().len(), 1);
        assert_eq!(tree_json["target"]["port"], "garnet");

        // Switch target to light scheme via `yuai_vm_set_target`
        let light_c = std::ffi::CString::new(
            r#"{"port":"garnet","form":"desktop","scheme":"light","width":1460,"capabilities":["hover","pointer","gpu"]}"#,
        )
        .unwrap();
        let set_ptr = crate::ffi::yuai_vm_set_target(handle, light_c.as_ptr());
        crate::ffi::yuai_string_free(set_ptr);
        let tree2_ptr = crate::ffi::yuai_vm_tree_json(handle);
        let tree2_str = unsafe { std::ffi::CStr::from_ptr(tree2_ptr) }.to_str().unwrap().to_string();
        crate::ffi::yuai_string_free(tree2_ptr);
        let tree2_json: serde_json::Value = serde_json::from_str(&tree2_str).unwrap();
        assert_eq!(tree2_json["theme"]["surface"], "#ffffff");

        let stats_ptr = crate::ffi::yuai_vm_stats_json(handle);
        let stats_str = unsafe { std::ffi::CStr::from_ptr(stats_ptr) }.to_str().unwrap().to_string();
        crate::ffi::yuai_string_free(stats_ptr);
        assert!(stats_str.contains("executed_component_renders"), "{}", stats_str);

        crate::ffi::yuai_vm_free(handle);
    }

    #[test]
    fn stable_keyed_node_ids_and_insert_move_patches() {
        let src = r#"
use generic.*
source Rows {
  query list() : List(Any)
}

component Main {
  fun render {
    <List>
      {when Rows.list() {
        Ready(items) =>
          {for item of items key item.id {
            <Item>{item.label}</Item>
          }}
      }}
    </List>
  }
}
"#;
        let bundle = compile(src).expect("compile keyed list");
        let (mut vm, batch) = Vm::init(bundle, Route::default());
        let did = match &batch.demands[0] {
            DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
            _ => panic!("expected subscribe"),
        };

        vm.dispatch(InputEvent::DataResult {
            demand_id: did.clone(),
            ok: true,
            value: Value::from_json(&serde_json::json!([
                { "id": "a", "label": "Alpha" },
                { "id": "b", "label": "Beta" }
            ])),
        });
        let ids_initial = find_all_tag_ids(&vm.rendered, "Item");
        assert_eq!(ids_initial.len(), 2);
        let (id_a, id_b) = (ids_initial[0], ids_initial[1]);

        // Prepend "c" and swap "b" before "a" -> existing IDs stay identical, emits InsertChild + MoveChild!
        let b2 = vm.dispatch(InputEvent::DataResult {
            demand_id: did,
            ok: true,
            value: Value::from_json(&serde_json::json!([
                { "id": "c", "label": "Gamma" },
                { "id": "b", "label": "Beta" },
                { "id": "a", "label": "Alpha" }
            ])),
        });
        let ids_after = find_all_tag_ids(&vm.rendered, "Item");
        assert_eq!(ids_after[1], id_b);
        assert_eq!(ids_after[2], id_a);
        assert!(b2.patches.iter().any(|p| matches!(p, Patch::InsertChild { index: 0, .. })));
        assert!(b2.patches.iter().any(|p| matches!(p, Patch::MoveChild { node_id, .. } if *node_id == id_b)));
    }

    #[test]
    fn external_port_manifests_and_yuai_toml_discovery() {
        let tmp = std::env::temp_dir().join(format!(
            "yuai-port-manifest-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::create_dir_all(tmp.join("ports")).unwrap();

        // 1. Write an external `.port.json` manifest (matching `PortDef` schema)
        let manifest_path = tmp.join("ports/garnet.port.json");
        std::fs::write(
            &manifest_path,
            r#"{
  "name": "garnet",
  "form": "desktop",
  "styles": ["padding", "color", "gpu-blur"],
  "widgets": ["LineChart"],
  "events": ["click", "hover"]
}"#,
        )
        .unwrap();

        // 2. Write `yuai.toml` referencing the port manifest and default targets
        std::fs::write(
            tmp.join("yuai.toml"),
            r#"
targets = ["garnet"]
ports = ["ports/garnet.port.json"]
"#,
        )
        .unwrap();

        // 3. Write a `.yuai` file that uses `LineChart` and `gpu-blur` WITHOUT an inline `port garnet`
        let view_path = tmp.join("src/App.yuai");
        std::fs::write(
            &view_path,
            r#"
use generic.*
widget LineChart {
  property data : Any
}

component Main {
  style card {
    padding: 8px;
    gpu-blur: 12px;
  }
  fun render {
    <Column::card>
      <LineChart data={[]} />
    </Column>
  }
}
"#,
        )
        .unwrap();

        // Discovery from nested `src/App.yuai` finds `../yuai.toml` and loads `garnet.port.json`
        let cfg = ports::discover_project_config(&view_path);
        assert_eq!(cfg.targets, vec!["garnet".to_string()]);
        assert_eq!(cfg.ports.len(), 1);
        assert_eq!(cfg.ports[0].name, "garnet");

        let loaded = ports::load_port_manifests(&[manifest_path.clone()]).expect("load manifest");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "garnet");

        // Checking against `garnet` using discovered manifests succeeds with zero diagnostics
        let diags_ok = ports::check_file_with_ports(&view_path, &cfg.targets, &loaded)
            .expect("check_file_with_ports");
        assert!(diags_ok.is_empty(), "unexpected diags: {:?}", diags_ok);

        // Checking against `web` flags `gpu-blur` (not provided by web)
        let diags_web = ports::check_file_with_ports(&view_path, &["web".into()], &loaded)
            .expect("check_file_with_ports web");
        assert!(!diags_web.is_empty(), "expected web diagnostic for gpu-blur");

        // Checking a compiled `.ybc` bundle with external manifests also passes on `garnet`
        let bundle = compile_file(&view_path).expect("compile_file");
        let bundle_diags = ports::check_bundle_against_port_with_extras(
            &bundle,
            "garnet",
            &loaded,
        )
        .expect("check bundle");
        assert!(bundle_diags.is_empty(), "unexpected bundle diags: {:?}", bundle_diags);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn target_provided_components_auto_module_wrap_use_slots_typecheck_and_port_gating() {
        let gtk4_manifest = ports::port_def_from_json(
            r#"{
  "name": "gtk4",
  "form": "desktop",
  "styles": ["padding", "color"],
  "events": ["click"],
  "components": [
    {
      "name": "HeaderBar",
      "doc": "GTK4 client-side decorated header bar",
      "properties": [
        { "name": "title", "ty": "String", "required": true },
        { "name": "showControls", "ty": "Bool", "default": true }
      ],
      "events": [
        { "name": "close", "params": [] }
      ],
      "slots": {
        "default": false,
        "named": ["start", "end"]
      }
    }
  ]
}"#,
        )
        .expect("parse gtk4 port manifest");

        let android_manifest = ports::port_def_from_json(
            r#"{
  "name": "android",
  "form": "mobile",
  "styles": ["padding", "color"],
  "events": ["click"],
  "components": [
    {
      "name": "TopAppBar",
      "properties": [
        { "name": "title", "ty": "String", "required": true }
      ],
      "events": [
        { "name": "navClick", "params": [] }
      ],
      "slots": {
        "default": false,
        "named": ["actions"]
      }
    },
    {
      "name": "BottomSheet",
      "properties": [
        { "name": "dismissible", "ty": "Bool", "default": true }
      ],
      "events": [
        { "name": "dismiss", "params": [] }
      ],
      "slots": {
        "default": true,
        "named": []
      }
    }
  ]
}"#,
        )
        .expect("parse android port manifest");

        let extra_ports = vec![gtk4_manifest, android_manifest];

        // 1. Fully-qualified `<gtk4::HeaderBar>` + `use android::{TopAppBar as MobileBar, BottomSheet}`
        //    wrapped cleanly inside `when target` guards!
        let valid_src = r##"
use generic.*
use android::{TopAppBar as MobileBar, BottomSheet}

component Main {
  signal closed : Bool = false
  signal sheetOpen : Bool = true

  fun render {
    <Column>
      {when target {
        port(gtk4) =>
          <gtk4::HeaderBar title="Prismatic" onClose={closed = true}>
            <Slot name="end">
              <Button onClick={closed = true}>"Quit"</Button>
            </Slot>
          </gtk4::HeaderBar>
        port(android) =>
          <Column>
            <MobileBar title="Prismatic" onNavClick={sheetOpen = true} />
            {if sheetOpen {
              <BottomSheet onDismiss={sheetOpen = false}>
                <Text>"Sheet Body"</Text>
              </BottomSheet>
            }}
          </Column>
        _ =>
          <Heading>"Prismatic"</Heading>
      }}
      <Text>"Closed:#{closed} Sheet:#{sheetOpen}"</Text>
    </Column>
  }
}
"##;

        // Multi-target port check (`web,gtk4,android`) passes with ZERO diagnostics because every target component is guarded!
        let diags = ports::check_source_with_ports(
            valid_src,
            &["web".into(), "gtk4".into(), "android".into()],
            &extra_ports,
        )
        .expect("check_source_with_ports");
        assert!(diags.is_empty(), "unexpected diags: {:?}", diags);

        // Render on GTK4 target -> emits clean `<HeaderBar>` tag, default `showControls=true`, named `<Slot name="end">`, and fires `onClose`!
        let bundle = compile_with_ports(valid_src, &extra_ports).expect("compile_with_ports");
        let gtk4_target = Target {
            port: "gtk4".into(),
            form: "desktop".into(),
            scheme: "dark".into(),
            width: 1280,
            capabilities: vec!["hover".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        };
        let (mut vm, _) = Vm::init_with_target(bundle.clone(), Route::default(), gtk4_target);
        let html_gtk = html::render_nodes_html(&vm.rendered);
        assert!(html_gtk.contains("<HeaderBar"), "{}", html_gtk);
        assert!(html_gtk.contains("title=\"Prismatic\""), "{}", html_gtk);
        assert!(html_gtk.contains("showControls=\"true\""), "{}", html_gtk);
        assert!(html_gtk.contains("<Slot"), "{}", html_gtk);
        assert!(html_gtk.contains("name=\"end\""), "{}", html_gtk);
        assert!(html_gtk.contains("Quit"), "{}", html_gtk);

        let hb_id = find_tag_id(&vm.rendered, "HeaderBar").expect("HeaderBar node");
        vm.dispatch(InputEvent::UserEvent {
            node_id: hb_id,
            event: "close".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm.rendered).contains("Closed:true"));

        // Render on Android target -> `use android::{TopAppBar as MobileBar, BottomSheet}` renders cleanly!
        let android_target = Target {
            port: "android".into(),
            form: "mobile".into(),
            scheme: "light".into(),
            width: 412,
            capabilities: vec!["touch".into()],
            packs: Vec::new(),
            version: None,
            pack_versions: BTreeMap::new(),
        };
        let (mut vm_a, _) = Vm::init_with_target(bundle, Route::default(), android_target);
        let html_a = html::render_nodes_html(&vm_a.rendered);
        assert!(html_a.contains("<TopAppBar"), "{}", html_a);
        assert!(html_a.contains("<BottomSheet"), "{}", html_a);
        assert!(html_a.contains("Sheet Body"), "{}", html_a);
        let sheet_id = find_tag_id(&vm_a.rendered, "BottomSheet").expect("BottomSheet node");
        vm_a.dispatch(InputEvent::UserEvent {
            node_id: sheet_id,
            event: "dismiss".into(),
            payload: Value::Null,
        });
        assert!(html::render_nodes_html(&vm_a.rendered).contains("Sheet:false"));

        // 2. Unguarded target component triggers E0104 when checking against web + gtk4!
        let unguarded = r#"
use gtk4::HeaderBar
component Main {
  fun render { <HeaderBar title="Oops" /> }
}
"#;
        let ung_diags = ports::check_source_with_ports(
            unguarded,
            &["web".into(), "gtk4".into()],
            &extra_ports,
        )
        .expect("check unguarded");
        assert_eq!(ung_diags.len(), 1);
        assert_eq!(ung_diags[0].code, "E0104");
        assert_eq!(ung_diags[0].missing_on, vec!["web".to_string()]);
        assert_eq!(ung_diags[0].supported_on, vec!["gtk4".to_string()]);

        // 3. Compile-time errors: unknown prop, unknown slot, disallowed default children, unknown event!
        let bad_slot = r#"
use generic.*
use gtk4::HeaderBar
component Main {
  fun render {
    <HeaderBar title="Hi">
      <Slot name="footer"><Text>"Nope"</Text></Slot>
    </HeaderBar>
  }
}
"#;
        let err_slot = compile_with_ports(bad_slot, &extra_ports).unwrap_err();
        assert!(err_slot.message.contains("has no slot named `footer`"), "{}", err_slot.message);

        let bad_default_child = r#"
use generic.*
use gtk4::HeaderBar
component Main {
  fun render {
    <HeaderBar title="Hi"><Text>"Not allowed in default slot"</Text></HeaderBar>
  }
}
"#;
        let err_def = compile_with_ports(bad_default_child, &extra_ports).unwrap_err();
        assert!(err_def.message.contains("does not accept default children"), "{}", err_def.message);

        let bad_event = r#"
use gtk4::HeaderBar
component Main {
  fun render { <HeaderBar title="Hi" onExplode={}>"x"</HeaderBar> }
}
"#;
        let err_ev = compile_with_ports(bad_event, &extra_ports).unwrap_err();
        assert!(err_ev.message.contains("has no event `onexplode`"), "{}", err_ev.message);

        // 4. Inline `port gtk4 { provides component ... }` works with `use gtk4::HeaderBar` without `.port.json`!
        let inline_port_src = r#"
use generic.*
port custom {
  form: desktop
  provides component Ribbon {
    property label : String
    event tap()
    slot trailing
  }
}
use custom::Ribbon
component Main {
  fun render {
    <Ribbon label="Inline">
      <Slot name="trailing"><Text>"OK"</Text></Slot>
    </Ribbon>
  }
}
"#;
        let inline_bundle = compile(inline_port_src).expect("compile inline provides component");
        let (vm_in, _) = Vm::init(inline_bundle, Route::default());
        assert!(html::render_nodes_html(&vm_in.rendered).contains("<Ribbon"));
    }

    #[test]
    fn universal_direct_binding_manifests_packs_style_schemas_yuai_protocol_and_pruning() {
        let web_manifest_src = r#"
port web {
  form: desktop
  capabilities: [hover, pointer, rich_layout, css_custom_properties]
  protocols: [a11y, tooltip, focus, shortcuts]

  global property id: String = null
  global property class: String = null
  global event click()

  style_type Length = dimension(px, rem, em, %, vw, vh)
  style_type BorderStyle = solid | dashed | dotted | double | none

  style_group box_model {
    padding: Length;
    width: Length;
    height: Length;
    border-style: BorderStyle;
    opacity: number(0..1);
    color: color;
  }

  provides component div {
    styles: [box_model]
    slot default
  }

  provides component img {
    styles: [box_model]
    style object-fit: fill | contain | cover | none | scale-down;
    property src: String
    property alt: String = ""
    slot none
  }

  provides component dialog {
    styles: [box_model]
    property open: Bool = false
    event close()
    slot default
  }
}

module generic {
  component Image {
    property src: String
    property alt: String = ""
    fun render {
      <web::img src={src} alt={alt} />
    }
  }
}
"#;

        let gtk4_manifest_src = r#"
port gtk4 {
  form: desktop
  capabilities: [hover, pointer, rich_layout]
  protocols: [a11y, tooltip, focus, shortcuts]

  style_type Px = dimension(px)

  style_group widget {
    padding: Px;
    opacity: number(0..1);
    border-style: solid | dashed;
  }

  provides component Box {
    styles: [widget]
    property orientation: String = "vertical"
    slot default
  }

  provides component Picture {
    styles: [widget]
    property file: String
    property alternative-text: String = ""
    slot none
  }
}

module generic {
  component Image {
    property src: String
    property alt: String = ""
    fun render {
      <gtk4::Picture file={src} alternative-text={alt} />
    }
  }
}
"#;

        let adwaita_pack_src = r#"
pack adwaita for gtk4 {
  capabilities: [adaptive_chrome]
  provides component HeaderBar {
    styles: [widget]
    property title: String = ""
    slot start
    slot end
  }
}
"#;

        // 1. Single-file `.port.yuai` & `.pack.yuai` compile + lossless JSON & postcard round-trip
        let web_bundle = compile(web_manifest_src).expect("compile web.port.yuai");
        let web_json = web_bundle.to_json_pretty().expect("to_json_pretty");
        let web_from_json = Bundle::from_json(&web_json).expect("Bundle::from_json");
        assert_eq!(web_from_json.ports.len(), 1);
        assert_eq!(web_from_json.ports[0].name, "web");
        assert_eq!(web_from_json.components.len(), 1);
        assert_eq!(web_from_json.components[0].name, "generic::Image");

        // Postcard .ybc round-trip with StyleValueSchema
        let web_bytes = web_bundle.to_bytes().expect("to_bytes");
        let web_from_ybc = Bundle::from_bytes(&web_bytes).expect("from_bytes");
        assert_eq!(web_from_ybc.ports[0].style_types, web_bundle.ports[0].style_types);
        assert_eq!(web_from_ybc.ports[0].style_groups, web_bundle.ports[0].style_groups);

        // Loader accepts full Bundle JSON seamlessly
        let loaded_web = ports::load_manifest_from_json(&web_json).expect("load_manifest_from_json");
        assert_eq!(loaded_web.ports.len(), 1);
        assert!(loaded_web.bundle.is_some());

        let gtk4_bundle = compile(gtk4_manifest_src).expect("compile gtk4.port.yuai");
        let adwaita_bundle = compile_with_ports(adwaita_pack_src, &gtk4_bundle.ports)
            .expect("compile adwaita.pack.yuai");
        assert!(adwaita_bundle.ports[0].is_pack());
        assert!(adwaita_bundle.ports[0].is_compatible_with("gtk4"));
        assert!(!adwaita_bundle.ports[0].is_compatible_with("web"));

        // 2. Lowercase direct native components (`<web::img::cover />`, `<web::div::card>`, `use web::{img, dialog}`),
        //    boolean shorthand attrs (`<dialog open>`), and `yuai:*` protocol lowering in SSR HTML!
        let web_app_src = r#"
use web::{img, dialog}

component Main {
  style cover {
    object-fit: cover;
    padding: 8px 16px;
    opacity: 0.9;
  }
  style card {
    padding: 1rem;
    border-style: dotted;
  }
  fun render {
    <web::div::card id="hero-box" yuai:role="region" yuai:label="Hero section" yuai:test-id="hero">
      <img::cover src="/banner.png" alt="Banner" yuai:tooltip="Main banner" />
      <dialog open yuai:focus-trap={true}>"Notice"</dialog>
    </web::div>
  }
}
"#;
        let web_app = compile_with_ports(web_app_src, &web_bundle.ports).expect("compile web app");
        let diags = ports::check_source_with_ports(
            web_app_src,
            &["web".into()],
            &web_bundle.ports,
        )
        .expect("check web app");
        assert!(diags.is_empty(), "expected 0 diags on valid web app, got {:?}", diags);

        let (vm, _) = Vm::init(web_app, Route::default());
        let html_out = html::render_nodes_html(&vm.rendered);
        assert!(html_out.contains("<div"), "{}", html_out);
        assert!(html_out.contains("id=\"hero-box\""), "{}", html_out);
        assert!(html_out.contains("role=\"region\""), "{}", html_out);
        assert!(html_out.contains("aria-label=\"Hero section\""), "{}", html_out);
        assert!(html_out.contains("data-testid=\"hero\""), "{}", html_out);
        assert!(html_out.contains("<img"), "{}", html_out);
        assert!(html_out.contains("src=\"/banner.png\""), "{}", html_out);
        assert!(html_out.contains("title=\"Main banner\""), "{}", html_out);
        // Null optional global props like `class` must NOT leak empty attributes!
        assert!(!html_out.contains("id=\"\""), "{}", html_out);
        assert!(html_out.contains("<dialog"), "{}", html_out);
        assert!(html_out.contains("open"), "{}", html_out);
        assert!(html_out.contains("data-yuai-focus-trap=\"true\""), "{}", html_out);

        // 3. Unknown `yuai:*` attribute is rejected at compile time
        let bad_proto_src = r#"
component Main {
  fun render {
    <web::div yuai:bogus="nope">"hi"</web::div>
  }
}
"#;
        let err = compile_with_ports(bad_proto_src, &web_bundle.ports)
            .expect_err("unknown yuai:* attr should fail");
        assert!(err.message.contains("yuai:bogus"), "{}", err.message);

        // 4. Per-component style check (`E0105`): `object-fit` is valid on `web::img` but NOT `web::div`!
        let bad_comp_style_src = r#"
component Main {
  style bad {
    object-fit: cover;
  }
  fun render {
    <web::div::bad>"hi"</web::div>
  }
}
"#;
        let d_e0105 = ports::check_source_with_ports(
            bad_comp_style_src,
            &["web".into()],
            &web_bundle.ports,
        )
        .expect("check E0105");
        assert!(
            d_e0105.iter().any(|d| d.code == "E0105" && d.prop_name == "object-fit"),
            "expected E0105 for object-fit on web::div, got {:?}",
            d_e0105
        );

        // 5. Style value schema checks (`E0106`):
        //    - `border-style: dotted` invalid on gtk4 (only `solid | dashed`)
        //    - `opacity: 1.5` exceeds `number(0..1)`
        //    - `padding: 2rem` invalid unit on gtk4 (`dimension(px)`)
        let bad_val_src = r#"
component Main {
  style bad_gtk {
    border-style: dotted;
    opacity: 1.5;
    padding: 2rem;
  }
  fun render {
    <gtk4::Box::bad_gtk>"hi"</gtk4::Box>
  }
}
"#;
        let d_e0106 = ports::check_source_with_ports(
            bad_val_src,
            &["gtk4".into()],
            &gtk4_bundle.ports,
        )
        .expect("check E0106");
        assert!(
            d_e0106.iter().any(|d| d.code == "E0106" && d.prop_name == "border-style"),
            "expected E0106 for border-style: dotted on gtk4, got {:?}",
            d_e0106
        );
        assert!(
            d_e0106.iter().any(|d| d.code == "E0106" && d.prop_name == "opacity"),
            "expected E0106 for opacity: 1.5, got {:?}",
            d_e0106
        );
        assert!(
            d_e0106.iter().any(|d| d.code == "E0106" && d.prop_name == "padding"),
            "expected E0106 for padding: 2rem on gtk4, got {:?}",
            d_e0106
        );

        // 6. Multi-pack target composition via `yuai.toml` `[targets.<name>]` + `pack(adwaita)` + incompatibility rejection
        let tmp_dir = std::env::temp_dir().join(format!(
            "yuai_multipack_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(tmp_dir.join("web.port.yuai"), web_manifest_src).unwrap();
        std::fs::write(tmp_dir.join("gtk4.port.yuai"), gtk4_manifest_src).unwrap();
        std::fs::write(tmp_dir.join("adwaita.pack.yuai"), adwaita_pack_src).unwrap();

        let good_toml = r#"
[targets.web]
base = "web.port.yuai"

[targets.linux]
base = "gtk4.port.yuai"
packs = ["adwaita.pack.yuai"]

[targets.bare_gtk]
base = "gtk4.port.yuai"
"#;
        let cfg = ports::ProjectConfig::from_toml(good_toml, &tmp_dir).expect("parse good yuai.toml");
        assert_eq!(cfg.composed_targets.len(), 3);

        // Incompatible pack attachment must fail crisply
        let bad_toml = r#"
[targets.broken]
base = "web.port.yuai"
packs = ["adwaita.pack.yuai"]
"#;
        let bad_cfg_err = ports::ProjectConfig::from_toml(bad_toml, &tmp_dir)
            .expect_err("incompatible pack should fail");
        assert!(bad_cfg_err.contains("adwaita") && bad_cfg_err.contains("web"), "{}", bad_cfg_err);

        // Guarded `pack(adwaita)` passes across `[linux, bare_gtk, web]` AND auto-merges `generic::Image`!
        let multi_app_src = r#"
use generic.Column
use generic::Image

component Main {
  fun render {
    <Column>
      {when target {
        pack(adwaita) => <adwaita::HeaderBar title="GNOME" />
        port(gtk4) => <gtk4::Box>"Plain GTK4"</gtk4::Box>
        _ => <web::div>"Web"</web::div>
      }}
      <Image src="/logo.png" alt="Logo" />
    </Column>
  }
}
"#;
        let diags_multi = ports::check_source_with_config(
            multi_app_src,
            &["web".into(), "linux".into(), "bare_gtk".into()],
            &cfg.ports,
            &cfg.manifest_bundles,
            Some(&cfg),
        )
        .expect("check multi-pack + generic::Image");
        assert!(diags_multi.is_empty(), "expected 0 diags, got {:?}", diags_multi);

        // Unguarded `<adwaita::HeaderBar />` fails with E0104 on `bare_gtk` (even though base is gtk4!)
        let unguarded_pack_src = r#"
component Main {
  fun render {
    <adwaita::HeaderBar title="Oops" />
  }
}
"#;
        let d_pack = ports::check_source_with_config(
            unguarded_pack_src,
            &["linux".into(), "bare_gtk".into()],
            &cfg.ports,
            &cfg.manifest_bundles,
            Some(&cfg),
        )
        .expect("check unguarded pack");
        assert!(
            d_pack.iter().any(|d| d.code == "E0104" && d.prop_name == "adwaita::HeaderBar"),
            "expected E0104 for unguarded adwaita::HeaderBar on bare_gtk, got {:?}",
            d_pack
        );

        // Render merged `generic::Image` on `web` vs `gtk4` targets!
        let merged_bundle = compiler::compile_with_options(
            multi_app_src,
            &cfg.ports,
            &cfg.manifest_bundles,
            None,
        )
        .expect("compile merged generic::Image");
        let (vm_web, _) = Vm::init_with_target(merged_bundle.clone(), Route::default(), Target::web_desktop());
        let html_w = html::render_nodes_html(&vm_web.rendered);
        assert!(html_w.contains("<img") && html_w.contains("src=\"/logo.png\""), "{}", html_w);

        let gtk_with_adw = Target {
            port: "gtk4".into(),
            form: "desktop".into(),
            scheme: "dark".into(),
            width: 1280,
            capabilities: vec!["hover".into()],
            packs: vec!["adwaita".into()],
            version: None,
            pack_versions: BTreeMap::new(),
        };
        let (vm_gtk, _) = Vm::init_with_target(merged_bundle, Route::default(), gtk_with_adw);
        let html_g = html::render_nodes_html(&vm_gtk.rendered);
        assert!(html_g.contains("<HeaderBar") && html_g.contains("title=\"GNOME\""), "{}", html_g);
        assert!(html_g.contains("<Picture") && html_g.contains("file=\"/logo.png\""), "{}", html_g);

        // 7. Inactive-target `when target` pruning: compile/check for `web`-only WITHOUT loading `gtk4` manifest!
        let prune_src = r#"
component Main {
  fun render {
    {when target {
      port(web) => <web::img src="/a.png" alt="A" />
      port(gtk4) => <gtk4::NonExistentUnloadedWidget foo="bar" />
    }}
  }
}
"#;
        let pruned_diags = ports::check_source_with_ports(
            prune_src,
            &["web".into()],
            &web_bundle.ports,
        )
        .expect("inactive gtk4 arm should be pruned without loading gtk4 manifest");
        assert!(pruned_diags.is_empty(), "got {:?}", pruned_diags);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn signal_first_bound_commands_module_signals_target_signals_and_is_variant() {
        let src = r##"
use generic.*
enum Severity { Info, Warning, Critical }

source Todos {
  query list() : List(Map)
  command toggle(id: Int) : Result(String, Any)
  command refresh() : Result(String, Any)
}

module Counter {
  signal count = 0
  signal label => "Count: #{count}"
  fun bump(delta: Int) {
    count = count + delta
  }
}

component TodoRow {
  property id: Int = 0
  property title: String = ""
  signal toggle = Todos.toggle

  fun render {
    <Button onClick={toggle(id: id)} disabled={toggle is Running}>
      {when toggle {
        Idle => "#{title}:idle"
        Running => "#{title}:saving"
        Succeeded(msg) => "#{title}:saved:#{msg}"
        Failed(err) => "#{title}:err:#{err}"
      }}
    </Button>
  }
}

component App {
  signal items => Todos.list()
  signal refresh = Todos.refresh
  signal sev: Severity = Critical
  signal compact => Target.form == "mobile" || Target.width < 640
  signal hoverable => Target.supports("hover")
  signal layoutMode => compact ? "compact" : "wide"
  signal hoverMode => hoverable ? "hover" : "touch"
  signal layoutLabel => "layout:#{layoutMode}:#{Target.port}:#{Target.scheme}:#{hoverMode}"
  signal sevMode => sev is Critical ? "crit" : "ok"
  signal sevLabel => "sev:#{sevMode}"
  signal qMode => items is Pending ? "pending" : items is Ready ? "ready" : "other"
  signal qLabel => "q:#{qMode}"

  fun render {
    <Column>
      <Text>{layoutLabel}</Text>
      <Text>{sevLabel}</Text>
      <Text>{Counter.label}</Text>
      <Button onClick={Counter.bump(2)}>"bump"</Button>
      <Button onClick={refresh()}>{if refresh is Running { "refreshing" } else { "refresh" }}</Button>
      <Text>{qLabel}</Text>
      {when items {
        Pending => <Text>"loading-items"</Text>
        Ready(rows) => {
          for row of rows key row.id {
            <TodoRow id={row.id} title={row.title} />
          }
        }
        Failed(e) => <Text>"failed:#{e}"</Text>
      }}
    </Column>
  }
}
"##;

        let bundle = compile(src).expect("compile signal-first app");
        assert_eq!(bundle.version, ir::BUNDLE_VERSION);

        // Start on desktop web target (width 1200, hover supported)
        let (mut vm, b0) = Vm::init(bundle.clone(), Route::default());
        let h0 = html::render_nodes_html(&vm.rendered);
        assert!(h0.contains("layout:wide:web:light:hover"), "got: {h0}");
        assert!(h0.contains("sev:crit"), "got: {h0}");
        assert!(h0.contains("Count: 0"), "got: {h0}");
        assert!(h0.contains("q:pending"), "got: {h0}");
        assert!(h0.contains("loading-items"), "got: {h0}");

        // 1. Module signals & actions (folded store)
        let btns = find_all_tag_ids(&vm.rendered, "Button");
        assert_eq!(btns.len(), 2);
        let _ = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[0],
            event: "click".into(),
            payload: Value::Null,
        });
        let h1 = html::render_nodes_html(&vm.rendered);
        assert!(h1.contains("Count: 2"), "got: {h1}");

        // 2. Zero-arg bound command `refresh()` + `refresh is Running`
        let b_ref = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(b_ref.commands.len(), 1);
        assert_eq!(b_ref.commands[0].source, "Todos");
        assert_eq!(b_ref.commands[0].command, "refresh");
        let h_ref = html::render_nodes_html(&vm.rendered);
        assert!(h_ref.contains("refreshing"), "got: {h_ref}");
        let _ = vm.dispatch(InputEvent::CommandResult {
            command_id: b_ref.commands[0].command_id,
            ok: true,
            value: Value::String("ok".into()),
        });
        let h_ref_done = html::render_nodes_html(&vm.rendered);
        assert!(h_ref_done.contains(">refresh<"), "got: {h_ref_done}");

        // 3. Target as host signal reacts to TargetChanged
        let _ = vm.dispatch(InputEvent::TargetChanged {
            target: Target::ios(),
        });
        let h_ios = html::render_nodes_html(&vm.rendered);
        assert!(h_ios.contains("layout:compact:ios:light:touch"), "got: {h_ios}");

        // 4. Deliver query data -> `items is Ready` + two independent TodoRow instances
        let demand_id = b0
            .demands
            .iter()
            .find_map(|d| match d {
                DemandOp::Subscribe { demand_id, .. } => Some(demand_id.clone()),
                _ => None,
            })
            .expect("Todos.list subscription");
        let mut row1 = BTreeMap::new();
        row1.insert("id".into(), Value::Int(1));
        row1.insert("title".into(), Value::String("Alpha".into()));
        let mut row2 = BTreeMap::new();
        row2.insert("id".into(), Value::Int(2));
        row2.insert("title".into(), Value::String("Beta".into()));
        let _ = vm.dispatch(InputEvent::DataResult {
            demand_id,
            ok: true,
            value: Value::List(vec![Value::Map(row1), Value::Map(row2)]),
        });
        let h_rows = html::render_nodes_html(&vm.rendered);
        assert!(h_rows.contains("q:ready"), "got: {h_rows}");
        assert!(h_rows.contains("Alpha:idle"), "got: {h_rows}");
        assert!(h_rows.contains("Beta:idle"), "got: {h_rows}");

        // 5. Click row 1's bound command: row 1 becomes Running while row 2 stays Idle!
        let all_btns = find_all_tag_ids(&vm.rendered, "Button");
        assert_eq!(all_btns.len(), 4); // bump, refresh, Alpha, Beta
        let b_row1 = vm.dispatch(InputEvent::UserEvent {
            node_id: all_btns[2],
            event: "click".into(),
            payload: Value::Null,
        });
        assert_eq!(b_row1.commands.len(), 1);
        assert_eq!(b_row1.commands[0].source, "Todos");
        assert_eq!(b_row1.commands[0].command, "toggle");
        assert_eq!(b_row1.commands[0].args.get("id"), Some(&Value::Int(1)));

        let h_r1_running = html::render_nodes_html(&vm.rendered);
        assert!(h_r1_running.contains("Alpha:saving"), "got: {h_r1_running}");
        assert!(h_r1_running.contains("Beta:idle"), "got: {h_r1_running}");

        // Complete row 1's command -> Succeeded
        let _ = vm.dispatch(InputEvent::CommandResult {
            command_id: b_row1.commands[0].command_id,
            ok: true,
            value: Value::String("done".into()),
        });
        let h_r1_done = html::render_nodes_html(&vm.rendered);
        assert!(h_r1_done.contains("Alpha:saved:done"), "got: {h_r1_done}");
        assert!(h_r1_done.contains("Beta:idle"), "got: {h_r1_done}");

        // 6. Compile-time check: invoking bound command during render is rejected
        let bad_render_call = r#"
use generic.*
source Todos { command toggle(id: Int) : Result(String, Any) }
component Bad {
  signal toggle = Todos.toggle
  fun render {
    <Text>{toggle(id: 1)}</Text>
  }
}
"#;
        let err = compile(bad_render_call).unwrap_err();
        assert!(err.message.contains("cannot invoke bound command"), "{}", err.message);
    }

    #[test]
    fn streamlined_type_unions_target_expr_predicates_render_block_interp_elseif_and_utf8() {
        let src = r##"
use generic.*
target compact = Target.form == "mobile" || Target.width < 640

type Item {
  id: ID
  label: String
}

type LoadError =
  | Offline
  | Unauthorized(reason: String)
  | Http(code: Int, message: String)

fun describeErr(e: LoadError) : String {
  when e {
    Offline => "offline"
    Unauthorized(reason) => "unauth:#{reason}"
    Http(info) => "http:#{info.code}:#{info.message}"
  }
}

component Main {
  signal step = 0
  signal err: LoadError = Offline
  signal compactNow => Target.form == "mobile" || Target.width < 640

  style card {
    padding: 12px;
    when target {
      Target.scheme == "dark" => { color: #ffffff; }
    }
  }

  render {
    <Column::card>
      <Text>"Aloha — “#{compactNow ? "compact" : "wide"}” • #{describeErr(err)}"</Text>
      <Text>{if err is Http { "is-http" } else if err is Unauthorized { "is-unauth" } else { "is-offline" }}</Text>
      {if step == 0 {
        <Text>"branch:zero"</Text>
      } else if step == 1 {
        <Text>"branch:one"</Text>
      } else {
        <Text>"branch:other"</Text>
      }}
      {when err {
        Offline => <Text>"ui:offline"</Text>
        Unauthorized(r) => <Text>"ui:unauth:#{r}"</Text>
        Http(h) => <Text>"ui:http:#{h.code}:#{h.message}"</Text>
      }}
      <Button onClick={step = 1; err = Unauthorized("expired")}>"unauth"</Button>
      <Button onClick={step = 2; err = Http(code: 503, message: "busy")}>"http"</Button>
    </Column>
  }
}
"##;

        // Verify style scanner does not panic on UTF-8 punctuation (`—`, `“`, `”`, `•`)
        let style_diags = ports::check_source(src, &["web".into()]).expect("check_source utf8");
        assert!(style_diags.is_empty(), "unexpected style diags: {style_diags:?}");

        let bundle = compile(src).expect("compile streamlined language");
        assert!(bundle.schemas.iter().any(|s| s.name == "Item"));
        assert!(bundle.enums.iter().any(|e| e.name == "LoadError" && e.variants.len() == 3));

        let (mut vm, _) = Vm::init(bundle.clone(), Route::default());
        let h0 = html::render_nodes_html(&vm.rendered);
        assert!(h0.contains("Aloha — “wide” • offline"), "got: {h0}");
        assert!(h0.contains("is-offline"), "got: {h0}");
        assert!(h0.contains("branch:zero"), "got: {h0}");
        assert!(h0.contains("ui:offline"), "got: {h0}");

        let btns = find_all_tag_ids(&vm.rendered, "Button");
        assert_eq!(btns.len(), 2);

        // Click -> step = 1, err = Unauthorized("expired")
        let _ = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[0],
            event: "click".into(),
            payload: Value::Null,
        });
        let h1 = html::render_nodes_html(&vm.rendered);
        assert!(h1.contains("Aloha — “wide” • unauth:expired"), "got: {h1}");
        assert!(h1.contains("is-unauth"), "got: {h1}");
        assert!(h1.contains("branch:one"), "got: {h1}");
        assert!(h1.contains("ui:unauth:expired"), "got: {h1}");

        // Click -> step = 2, err = Http(code: 503, message: "busy")
        let _ = vm.dispatch(InputEvent::UserEvent {
            node_id: btns[1],
            event: "click".into(),
            payload: Value::Null,
        });
        let h2 = html::render_nodes_html(&vm.rendered);
        assert!(h2.contains("Aloha — “wide” • http:503:busy"), "got: {h2}");
        assert!(h2.contains("is-http"), "got: {h2}");
        assert!(h2.contains("branch:other"), "got: {h2}");
        assert!(h2.contains("ui:http:503:busy"), "got: {h2}");

        // TargetChanged -> mobile updates nested-quote interpolated string!
        let _ = vm.dispatch(InputEvent::TargetChanged {
            target: Target::ios(),
        });
        let h3 = html::render_nodes_html(&vm.rendered);
        assert!(h3.contains("Aloha — “compact” • http:503:busy"), "got: {h3}");
    }

    #[test]
    fn parameterized_style_when_target_does_not_clobber_base_var() {
        let src = r##"
use generic.*
component Main {
  signal selected = true

  style row(active: Bool) {
    background: #{active ? "#191f30" : "#12161f"};
    when target {
      Target.scheme == "light" => {
        background: #{active ? "#eef2ff" : "#ffffff"};
      }
    }
  }

  render {
    <Row::row(selected)><Text>"ENG-101"</Text></Row>
  }
}
"##;
        let bundle = compile(src).expect("compile");
        let css = html::compile_css(&bundle);
        assert!(css.contains("background: var(--y-row--background);"), "css:\n{css}");
        assert!(css.contains("background: var(--y-row--r0--background);"), "css:\n{css}");

        let (vm, _) = Vm::init(bundle, Route { path: "/".into(), params: BTreeMap::new() });
        let html_out = html::render_nodes_html(&vm.rendered);
        assert!(html_out.contains("--y-row--background: #191f30"), "html:\n{html_out}");
        assert!(html_out.contains("--y-row--r0--background: #eef2ff"), "html:\n{html_out}");
    }

    #[test]
    fn user_component_forwards_caller_style_into_when_target_root() {
        let src = r#"
use generic.*
component Card {
  render {
    {when target {
      Target.port == "ios" => <Column><slot /></Column>
      _ => <Box><slot /></Box>
    }}
  }
}

component Main {
  style outer {
    padding: 16px;
  }
  render {
    <Card::outer><Text>"Inside"</Text></Card>
  }
}
"#;
        let bundle = compile(src).expect("compile");
        let (vm, _) = Vm::init(bundle, Route { path: "/".into(), params: BTreeMap::new() });
        let html_out = html::render_nodes_html(&vm.rendered);
        assert!(html_out.contains("y-Main-outer"), "forwarded style class missing:\n{html_out}");
        assert!(html_out.contains("Inside"), "slot child missing:\n{html_out}");
    }

    #[test]
    fn dot_namespace_components_and_use_group_imports() {
        let src = r#"
module ui {
  use generic.*
  component Badge {
    property label: String
    render {
      <Span>{label}</Span>
    }
  }
  component Panel {
    render {
      <Column><slot /></Column>
    }
  }
}

use ui.{Badge, Panel as Card}

component Main {
  style outer { padding: 8px; }
  render {
    <Card::outer>
      <Badge label="Direct" />
      <ui.Badge::outer label="Qualified" />
    </Card>
  }
}
"#;
        let bundle = compile(src).expect("compile dot-namespace + use group");
        let (vm, _) = Vm::init(bundle, Route { path: "/".into(), params: BTreeMap::new() });
        let html_out = html::render_nodes_html(&vm.rendered);
        assert!(html_out.contains("Direct"), "got: {html_out}");
        assert!(html_out.contains("Qualified"), "got: {html_out}");
        assert!(html_out.contains("y-Main-outer"), "got: {html_out}");

        // Also verify syntax highlighter recognizes `<ios.NavigationStack::shell>` as a tag token
        let toks = highlight::tokenize("<ios.NavigationStack::shell>", "yuai");
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0].kind, "tag");
        assert_eq!(toks[0].text, "<ios.NavigationStack::shell>");
    }

    #[test]
    fn bare_global_components_are_rejected_without_use_or_namespace() {
        let bare = r#"
component Main {
  render {
    <Column>
      <Text>"Hello"</Text>
    </Column>
  }
}
"#;
        let err = compile(bare).expect_err("bare <Column> must fail without use or namespace");
        assert!(
            err.message.contains("use generic.Column") && err.message.contains("<generic.Column>"),
            "unexpected error: {}",
            err.message
        );
    }

    #[test]
    fn target_version_availability_component_prop_event_style_and_flow_narrowing() {
        let port_src = r#"
port ios {
  form: mobile
  default_version: 16.0
  style_group surface {
    padding: any;
    @available(since: 17.0)
    container-relative-shape: any;
  }
  @available(since: 17.0)
  provides component ContentUnavailableView {
    styles: [surface]
    property title: String = ""
  }
  @available(since: 13.0, deprecated: 16.0, removed: 18.0, note: "Use NavigationStack")
  provides component NavigationView {
    styles: [surface]
  }
  provides component ScrollView {
    styles: [surface]
    @available(since: 17.0)
    property scrollTargetBehavior: String = "automatic"
    @available(since: 18.0)
    event scrollGeometryChange()
  }
}
"#;
        let port_bundle = compile(port_src).expect("compile versioned port");
        let extra_ports = port_bundle.ports;

        // 1. Unguarded iOS 17 component, prop, event, style on default floor (16.0) -> E0107
        let unguarded = r#"
use generic.Text
component Main {
  style card {
    padding: 8px;
    container-relative-shape: true;
  }
  render {
    <ios.ContentUnavailableView title="Empty" />
    <ios.ScrollView::card scrollTargetBehavior="paging" onScrollGeometryChange={}>
      <Text>"hi"</Text>
    </ios.ScrollView>
    <ios.NavigationView />
  }
}
"#;
        let diags = ports::check_source_with_ports(unguarded, &["ios".into()], &extra_ports)
            .expect("check unguarded");
        assert!(
            diags.iter().any(|d| d.code == "E0107" && d.prop_name == "ios::ContentUnavailableView"),
            "expected E0107 for ContentUnavailableView, got {:?}",
            diags
        );
        assert!(
            diags.iter().any(|d| d.code == "E0107" && d.prop_name == "scrollTargetBehavior"),
            "expected E0107 for scrollTargetBehavior, got {:?}",
            diags
        );
        assert!(
            diags.iter().any(|d| d.code == "E0107" && d.prop_name.eq_ignore_ascii_case("scrollGeometryChange")),
            "expected E0107 for scrollGeometryChange, got {:?}",
            diags
        );
        assert!(
            diags.iter().any(|d| d.code == "E0107" && d.prop_name == "container-relative-shape"),
            "expected E0107 for container-relative-shape, got {:?}",
            diags
        );
        assert!(
            diags.iter().any(|d| d.code == "W0109" && d.prop_name == "ios::NavigationView"),
            "expected W0109 deprecation for NavigationView at 16.0, got {:?}",
            diags
        );

        // 2. Bumping floor to ios>=18.0 makes iOS 17/18 APIs directly usable with zero guards,
        //    while NavigationView (removed: 18.0) becomes a hard E0108 error!
        let diags_18 = ports::check_source_with_ports(unguarded, &["ios>=18.0".into()], &extra_ports)
            .expect("check ios>=18.0");
        assert!(
            !diags_18.iter().any(|d| d.code == "E0107"),
            "expected 0 E0107 at ios>=18.0, got {:?}",
            diags_18
        );
        assert!(
            diags_18.iter().any(|d| d.code == "E0108" && d.prop_name == "ios::NavigationView"),
            "expected E0108 removed error for NavigationView at ios>=18.0, got {:?}",
            diags_18
        );

        // 3. Flow-sensitive `when target { ios >= 17.0 => ...; ios => ... }` passes cleanly at 16.0
        //    AND evaluates dynamically at runtime based on `Target.version`!
        let guarded = r#"
use generic.Text
component Main {
  style card {
    padding: 8px;
    when target {
      ios >= 17.0 => { container-relative-shape: true; }
    }
  }
  render {
    {when target {
      ios >= 17.0 => <ios.ContentUnavailableView::card title="New #{Target.version}" />
      ios => <Text>"Fallback #{Target.version}"</Text>
    }}
  }
}
"#;
        let diags_ok = ports::check_source_with_ports(guarded, &["ios".into()], &extra_ports)
            .expect("check guarded");
        assert!(diags_ok.is_empty(), "expected 0 diags, got {:?}", diags_ok);

        let bundle = compile_with_ports(guarded, &extra_ports).expect("compile guarded");
        let mut t16 = Target::ios();
        t16.version = Some("16.4".into());
        let (vm16, _) = Vm::init_with_target(
            bundle.clone(),
            Route { path: "/".into(), params: BTreeMap::new() },
            t16,
        );
        let h16 = html::render_nodes_html(&vm16.rendered);
        assert!(h16.contains("Fallback 16.4"), "expected fallback on 16.4, got: {h16}");

        let mut t17 = Target::ios();
        t17.version = Some("17.4".into());
        let (vm17, _) = Vm::init_with_target(
            bundle,
            Route { path: "/".into(), params: BTreeMap::new() },
            t17,
        );
        let h17 = html::render_nodes_html(&vm17.rendered);
        assert!(h17.contains("New 17.4"), "expected iOS 17 view on 17.4, got: {h17}");
    }

    #[test]
    fn native_build_file_version_autodetection() {
        let dir = std::env::temp_dir().join(format!(
            "yuai_ver_detect_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ios")).unwrap();
        std::fs::create_dir_all(dir.join("android")).unwrap();
        std::fs::create_dir_all(dir.join("gtk")).unwrap();
        std::fs::create_dir_all(dir.join("win")).unwrap();
        std::fs::write(
            dir.join("ios/Package.swift"),
            "let package = Package(platforms: [.iOS(.v17), .macOS(.v14)])",
        )
        .unwrap();
        std::fs::write(
            dir.join("android/build.gradle.kts"),
            "android { defaultConfig { minSdk = 26 } }",
        )
        .unwrap();
        std::fs::write(
            dir.join("gtk/Cargo.toml"),
            "[dependencies]\ngtk4 = { version = \"0.9\", features = [\"v4_10\"] }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("win/App.csproj"),
            "<Project><PropertyGroup><TargetPlatformMinVersion>10.0.19041.0</TargetPlatformMinVersion></PropertyGroup></Project>",
        )
        .unwrap();

        let detected = ports::detect_target_versions(&dir);
        assert_eq!(detected.get("ios").map(|v| v.to_string()).as_deref(), Some("17"));
        assert_eq!(detected.get("macos").map(|v| v.to_string()).as_deref(), Some("14"));
        assert_eq!(detected.get("android").map(|v| v.to_string()).as_deref(), Some("26"));
        assert_eq!(detected.get("gtk4").map(|v| v.to_string()).as_deref(), Some("4.10"));
        assert_eq!(
            detected.get("winui").map(|v| v.to_string()).as_deref(),
            Some("10.0.19041.0")
        );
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
