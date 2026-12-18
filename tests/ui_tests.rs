#![cfg(feature = "compiler")]
use yuai::{compile, compiler::compile_with_options, test_runner::run_bundle_tests, Bundle};

fn pass(bundle: Bundle) {
    assert_eq!(bundle.version, yuai::ir::BUNDLE_VERSION);
    let bytes = bundle.to_bytes().unwrap();
    let binary = Bundle::from_bytes(&bytes).unwrap();
    assert_eq!(binary.to_bytes().unwrap(), bytes);
    let json = Bundle::from_json(&binary.to_json_pretty().unwrap()).unwrap();
    assert_eq!(json.to_bytes().unwrap(), bytes);
    let results = run_bundle_tests(&json);
    assert!(!results.is_empty());
    for result in results {
        assert!(result.passed, "{result:?}")
    }
}

fn fails(src: &str, msg: &str) {
    let b = compile(src).unwrap();
    let result = run_bundle_tests(&b).pop().unwrap();
    assert!(
        result.error.as_deref().is_some_and(|e| e.contains(msg)),
        "{result:?}"
    );
}

#[test]
fn local_subject_helpers_events_styles_and_named_slots() {
    pass(
        compile(
            r##"
use generic.*
fun twice(n: Int): Int { n * 2 }
test "module pure helper" { expect twice(4) == 8 }
component Editor {
  property id: Int
  event delete(id: Int)
  style deleting { opacity: 0.5; }
  fun formatKb(bytes: Int): String {
    let kb = bytes / 1024;
    "#{kb} KB"
  }
  test "no mount required for pure helpers" { expect formatKb(8192) == "8 KB" }
  test "receives props" {
    render(id: 42) { <Slot name="header"><Text>"Title"</Text></Slot> }
    expect <Row::deleting />
    within <Slot name="header" /> { expect "Title" }
    expect <Row><Text>"Title"</Text><Button>"Delete"</Button></Row>
    expect_not delete(42)
    send click() <Button />
    expect delete(42)
    expect_not delete(17)
  }
  fun render {
    <Row::deleting>
      <slot name="header" />
      <Button onClick={emit delete(id)}>"Delete"</Button>
    </Row>
  }
}
module nested {
  use generic.*
  component Greeting {
    property name: String = "Hello"
    fun render { <Text>{name}</Text> }
    test "implicit" { expect "Hello" expect_not "Hell" }
    test "explicit" { render(name: "Bye") expect "Bye" }
  }
}
test "external mount" {
  render <Editor id={9}><Slot name="header"><Text>"Hey"</Text></Slot></Editor>
  expect "Hey"
}
"##,
        )
        .unwrap(),
    )
}

const TASKS: &str = r#"
use generic.*
schema Task { id: Int title: String }
source Tasks {
  query list(project: Int): List(Task)
  command delete(id: Int): Result(Bool, String) invalidates [list]
}
component TaskRow {
  property task: Task
  state deleting = Idle
  fun render {
    <Row>
      <Text>{task.title}</Text>
      <Button disabled={deleting.isRunning} onClick={deleting = Tasks.delete(id: task.id)}>"Delete"</Button>
      {when deleting { Failed(e) => <Text>{e}</Text> }}
    </Row>
  }
}
component TaskList {
  property project: Int
  fun render {
    <Column>
      {when Tasks.list(project: project) {
        Pending => <Text>"Loading"</Text>
        Ready(tasks) => <Column>
          {for task of tasks key task.id { <TaskRow task={task} /> }}
        </Column>
        Stale(tasks) => <Text>"Refreshing"</Text>
        Failed(e) => <Text>{e}</Text>
      }}
    </Column>
  }
}
"#;

