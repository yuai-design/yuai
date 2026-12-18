#![cfg(feature = "compiler")]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::slice;

use yuai::ffi::{
    yuai_bytes_free, yuai_compile, yuai_snapshot_sign, yuai_snapshot_verify, yuai_string_free,
    yuai_vm_dispatch, yuai_vm_free, yuai_vm_init_with_target, yuai_vm_restore, yuai_vm_snapshot,
    yuai_vm_tree_json,
};
use yuai::signing::{self, VerifyError};
use yuai::{compile, html, ports, Bundle, DemandOp, InputEvent, RenderedNode, Route, Target, Value, Vm};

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

fn find_json_tag_ids(nodes: &[serde_json::Value], target: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for n in nodes {
        if n.get("kind").and_then(|v| v.as_str()) == Some("element") {
            if n.get("tag").and_then(|v| v.as_str()) == Some(target) {
                if let Some(id) = n.get("id").and_then(|v| v.as_u64()) {
                    out.push(id as u32);
                }
            }
            if let Some(children) = n.get("children").and_then(|v| v.as_array()) {
                out.extend(find_json_tag_ids(children, target));
            }
        }
    }
    out
}

#[test]
fn c_ffi_full_lifecycle_round_trip() {
    let src = r##"
use generic.*
theme {
  accent: #2266cc;
  when target {
    Target.scheme == "dark" => { accent: #88bbff; }
  }
}

source CounterApi {
  query initial() : Int
}

component Main {
  signal count = 0
  signal remote => CounterApi.initial()

  style card {
    color: $accent;
    padding: 8px;
    when state {
      hover => { color: #ffffff; }
    }
  }

  render {
    <Column::card>
      <Text>"route:#{Route.path} port:#{Target.port} scheme:#{Target.scheme}"</Text>
      <Text>"local:#{count}"</Text>
      {when remote {
        Pending => <Text>"remote:pending"</Text>
        Ready(v) => <Text>"remote:#{v}"</Text>
        Failed(e) => <Text>"remote:err:#{e}"</Text>
      }}
      <Button onClick={count = count + 1}>"Inc"</Button>
    </Column>
  }
}
"##;

    unsafe {
        // Invalid/null compile inputs return null safely
        assert!(yuai_compile(ptr::null(), 0, ptr::null_mut()).is_null());
        let invalid_src = b"component Broken { render { <Unclosed> } }";
        let mut bad_len = 0usize;
        assert!(yuai_compile(invalid_src.as_ptr(), invalid_src.len(), &mut bad_len).is_null());

        // 1. Compile source -> .ybc bytes via C FFI
        let mut ybc_len = 0usize;
        let ybc_ptr = yuai_compile(src.as_ptr(), src.len(), &mut ybc_len);
        assert!(!ybc_ptr.is_null());
        assert!(ybc_len > 0);

        // 2. Init VM with explicit Route and Target JSON
        let route_c = CString::new(r#"{"path":"/dashboard","params":{}}"#).unwrap();
        let target_c = CString::new(
            r#"{"port":"garnet","form":"desktop","scheme":"dark","width":1440,"capabilities":["hover","gpu"],"packs":[]}"#,
        )
        .unwrap();
        let mut init_batch_ptr: *mut std::os::raw::c_char = ptr::null_mut();

        let vm = yuai_vm_init_with_target(
            ybc_ptr,
            ybc_len,
            route_c.as_ptr(),
            target_c.as_ptr(),
            &mut init_batch_ptr,
        );
        assert!(!vm.is_null());
        assert!(!init_batch_ptr.is_null());

        let init_batch_str = CStr::from_ptr(init_batch_ptr).to_str().unwrap().to_string();
        yuai_string_free(init_batch_ptr);
        let init_batch: serde_json::Value = serde_json::from_str(&init_batch_str).unwrap();
        let demand_id = init_batch["demands"][0]["demand_id"]
            .as_str()
            .expect("initial subscribe demand_id")
            .to_string();

        // 3. Inspect tree JSON (nodes, styles with resolved dark theme token, state styles, route, target)
        let tree_ptr = yuai_vm_tree_json(vm);
        assert!(!tree_ptr.is_null());
        let tree_str = CStr::from_ptr(tree_ptr).to_str().unwrap().to_string();
        yuai_string_free(tree_ptr);
        let tree: serde_json::Value = serde_json::from_str(&tree_str).unwrap();

        assert_eq!(tree["route"]["path"], "/dashboard");
        assert_eq!(tree["target"]["port"], "garnet");
        assert_eq!(tree["target"]["scheme"], "dark");
        assert_eq!(tree["theme"]["accent"], "#88bbff");
        assert_eq!(tree["styles"]["y-Main-card"]["color"], "#88bbff");
        assert_eq!(
            tree["style_states"]["y-Main-card"]["hover"]["color"],
            "#ffffff"
        );
        assert_eq!(tree["active_demands"].as_array().unwrap().len(), 1);

        let button_ids = find_json_tag_ids(tree["nodes"].as_array().unwrap(), "Button");
        assert_eq!(button_ids.len(), 1);
        let btn_id = button_ids[0];

        // 4. Dispatch DataResult + UserEvent via C FFI
        let data_ev = CString::new(
            serde_json::json!({
                "type": "data_result",
                "demand_id": demand_id,
                "ok": true,
                "value": 99
            })
            .to_string(),
        )
        .unwrap();
        let data_batch_ptr = yuai_vm_dispatch(vm, data_ev.as_ptr());
        assert!(!data_batch_ptr.is_null());
        yuai_string_free(data_batch_ptr);

        let click_ev = CString::new(
            serde_json::json!({
                "type": "user_event",
                "node_id": btn_id,
                "event": "click",
                "payload": null
            })
            .to_string(),
        )
        .unwrap();
        let click_batch_ptr = yuai_vm_dispatch(vm, click_ev.as_ptr());
        assert!(!click_batch_ptr.is_null());
        let click_batch_str = CStr::from_ptr(click_batch_ptr).to_str().unwrap().to_string();
        yuai_string_free(click_batch_ptr);
        let click_batch: serde_json::Value = serde_json::from_str(&click_batch_str).unwrap();
        assert!(!click_batch["patches"].as_array().unwrap().is_empty());

        // 5. Snapshot -> Sign -> Verify -> Restore via C FFI
        let mut snap_len = 0usize;
        let snap_ptr = yuai_vm_snapshot(vm, &mut snap_len);
        assert!(!snap_ptr.is_null());
        assert!(snap_len > 0);

        let secret = b"ffi-roundtrip-secret-key";
        let mut signed_len = 0usize;
        let signed_ptr = yuai_snapshot_sign(
            snap_ptr,
            snap_len,
            secret.as_ptr(),
            secret.len(),
            &mut signed_len,
        );
        assert!(!signed_ptr.is_null());
        assert_eq!(signed_len, snap_len + signing::TAG_LEN);

        // Verify with wrong secret fails (returns null)
        let wrong_secret = b"wrong-secret";
        let mut wrong_len = 0usize;
        assert!(yuai_snapshot_verify(
            signed_ptr,
            signed_len,
            wrong_secret.as_ptr(),
            wrong_secret.len(),
            &mut wrong_len
        )
        .is_null());

        // Verify with tampered signed bytes fails (returns null)
        let mut tampered = slice::from_raw_parts(signed_ptr, signed_len).to_vec();
        tampered[signed_len - 1] ^= 0x01;
        let mut tampered_len = 0usize;
        assert!(yuai_snapshot_verify(
            tampered.as_ptr(),
            tampered.len(),
            secret.as_ptr(),
            secret.len(),
            &mut tampered_len
        )
        .is_null());

        // Verify with correct secret succeeds and matches raw snapshot bytes
        let mut verified_len = 0usize;
        let verified_ptr = yuai_snapshot_verify(
            signed_ptr,
            signed_len,
            secret.as_ptr(),
            secret.len(),
            &mut verified_len,
        );
        assert!(!verified_ptr.is_null());
        assert_eq!(verified_len, snap_len);
        assert_eq!(
            slice::from_raw_parts(verified_ptr, verified_len),
            slice::from_raw_parts(snap_ptr, snap_len)
        );

        // Restore fresh VM from verified snapshot
        let restored = yuai_vm_restore(ybc_ptr, ybc_len, verified_ptr, verified_len);
        assert!(!restored.is_null());

        let restored_tree_ptr = yuai_vm_tree_json(restored);
        assert!(!restored_tree_ptr.is_null());
        let restored_tree_str = CStr::from_ptr(restored_tree_ptr)
            .to_str()
            .unwrap()
            .to_string();
        yuai_string_free(restored_tree_ptr);
        assert!(restored_tree_str.contains("local:1"), "{restored_tree_str}");
        assert!(restored_tree_str.contains("remote:99"), "{restored_tree_str}");
        assert!(
            restored_tree_str.contains("route:/dashboard port:garnet scheme:dark"),
            "{restored_tree_str}"
        );

        // Free all allocations cleanly (including null safety checks)
        yuai_vm_free(restored);
        yuai_vm_free(vm);
        yuai_vm_free(ptr::null_mut());
        yuai_string_free(ptr::null_mut());
        yuai_bytes_free(verified_ptr, verified_len);
        yuai_bytes_free(signed_ptr, signed_len);
        yuai_bytes_free(snap_ptr, snap_len);
        yuai_bytes_free(ybc_ptr, ybc_len);
        yuai_bytes_free(ptr::null_mut(), 0);
    }
}

#[test]
fn binary_ybc_and_ysnap_determinism_and_forgery_rejection() {
    let src = r##"
use generic.*
source Notes {
  query list() : List(String)
}

component NotesApp {
  signal count = 3
  signal items => Notes.list()

  render {
    <Column>
      <Text>"count:#{count}"</Text>
      {when items {
        Pending => <Text>"loading"</Text>
        Ready(xs) => <Text>"items:#{xs.len}"</Text>
      }}
      <Button onClick={count = count + 1}>"Add"</Button>
    </Column>
  }
}
"##;

    // 1. Deterministic .ybc binary round-trip
    let b1 = compile(src).expect("compile 1");
    let b2 = compile(src).expect("compile 2");
    let bytes1 = b1.to_bytes().expect("to_bytes 1");
    let bytes2 = b2.to_bytes().expect("to_bytes 2");
    assert_eq!(bytes1, bytes2, ".ybc encoding must be deterministic");

    let decoded = Bundle::from_bytes(&bytes1).expect("from_bytes");
    assert_eq!(decoded.to_bytes().expect("re-encode"), bytes1);

    // Truncated / corrupted .ybc must be rejected
    assert!(Bundle::from_bytes(&[]).is_err());
    assert!(Bundle::from_bytes(&bytes1[..bytes1.len() / 2]).is_err());
    let mut bad_ybc = bytes1.clone();
    bad_ybc[0] ^= 0xFF;
    assert!(Bundle::from_bytes(&bad_ybc).is_err());

    // 2. Deterministic .ysnap round-trip
    let (mut vm, batch) = Vm::init(decoded.clone(), Route::default());
    let demand_id = match &batch.demands[0] {
        DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
        other => panic!("expected Subscribe, got {other:?}"),
    };
    let _ = vm.dispatch(InputEvent::DataResult {
        demand_id,
        ok: true,
        value: Value::List(vec![
            Value::String("alpha".into()),
            Value::String("beta".into()),
        ]),
    });

    let snap_a = vm.snapshot().expect("snap a");
    let snap_b = vm.snapshot().expect("snap b");
    assert_eq!(snap_a, snap_b, ".ysnap encoding must be deterministic");

    let restored = Vm::restore(decoded.clone(), &snap_a).expect("restore");
    let snap_c = restored.snapshot().expect("snap c");
    assert_eq!(snap_a, snap_c, "restored VM must re-snapshot identically");

    // 3. Forged / truncated / corrupted snapshot rejection
    let secret = b"top-secret-hmac-key";
    let signed = vm.snapshot_signed(secret).expect("sign");

    // Valid verification succeeds
    assert_eq!(
        signing::verify_snapshot(&signed, secret).expect("verify"),
        snap_a.as_slice()
    );
    assert!(Vm::restore_signed(decoded.clone(), &signed, secret).is_ok());

    // Wrong secret fails
    assert_eq!(
        signing::verify_snapshot(&signed, b"wrong-secret"),
        Err(VerifyError::InvalidSignature)
    );
    assert!(Vm::restore_signed(decoded.clone(), &signed, b"wrong-secret").is_err());

    // Forged MAC tag byte fails
    let mut forged_mac = signed.clone();
    forged_mac[0] ^= 0x80;
    assert_eq!(
        signing::verify_snapshot(&forged_mac, secret),
        Err(VerifyError::InvalidSignature)
    );
    assert!(Vm::restore_signed(decoded.clone(), &forged_mac, secret).is_err());

    // Forged payload byte fails
    let mut forged_payload = signed.clone();
    let last = forged_payload.len() - 1;
    forged_payload[last] ^= 0x40;
    assert_eq!(
        signing::verify_snapshot(&forged_payload, secret),
        Err(VerifyError::InvalidSignature)
    );
    assert!(Vm::restore_signed(decoded.clone(), &forged_payload, secret).is_err());

    // Truncated below 32-byte tag fails with TooShort
    assert_eq!(
        signing::verify_snapshot(&signed[..16], secret),
        Err(VerifyError::TooShort)
    );
    assert!(Vm::restore_signed(decoded.clone(), &signed[..16], secret).is_err());

    // Truncated payload (still >= 32 bytes) fails signature verification
    let truncated_signed = &signed[..signed.len() - 5];
    assert_eq!(
        signing::verify_snapshot(truncated_signed, secret),
        Err(VerifyError::InvalidSignature)
    );
    assert!(Vm::restore_signed(decoded.clone(), truncated_signed, secret).is_err());

    // Truncated raw .ysnap fails Vm::restore
    assert!(Vm::restore(decoded.clone(), &[]).is_err());
    assert!(Vm::restore(decoded, &snap_a[..snap_a.len() / 2]).is_err());
}

#[test]
fn signal_reactivity_graph_unions_bound_commands_target_quotes_and_elseif() {
    let src = r##"
use generic.*
type Status =
  | Ready
  | Degraded(reason: String)
  | Outage(code: Int, region: String)

source Fleet {
  query nodes() : List(Map)
  command restart(id: Int) : Result(String, String)
}

module Metrics {
  signal multiplier = 2
  signal summary => "mult:#{multiplier}"
  fun setMultiplier(next: Int) {
    multiplier = next
  }
}

component NodeRow {
  property id: Int = 0
  property name: String = ""
  signal restart = Fleet.restart

  render {
    <Button onClick={restart(id: id)} disabled={restart is Running}>
      {when restart {
        Idle => "#{name}:idle"
        Running => "#{name}:restarting"
        Succeeded(msg) => "#{name}:ok:#{msg}"
        Failed(err) => "#{name}:fail:#{err}"
      }}
    </Button>
  }
}

component App {
  signal base = 5
  signal doubled => base * Metrics.multiplier
  signal summary => "calc:#{base}=#{doubled}"
  signal status: Status = Ready
  signal compact => Target.form == "mobile" || Target.width < 640

  render {
    <Column>
      <Text>{summary}</Text>
      <Text>{Metrics.summary}</Text>
      <Text>"Quote — “#{compact ? "narrow" : "wide"}” (#{Target.port}/#{Target.scheme})"</Text>
      <Text>{if status is Outage { "sev:outage" } else if status is Degraded { "sev:degraded" } else { "sev:ready" }}</Text>
      {if base == 5 {
        <Text>"tier:low"</Text>
      } else if base == 10 {
        <Text>"tier:mid"</Text>
      } else {
        <Text>"tier:high"</Text>
      }}
      {when status {
        Ready => <Text>"union:ready"</Text>
        Degraded(r) => <Text>"union:degraded:#{r}"</Text>
        Outage(o) => <Text>"union:outage:#{o.code}:#{o.region}"</Text>
      }}
      <Button onClick={base = 10}>"Set10"</Button>
      <Button onClick={base = 20; Metrics.setMultiplier(3)}>"Set20x3"</Button>
      <Button onClick={status = Degraded("latency")}>"Degrade"</Button>
      <Button onClick={status = Outage(code: 503, region: "us-east")}>"Outage"</Button>
      {when Fleet.nodes() {
        Pending => <Text>"nodes:pending"</Text>
        Ready(nodes) => {
          for node of nodes key node.id {
            <NodeRow id={node.id} name={node.name} />
          }
        }
      }}
    </Column>
  }
}
"##;

    let bundle = compile(src).expect("compile reactivity graph");
    let (mut vm, init_batch) = Vm::init(bundle, Route::default());

    let h0 = html::render_nodes_html(&vm.rendered);
    assert!(h0.contains("calc:5=10"), "{h0}");
    assert!(h0.contains("mult:2"), "{h0}");
    assert!(h0.contains("Quote — “wide” (web/light)"), "{h0}");
    assert!(h0.contains("sev:ready"), "{h0}");
    assert!(h0.contains("tier:low"), "{h0}");
    assert!(h0.contains("union:ready"), "{h0}");

    // 1. Derived signal + UI else-if branch transition (low -> mid -> high) + module signal
    let btns = find_all_tag_ids(&vm.rendered, "Button");
    assert_eq!(btns.len(), 4);

    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0], // Set10
        event: "click".into(),
        payload: Value::Null,
    });
    let h1 = html::render_nodes_html(&vm.rendered);
    assert!(h1.contains("calc:10=20"), "{h1}");
    assert!(h1.contains("tier:mid"), "{h1}");

    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[1], // Set20x3
        event: "click".into(),
        payload: Value::Null,
    });
    let h2 = html::render_nodes_html(&vm.rendered);
    assert!(h2.contains("calc:20=60"), "{h2}");
    assert!(h2.contains("mult:3"), "{h2}");
    assert!(h2.contains("tier:high"), "{h2}");

    // 2. Tagged union destructuring + `is Variant`
    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[2], // Degrade
        event: "click".into(),
        payload: Value::Null,
    });
    let h3 = html::render_nodes_html(&vm.rendered);
    assert!(h3.contains("sev:degraded"), "{h3}");
    assert!(h3.contains("union:degraded:latency"), "{h3}");

    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[3], // Outage
        event: "click".into(),
        payload: Value::Null,
    });
    let h4 = html::render_nodes_html(&vm.rendered);
    assert!(h4.contains("sev:outage"), "{h4}");
    assert!(h4.contains("union:outage:503:us-east"), "{h4}");

    // 3. Target.* reactivity via TargetChanged
    let mut mobile_dark = Target::ios();
    mobile_dark.scheme = "dark".into();
    let _ = vm.dispatch(InputEvent::TargetChanged {
        target: mobile_dark,
    });
    let h5 = html::render_nodes_html(&vm.rendered);
    assert!(h5.contains("Quote — “narrow” (ios/dark)"), "{h5}");

    // 4. Keyed `for` loop with independent per-row bound commands
    let nodes_demand = match &init_batch.demands[0] {
        DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
        other => panic!("expected Subscribe, got {other:?}"),
    };
    let mut n1 = BTreeMap::new();
    n1.insert("id".into(), Value::Int(101));
    n1.insert("name".into(), Value::String("web-1".into()));
    let mut n2 = BTreeMap::new();
    n2.insert("id".into(), Value::Int(102));
    n2.insert("name".into(), Value::String("web-2".into()));

    let _ = vm.dispatch(InputEvent::DataResult {
        demand_id: nodes_demand,
        ok: true,
        value: Value::List(vec![Value::Map(n1), Value::Map(n2)]),
    });

    let all_btns = find_all_tag_ids(&vm.rendered, "Button");
    assert_eq!(all_btns.len(), 6); // 4 dashboard buttons + 2 NodeRow buttons

    // Click row 1 (web-1) -> Running, row 2 (web-2) stays Idle
    let b_row1 = vm.dispatch(InputEvent::UserEvent {
        node_id: all_btns[4],
        event: "click".into(),
        payload: Value::Null,
    });
    assert_eq!(b_row1.commands.len(), 1);
    assert_eq!(b_row1.commands[0].source, "Fleet");
    assert_eq!(b_row1.commands[0].command, "restart");
    assert_eq!(b_row1.commands[0].args.get("id"), Some(&Value::Int(101)));

    let h_run = html::render_nodes_html(&vm.rendered);
    assert!(h_run.contains("web-1:restarting"), "{h_run}");
    assert!(h_run.contains("web-2:idle"), "{h_run}");

    // Click row 2 (web-2) concurrently -> both Running independently
    let b_row2 = vm.dispatch(InputEvent::UserEvent {
        node_id: all_btns[5],
        event: "click".into(),
        payload: Value::Null,
    });
    assert_eq!(b_row2.commands[0].args.get("id"), Some(&Value::Int(102)));

    // Fail row 1, succeed row 2
    let _ = vm.dispatch(InputEvent::CommandResult {
        command_id: b_row1.commands[0].command_id,
        ok: false,
        value: Value::String("timeout".into()),
    });
    let _ = vm.dispatch(InputEvent::CommandResult {
        command_id: b_row2.commands[0].command_id,
        ok: true,
        value: Value::String("restarted".into()),
    });

    let h_done = html::render_nodes_html(&vm.rendered);
    assert!(h_done.contains("web-1:fail:timeout"), "{h_done}");
    assert!(h_done.contains("web-2:ok:restarted"), "{h_done}");
}