const ROWS: &str = r#"
render <TaskList project={7} />
expect "Loading"
expect Tasks.list(project: 7)
provide Tasks.list(project: 7) [{id: 17, title: "Publish"}, {id: 42, title: "Review"}]
expect_not Tasks.list(project: 7)
expect <TaskRow /> == 2
"#;
fn tasks(body: &str) -> String {
    format!("{TASKS} test \"tasks\" {{ {ROWS} {body} }}")
}

#[test]
fn concurrent_commands_and_refresh() {
    pass(
        compile(&tasks(
            r#"
within <TaskRow task={{id: 17}} /> {
  send click() <Button>"Delete"</Button>
  expect <Button disabled={true} />
}
expect_not Tasks.delete(id: 42)
within <TaskRow task={{id: 42}} /> {
  expect "Review"
  send click() <Button />
}
expect Tasks.delete(id: 17)
expect Tasks.delete(id: 42)
provide Tasks.delete(id: 42) Failed("Locked")
within <TaskRow task={{id: 42}} /> { expect "Locked" }
within <TaskRow task={{id: 17}} /> { expect <Button disabled={true} /> }
expect_not Tasks.delete(id: 42)
provide Tasks.delete(id: 17) true
expect "Refreshing"
expect Tasks.list(project: 7)
provide Tasks.list(project: 7) [{id: 42, title: "Review"}]
expect <TaskRow /> == 1
expect_not <TaskRow task={{id: 17}} />
"#,
        ))
        .unwrap(),
    )
}

#[test]
fn rejects_unsolicited_answers_and_ambiguous_actions() {
    fails(&tasks("send click() <Button />"), "found 2");
    fails(
        &tasks("within <TaskRow /> { expect \"Publish\" }"),
        "found 2",
    );
    fails(&tasks("within <TaskRow task={{id: 9}} /> {}"), "TaskList");
    fails(
        &tasks("provide Tasks.list(project: 7) []"),
        "no outstanding",
    );
    fails(
        &tasks("provide Tasks.delete(id: 42) true"),
        "no outstanding",
    );
    fails(
        &tasks("").replace(
            "provide Tasks.list(project: 7)",
            "provide Tasks.list(project: 9)",
        ),
        "project",
    );
    let body = r#"
within <TaskRow task={{id: 42}} /> { send click() <Button /> }
provide Tasks.delete(id: 42) true
provide Tasks.list(project: 7) []
"#;
    fails(
        &tasks(body).replace(" invalidates [list]", ""),
        "invalidation",
    );
    fails(
        r#"use generic.*
source Jobs { command run(): Bool }
component Main { fun render { <Button onClick={Jobs.run()} /> }}
test "ambiguous" { render <Main /> send click() <Button /> send click() <Button /> provide Jobs.run() true }"#,
        "ambiguous Jobs.run",
    );
}

#[test]
fn host_inputs_and_stream_delivery() {
    pass(
        compile(
            r#"
use generic.*
source Feed { stream rows(): Any stream cpu(): Int }
component App {
  state open = false
  fun render {
    <Host onShortcut("mod+k")={open = true} />
    {if open { <Text>"Opened"</Text> }}
    <Text>{Route.path}</Text>
    {when Feed.rows().keyed("id") {
      Ready(rows) => <List>{for r of rows key r.id { <Text>{r.name}</Text> }}</List>
      Failed(e) => <Text>{e}</Text>
    }}
    {when Feed.cpu().window(2) { Ready(xs) => <Row data={xs} /> }}
  }
  test "stream" {
    render route "/a"
    expect "/a"
    send shortcut("mod+k")
    expect "Opened"
    send route("/b")
    expect "/b"
    provide Feed.rows() Replace([{id:1,name:"A"},{id:2,name:"B"}])
    expect "A"
    provide Feed.rows() Patch({remove:[1],upsert:[{id:2,name:"C"}]})
    expect_not "A"
    expect_not "B"
    expect "C"
    provide Feed.rows() Failed("Offline")
    expect "Offline"
    provide Feed.cpu() 10
    provide Feed.cpu() Append(20)
    provide Feed.cpu() Delta(30)
    expect <Row data={[20,30]} />
  }
}
"#,
        )
        .unwrap(),
    )
}

#[test]
fn real_component_cache_reuses_inspection_and_public_bindings() {
    pass(
        compile(
            r#"
use generic.*
component Choice {
  property label: String
  event pick(value: String)
  fun render { <Button onClick={emit pick(label)}>{label}</Button> }
}
component Main {
  state flag = false
  state picked = ""
  fun render {
    <Choice label="A" onPick={v => picked = v} />
    <Button onClick={flag = true}>"Toggle"</Button>
    <Text>{flag}</Text><Text>{picked}</Text>
  }
  test "cache" {
    send click() <Button>"Toggle"</Button>
    expect_renders <= 5
    expect "true"
    within <Choice label="A" /> { send click() <Button /> }
    expect "A"
    send pick("B") <Choice label="A" />
    expect "B"
  }
}
"#,
        )
        .unwrap(),
    )
}

#[test]
fn compiler_rejects_invalid_tests() {
    for (step, msg) in [
        ("render <Unknown />", "unknown component"),
        ("render <TaskList />", "required property"),
        ("render <TaskList project=\"bad\" />", "expected Int"),
        (
            "render <TaskList project={1} /> target fake",
            "unknown target",
        ),
        (
            "render <TaskList project={1} /> target web packs [fake]",
            "unknown pack",
        ),
        ("expect <TaskRow missing={true} />", "no property"),
        ("expect <TaskRow task={{id:\"42\"}} />", "expected Int"),
        ("expect <TaskRow task={{oops:1}} />", "unknown field"),
        ("expect Tasks.unknown()", "unknown operation"),
        ("expect Missing.list()", "unknown source"),
        ("expect Tasks.list(id:1)", "parameter"),
        ("expect Tasks.list(project:\"1\")", "expected Int"),
        ("provide Tasks.delete(id:1) Failed(42)", "expected String"),
        ("provide Tasks.list(project:1) [{id:1}]", "missing field"),
        ("provide Tasks.list(project:1) Append([])", "not a stream"),
        ("send nope() <TaskRow />", "unknown event"),
        ("expect deleting() == true", "unknown pure function"),
    ] {
        let src = tasks(step);
        let e = compile(&src).expect_err(step);
        assert!(e.message.contains(msg), "{step}: {e:?}")
    }
}

#[test]
fn adapter_contract_and_native_profiles() {
    let web = compile(
        r#"
port web {
  provides component button {
    property disabled: Bool = false
    event click()
    slot default
  }
}
module generic {
  component Button {
    property label: String = ""
    property disabled: Bool = false
    event click()
    fun render { <web::button disabled={disabled} onClick={emit click()}>{label}</web::button> }
  }
}
"#,
    )
    .unwrap();
    let gtk = compile(
        r#"
port gtk4 {
  provides component Button {
    property label: String = ""
    property sensitive: Bool = true
    event click()
  }
}
module generic {
  component Button {
    property label: String = ""
    property disabled: Bool = false
    event click()
    fun render { <gtk4::Button label={label} sensitive={!disabled} onClick={emit click()} /> }
  }
}
"#,
    )
    .unwrap();
    let pack = yuai::compile_with_ports(
        r#"
pack adwaita for gtk4 {
  provides component Banner {
    property title: String
    event buttonClick()
    slot none
  }
}"#,
        &gtk.ports,
    )
    .unwrap();
    let manifests = [web, gtk, pack];
    let app = r#"
component Main {
  state disabled = false
  fun render {
    <generic::Button label="Delete" disabled={disabled} onClick={disabled = true} />
    {when target {
      pack(adwaita) => <adwaita::Banner title="Refreshing" onButtonClick={disabled = false} />
      _ => <generic.Text>"Fallback"</generic.Text>
    }}
  }
  test "local profile" {
    render target gtk4 packs [adwaita]
    expect <adwaita::Banner title="Refreshing" />
    send click() <generic::Button label="Delete" />
    expect <gtk4::Button label="Delete" sensitive={false} />
    send buttonClick() <adwaita::Banner />
    expect <generic::Button disabled={false} />
  }
}
test "switch profiles" {
  render <Main /> target web route "/tasks"
  expect <web::button disabled={false}>"Delete"</web::button>
  send click() <web::button />
  expect <generic::Button label="Delete" disabled={true} />
  send target(gtk4)
  expect "Fallback"
  expect_not <adwaita::Banner />
  expect <gtk4::Button label="Delete" sensitive={false} />
  send target(gtk4, packs: [adwaita])
  expect <adwaita::Banner />
  expect_not "Fallback"
}
"#;
    pass(compile_with_options(app, &[], &manifests, None).unwrap());
    for (bad, msg) in [
        (
            "render <Main /> target web packs [adwaita]",
            "requires target",
        ),
        (
            "render <Main /> target gtk4 expect <gtk4::Button sensitive=\"no\" />",
            "expected Bool",
        ),
        (
            "render <Main /> target web send close() <web::button />",
            "unknown event",
        ),
    ] {
        let err = compile_with_options(
            &format!("{app} test \"invalid\" {{ {bad} }}"),
            &[],
            &manifests,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains(msg), "{err:?}")
    }
}