#[test]
fn error_diagnostics_render_commands_observation_exhaustiveness_and_utf8_ports() {
    // 1. Invalid direct command call during render
    let direct_render_cmd = r#"
use generic.*
source Jobs { command run(id: Int) : Result(Bool, String) }
component Bad {
  render {
    <Text>{Jobs.run(id: 1)}</Text>
  }
}
"#;
    let err = compile(direct_render_cmd).expect_err("direct command call in render must fail");
    assert!(
        err.message.contains("cannot invoke command `Jobs.run` during render"),
        "unexpected error: {}",
        err.message
    );

    // 2. Invalid bound command call during render
    let bound_render_cmd = r#"
use generic.*
source Jobs { command run(id: Int) : Result(Bool, String) }
component Bad {
  signal run = Jobs.run
  render {
    <Text>{run(id: 1)}</Text>
  }
}
"#;
    let err = compile(bound_render_cmd).expect_err("bound command call in render must fail");
    assert!(
        err.message.contains("cannot invoke bound command `run` during render"),
        "unexpected error: {}",
        err.message
    );

    // 3. Direct `Source.cmd` observation (both `when Source.cmd` and `{Source.cmd}` in render)
    let global_when_cmd = r#"
use generic.*
source Jobs { command run(id: Int) : Result(Bool, String) }
component Bad {
  render {
    {when Jobs.run {
      Idle => <Text>"idle"</Text>
      _ => <Text>"other"</Text>
    }}
  }
}
"#;
    let err = compile(global_when_cmd).expect_err("global `when Source.cmd` must fail");
    assert!(
        err.message.contains("cannot observe command `Jobs.run`"),
        "unexpected error: {}",
        err.message
    );

    let direct_obs_render = r#"
use generic.*
source Jobs { command run(id: Int) : Result(Bool, String) }
component Bad {
  render {
    <Text>{Jobs.run}</Text>
  }
}
"#;
    let err = compile(direct_obs_render).expect_err("direct `Source.cmd` in render must fail");
    assert!(
        err.message.contains("cannot observe command `Jobs.run`"),
        "unexpected error: {}",
        err.message
    );

    // 4. Non-exhaustive `when` on `type` tagged union
    let non_exhaustive = r#"
use generic.*
type AuthState =
  | SignedOut
  | SigningIn
  | SignedIn(user: String)

component Bad {
  signal auth: AuthState = SignedOut
  render {
    {when auth {
      SignedOut => <Text>"out"</Text>
      SigningIn => <Text>"in-progress"</Text>
    }}
  }
}
"#;
    let err = compile(non_exhaustive).expect_err("non-exhaustive `when` on union must fail");
    assert!(
        err.message.contains("non-exhaustive `when`") && err.message.contains("SignedIn"),
        "unexpected error: {}",
        err.message
    );

    // 5. UTF-8 punctuation in `ports::check_source` (must not panic and must accurately diagnose)
    let utf8_src = r##"
use generic.*
component CopyCard {
  style card {
    padding: 1rem;
    box-shadow: 0 2px 8px rgba(0, 0, 0, 0.2);
  }

  render {
    <Column::card>
      <Text>"Status — “Healthy” • 日本語 … 🚀"</Text>
    </Column>
  }
}
"##;
    let web_diags = ports::check_source(utf8_src, &["web".into()]).expect("check_source web");
    assert!(web_diags.is_empty(), "expected 0 web diags, got {web_diags:?}");

    let multi_diags =
        ports::check_source(utf8_src, &["web".into(), "tui".into()]).expect("check_source multi");
    assert!(
        multi_diags.iter().any(|d| d.prop_name == "box-shadow"),
        "expected box-shadow diagnostic on tui, got {multi_diags:?}"
    );
}

#[test]
fn bind_two_way_input_and_checkbox_sugar() {
    let src = r##"
use generic.*
component FormDemo {
  signal name = "Aloha"
  signal agreed = false

  render {
    <Column>
      <Input bind={name} />
      <Checkbox bind={agreed} />
      <Text>"name:#{name}|agreed:#{agreed}"</Text>
    </Column>
  }
}
"##;
    let bundle = compile(src).expect("compile bind sugar");
    let (mut vm, _) = Vm::init(bundle, Route::default());
    let h0 = html::render_nodes_html(&vm.rendered);
    assert!(h0.contains("name:Aloha|agreed:false"), "{h0}");
    assert!(h0.contains("value=\"Aloha\""), "{h0}");

    let input_id = find_all_tag_ids(&vm.rendered, "Input")[0];
    let check_id = find_all_tag_ids(&vm.rendered, "Checkbox")[0];

    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: input_id,
        event: "input".into(),
        payload: Value::String("Maui".into()),
    });
    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: check_id,
        event: "change".into(),
        payload: Value::Bool(true),
    });

    let h1 = html::render_nodes_html(&vm.rendered);
    assert!(h1.contains("name:Maui|agreed:true"), "{h1}");
    assert!(h1.contains("value=\"Maui\""), "{h1}");
    assert!(h1.contains("checked"), "{h1}");
}