#[test]
fn failed_queries_and_raw_streams_use_the_live_host_boundary() {
    pass(
        compile(
            r#"
use generic.*
source Data { query first(): String stream count(): Int }
component Main {
  state active = true
  fun render {
    <Button onClick={active = false} />
    {if active {
      {when Data.first() { Failed(e) => <Text>{e}</Text> }}
      {when Data.count() { Ready(n) => <Text>{n}</Text> }}
    }}
  }
  test "lifecycle" {
    expect Data.first()
    provide Data.first() Failed("Offline")
    expect "Offline"
    expect_not Data.first()
    expect Data.count()
    provide Data.count() 3
    expect "3"
    provide Data.count() 4
    expect "4"
    send click() <Button />
    expect_not Data.count()
  }
}
"#,
        )
        .unwrap(),
    );
    fails(
        r#"use generic.*
component App { fun render { <Text>"Saved changes"</Text> }
      test "exact" { expect "Saved" }
    }"#,
        "Saved changes",
    );
}

#[test]
fn scoped_input_public_events_and_invalid_mounts() {
    pass(
        compile(
            r#"
use generic.*
component Field {
  event valueChanged(id: Int, text: String)
  state draft = ""
  fun render {
    <Input yuai:test-id="name" value={draft} onInput={v => draft = v} />
    <Form onSubmit={emit valueChanged(7, draft)} />
  }
  test "input and submit" {
    send input("Ada") <Input yuai:test-id="name" />
    expect <Input value="Ada" />
    send submit() <Form />
    expect valueChanged(7, "Ada")
    expect_not valueChanged(9, "Ada")
  }
}
test "legacy" {
  render Field
  input "" "Ada"
  submit
  expect_renders <= 2
}
"#,
        )
        .unwrap(),
    );
    for src in [
        r#"component Main { property required: Int test "no mount" { expect <Text /> } }"#,
        r#"component Main { state private = 7 test "private" { expect private == 7 } }"#,
        r#"component Main { event save(id: Int) test "bad event" { expect save("7") } }"#,
        r#"component Main { test "unknown style" { expect <Row::missing /> } }"#,
        r#"component Main { test "duplicate" { render(x:1, x:2) } }"#,
        r#"component Main { test "bad attribute" { expect <Row yuai:nonsense="x" /> } }"#,
        r#"test "no subject" { expect <Text /> }"#,
    ] {
        assert!(compile(src).is_err(), "{src}")
    }
}