#[test]
fn textarea_primitive_hot_reload_force_rerender_and_bare_paths() {
    // 1. <Textarea bind={body} /> compiles and updates reactively
    let v1 = r##"
use generic.*
component NoteEditor {
  signal body = "Hello"
  render {
    <Column>
      <Heading>"Draft v1"</Heading>
      <Textarea bind={body} />
      <Text>"body:#{body}"</Text>
    </Column>
  }
}
"##;
    let b1 = compile(v1).expect("compile Textarea v1");
    let (mut vm1, _) = Vm::init(b1, Route::default());
    let ta_id = find_all_tag_ids(&vm1.rendered, "Textarea")[0];
    let _ = vm1.dispatch(InputEvent::UserEvent {
        node_id: ta_id,
        event: "input".into(),
        payload: Value::String("Updated text".into()),
    });
    assert!(html::render_nodes_html(&vm1.rendered).contains("body:Updated text"));

    // 2. State-preserving hot reload: restore into v2 bundle and force_rerender updates markup immediately
    let snap = vm1.snapshot().expect("snapshot v1");
    let v2 = v1.replace("Draft v1", "Draft v2");
    let b2 = compile(&v2).expect("compile Textarea v2");
    let mut vm2 = Vm::restore(b2, &snap).expect("restore into v2");
    let _ = vm2.force_rerender();
    let h2 = html::render_nodes_html(&vm2.rendered);
    assert!(h2.contains("Draft v2"), "hot reload must show updated markup: {h2}");
    assert!(h2.contains("body:Updated text"), "hot reload must preserve state: {h2}");
    assert!(h2.contains("<textarea"), "Textarea must map to <textarea>: {h2}");
}

#[test]
fn ergonomics_when_expr_render_let_conditional_emit_format_and_pseudo_styles() {
    let src = r##"
use generic.*
type Mood = Sunny | Breezy | Cozy

component Chip {
  property active: Bool
  event pick()

  style pill(on: Bool) {
    background: #{on ? "#176459" : "transparent"};
    :hover {
      background: #{on ? "#125249" : "#fee6c5"};
    }
    :disabled {
      opacity: 0.5;
    }
  }

  render {
    <Button::pill(active)
      data-flag={active ? "yes" : null}
      onClick={active ? emit pick() : null}>
      "Tap"
    </Button>
  }
}

component Main {
  signal mood: Mood = Sunny
  signal secs = 5
  signal temp = 24.56
  signal picked = 0

  render {
    let emoji = when mood {
      Sunny => "☀️"
      Breezy => "🌊"
      Cozy => "🌺"
    }
    let platform = when target {
      Target.port == "ios" => "mobile"
      _ => "desktop"
    }
    let padded = secs.padStart(2, "0")
    let trailed = "hi".padEnd(4, "!")
    <Column>
      <Text>"#{emoji} #{platform} #{secs:02} #{temp:.1} #{"ok":>4} #{padded} #{trailed} #{picked > 0 ? "yes" : "no"}"</Text>
      <Chip active={false} onPick={picked = picked + 1} />
      <Chip active={true} onPick={picked = picked + 1} />
    </Column>
  }
}
"##;

    let bundle = compile(src).expect("compile ergonomics test");
    let css = html::compile_css(&bundle);
    assert!(css.contains(".y-Chip-pill:hover"), "missing :hover rule:\n{css}");
    assert!(css.contains("--y-pill--hover--background"), "hover dynamic var must be state-scoped:\n{css}");
    assert!(css.contains(".y-Chip-pill:disabled"), "missing :disabled rule:\n{css}");

    let (mut vm, _) = Vm::init(bundle, Route::default());
    let h0 = html::render_nodes_html(&vm.rendered);
    assert!(h0.contains("☀️ desktop 05 24.6   ok 05 hi!! no"), "unexpected render output: {h0}");
    assert!(h0.contains("--y-pill--hover--background: #125249"), "missing evaluated hover var: {h0}");
    assert!(h0.contains("data-flag=\"yes\""), "active chip should have data-flag: {h0}");
    // First chip has active=false -> data-flag must be omitted (not "null")
    assert!(!h0.contains("data-flag=\"null\""), "null attr must be omitted: {h0}");

    // Clicking inactive chip (onClick={active ? emit pick() : null}) must NOT increment picked
    let btns = find_all_tag_ids(&vm.rendered, "Button");
    assert_eq!(btns.len(), 2);
    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0],
        event: "click".into(),
        payload: Value::Null,
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("hi!! no"));

    // Clicking active chip MUST emit pick() and increment picked
    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[1],
        event: "click".into(),
        payload: Value::Null,
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("hi!! yes"));

    // Switching target to iOS updates `when target` expression
    let _ = vm.dispatch(InputEvent::TargetChanged {
        target: Target::ios(),
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("☀️ mobile 05 24.6"));
}

#[test]
fn lazy_derived_streams_cache_eviction_on_unsubscribe_and_manual_query_refresh() {
    let src = r##"
use generic.*
source Ticker {
  stream price() : Int
}

source Board {
  query summary() : String
}

component Main {
  signal live = false
  signal feed => Ticker.price()
  signal summary => Board.summary()

  render {
    <Column>
      <Button onClick={live = !live}>"Toggle"</Button>
      <Button onClick={summary.refresh()}>"Refresh"</Button>
      {when summary {
        Pending => <Text>"summary:pending"</Text>
        Stale(v) => <Text>"summary:stale:#{v}"</Text>
        Ready(v) => <Text>"summary:ready:#{v}"</Text>
      }}
      {if live {
        {when feed {
          Pending => <Text>"feed:pending"</Text>
          Ready(p) => <Text>"feed:ready:#{p}"</Text>
        }}
      } else {
        <Text>"feed:off"</Text>
      }}
    </Column>
  }
}
"##;

    let bundle = compile(src).expect("compile lazy stream & refresh test");
    let (mut vm, init_batch) = Vm::init(bundle, Route::default());

    // 1. `feed` is behind `if live` (false) -> ONLY Board.summary() should subscribe, NOT Ticker.price()!
    assert_eq!(init_batch.demands.len(), 1, "only summary should subscribe initially: {:?}", init_batch.demands);
    let summary_id = match &init_batch.demands[0] {
        DemandOp::Subscribe { demand_id, source, .. } => {
            assert_eq!(source, "Board");
            demand_id.clone()
        }
        other => panic!("expected Subscribe, got {other:?}"),
    };
    assert!(html::render_nodes_html(&vm.rendered).contains("feed:off"));

    // Resolve Board.summary() -> Ready
    let _ = vm.dispatch(InputEvent::DataResult {
        demand_id: summary_id.clone(),
        ok: true,
        value: Value::String("v1".into()),
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("summary:ready:v1"));

    // 2. Manual `summary.refresh()` -> Stale(v1) + DemandOp::Refresh
    let btns = find_all_tag_ids(&vm.rendered, "Button");
    let b_ref = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[1], // Refresh
        event: "click".into(),
        payload: Value::Null,
    });
    assert!(
        b_ref.demands.iter().any(|d| matches!(d, DemandOp::Refresh { demand_id, .. } if demand_id == &summary_id)),
        "expected DemandOp::Refresh, got {:?}",
        b_ref.demands
    );
    assert!(html::render_nodes_html(&vm.rendered).contains("summary:stale:v1"));

    // 3. Turn `live = true` -> Ticker.price() subscribes lazily!
    let b_on = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0], // Toggle
        event: "click".into(),
        payload: Value::Null,
    });
    let feed_id = b_on
        .demands
        .iter()
        .find_map(|d| match d {
            DemandOp::Subscribe { demand_id, source, .. } if source == "Ticker" => Some(demand_id.clone()),
            _ => None,
        })
        .expect("expected lazy Subscribe for Ticker.price()");
    assert!(html::render_nodes_html(&vm.rendered).contains("feed:pending"));

    // Deliver stream value 42
    let _ = vm.dispatch(InputEvent::StreamDelta {
        demand_id: feed_id.clone(),
        op: yuai::protocol::StreamDeliveryOp::Replace,
        value: Value::Int(42),
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("feed:ready:42"));

    // 4. Turn `live = false` -> Ticker.price() emits Unsubscribe AND evicts stream cache!
    let b_off = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0],
        event: "click".into(),
        payload: Value::Null,
    });
    assert!(
        b_off.demands.iter().any(|d| matches!(d, DemandOp::Unsubscribe { demand_id } if demand_id == &feed_id)),
        "expected Unsubscribe for Ticker.price(), got {:?}",
        b_off.demands
    );

    // 5. Turn `live = true` again -> starts fresh in Pending (NOT stale 42) and re-subscribes!
    let b_on2 = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0],
        event: "click".into(),
        payload: Value::Null,
    });
    assert!(b_on2.demands.iter().any(|d| matches!(d, DemandOp::Subscribe { demand_id, .. } if demand_id == &feed_id)));
    let h_restart = html::render_nodes_html(&vm.rendered);
    assert!(h_restart.contains("feed:pending"), "restarted stream must be Pending, not stale: {h_restart}");
}

#[test]
fn hardening_pruning_recursion_budget_sanitization_and_out_of_order_refresh() {
    // 1. URL & CSS custom property sanitization
    let xss_src = r##"
use generic.*
component Main {
  signal badUrl = "javascript:alert(1)"
  signal goodUrl = "https://yuai-design.github.io"
  signal badCss = "red; background: url(evil)"

  style box {
    color: #{badCss};
  }

  render {
    <Column::box>
      <Link href={badUrl}>"Bad"</Link>
      <Link href={goodUrl}>"Good"</Link>
    </Column>
  }
}
"##;
    let b_xss = compile(xss_src).expect("compile xss test");
    let (vm_xss, _) = Vm::init(b_xss, Route::default());
    let html_xss = html::render_nodes_html(&vm_xss.rendered);
    assert!(!html_xss.contains("javascript:"), "javascript: URL must be stripped: {html_xss}");
    assert!(html_xss.contains("href=\"https://yuai-design.github.io\""), "https URL must survive: {html_xss}");
    assert!(!html_xss.contains("red; background"), "CSS semicolon breakout must be stripped: {html_xss}");

    // 2. Infinite recursion is bounded by max_call_depth (no stack overflow)
    let rec_src = r##"
use generic.*
component Main {
  fun spin(n: Int) : Int {
    spin(n + 1)
  }
  render {
    <Text>"res:#{spin(0)}"</Text>
  }
}
"##;
    let b_rec = compile(rec_src).expect("compile recursion test");
    let (vm_rec, _) = Vm::init(b_rec, Route::default());
    assert!(html::render_nodes_html(&vm_rec.rendered).contains("res:"));

    // 3. Unmounted child instance_state is pruned + out-of-order refresh seq is ignored
    let prune_src = r##"
use generic.*
source Data {
  query val() : String
}

component Child {
  signal local = 99
  render { <Text>"child:#{local}"</Text> }
}

component Main {
  signal show = true
  signal data => Data.val()
  render {
    <Column>
      <Button onClick={show = !show}>"Toggle"</Button>
      <Button onClick={data.refresh()}>"Refresh"</Button>
      {if show { <Child /> }}
      {when data {
        Ready(v) => <Text>"data:#{v}"</Text>
        Stale(v) => <Text>"stale:#{v}"</Text>
        Pending => <Text>"pending"</Text>
      }}
    </Column>
  }
}
"##;
    let b_prune = compile(prune_src).expect("compile prune test");
    let (mut vm, init) = Vm::init(b_prune, Route::default());
    assert_eq!(vm.instance_state.len(), 2); // root + Child
    let demand_id = match &init.demands[0] {
        DemandOp::Subscribe { demand_id, .. } => demand_id.clone(),
        other => panic!("expected Subscribe, got {other:?}"),
    };

    // Unmount Child -> instance_state pruned back to 1
    let btns = find_all_tag_ids(&vm.rendered, "Button");
    let _ = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[0],
        event: "click".into(),
        payload: Value::Null,
    });
    assert_eq!(vm.instance_state.len(), 1, "unmounted Child state must be pruned");

    // Two overlapping refreshes: seq=1 and seq=2; deliver seq=2 first, then stale seq=1
    let r1 = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[1],
        event: "click".into(),
        payload: Value::Null,
    });
    let seq1 = match &r1.demands[0] {
        DemandOp::Refresh { seq: Some(s), .. } => *s,
        other => panic!("expected Refresh with seq, got {other:?}"),
    };
    let r2 = vm.dispatch(InputEvent::UserEvent {
        node_id: btns[1],
        event: "click".into(),
        payload: Value::Null,
    });
    let seq2 = match &r2.demands[0] {
        DemandOp::Refresh { seq: Some(s), .. } => *s,
        other => panic!("expected Refresh with seq, got {other:?}"),
    };
    assert!(seq2 > seq1);

    // Deliver newer seq2 -> Ready("new")
    let _ = vm.dispatch(InputEvent::DataResultSeq {
        demand_id: demand_id.clone(),
        ok: true,
        value: Value::String("new".into()),
        seq: seq2,
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("data:new"));

    // Late arrival of older seq1 -> MUST be ignored!
    let _ = vm.dispatch(InputEvent::DataResultSeq {
        demand_id,
        ok: true,
        value: Value::String("old".into()),
        seq: seq1,
    });
    assert!(html::render_nodes_html(&vm.rendered).contains("data:new"));
}
