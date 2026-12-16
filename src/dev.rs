use crate::compiler;
use crate::html;
use crate::protocol::{DemandOp, InputEvent, JsonInputEvent, Route, Target};
use crate::value::Value;
use crate::vm::Vm;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

struct DevState {
    vm: Vm,
    version: u64,
    fixtures: BTreeMap<String, serde_json::Value>,
    last_error: Option<String>,
}

/// State-preserving hot-reload dev server (`yuai dev <file.yuai> --port 3000`).
/// Watches the `.yuai` file, recompiles `.ybc`, snapshots & restores VM state across edits,
/// and pushes live updates to connected browsers.
pub fn run_dev_server(
    input: PathBuf,
    fixtures_path: Option<PathBuf>,
    port: u16,
) -> Result<(), Box<dyn std::error::Error>> {
    let fixtures: BTreeMap<String, serde_json::Value> = match &fixtures_path {
        Some(p) => serde_json::from_str(&fs::read_to_string(p)?)?,
        None => BTreeMap::new(),
    };

    let bundle = compiler::compile_file(&input)?;
    let (mut vm, out) = Vm::init_with_target(bundle, Route::default(), Target::web_desktop());
    resolve_fixtures(&mut vm, &out.demands, &fixtures);

    let shared = Arc::new(Mutex::new(DevState {
        vm,
        version: 1,
        fixtures,
        last_error: None,
    }));

    // Background directory watcher with state-preserving hot reload
    let watch_state = Arc::clone(&shared);
    let watch_path = input.clone();
    std::thread::spawn(move || {
        let watch_dir = watch_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut last_mtime = latest_yuai_mtime(&watch_dir, &watch_path);
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let mtime = latest_yuai_mtime(&watch_dir, &watch_path);
            if mtime != last_mtime {
                last_mtime = mtime;
                match compiler::compile_file(&watch_path) {
                    Ok(new_bundle) => {
                        let mut st = watch_state.lock().unwrap();
                        let snap = st.vm.snapshot().ok();
                        let mut next_vm = match snap.and_then(|s| Vm::restore(new_bundle.clone(), &s).ok()) {
                            Some(restored) => restored,
                            None => Vm::init_with_target(new_bundle, Route::default(), Target::web_desktop()).0,
                        };
                        let batch = next_vm.dispatch(InputEvent::TargetChanged {
                            target: Target::web_desktop(),
                        });
                        let fx = st.fixtures.clone();
                        resolve_fixtures(&mut next_vm, &batch.demands, &fx);
                        st.vm = next_vm;
                        st.version += 1;
                        st.last_error = None;
                        println!("[yuai dev] hot-reloaded {} (v{}, state preserved)", watch_path.display(), st.version);
                    }
                    Err(err) => {
                        let mut st = watch_state.lock().unwrap();
                        st.last_error = Some(err.to_string());
                        eprintln!("[yuai dev] compile error: {}", err);
                    }
                }
            }
        }
    });

    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr)?;
    println!("Yuai dev server running at http://{}", addr);
    println!("Watching {} for state-preserving hot reload...", input.display());

    for stream in listener.incoming().flatten() {
        let st = Arc::clone(&shared);
        std::thread::spawn(move || {
            let _ = handle_conn(stream, st);
        });
    }
    Ok(())
}

fn handle_conn(
    mut stream: std::net::TcpStream,
    shared: Arc<Mutex<DevState>>,
) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/");

    match (method, path) {
        ("GET", "/version") => {
            let st = shared.lock().unwrap();
            let body = serde_json::json!({
                "version": st.version,
                "html": html::render_ssr_fragment(&st.vm.bundle, &st.vm.rendered, None),
                "error": st.last_error
            })
            .to_string();
            write_http(&mut stream, "200 OK", "application/json", &body)?;
        }
        ("POST", "/event") => {
            let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
            let mut st = shared.lock().unwrap();
            if let Ok(json_ev) = serde_json::from_str::<JsonInputEvent>(body_str) {
                let batch = st.vm.dispatch(json_ev.into());
                let fx = st.fixtures.clone();
                resolve_fixtures(&mut st.vm, &batch.demands, &fx);
            }
            let out = serde_json::json!({
                "html": html::render_ssr_fragment(&st.vm.bundle, &st.vm.rendered, None),
            })
            .to_string();
            write_http(&mut stream, "200 OK", "application/json", &out)?;
        }
        _ => {
            let st = shared.lock().unwrap();
            let fragment = html::render_ssr_fragment(&st.vm.bundle, &st.vm.rendered, None);
            let page = format!(
                r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>Yuai Dev</title></head>
<body>
<div id="yuai-app">{fragment}</div>
<script>
let currentVersion = {version};
async function sendEvent(ev) {{
  const res = await fetch('/event', {{ method: 'POST', body: JSON.stringify(ev) }});
  const data = await res.json();
  document.getElementById('yuai-app').innerHTML = data.html;
}}
document.addEventListener('click', (e) => {{
  const el = e.target.closest('[data-y-on]');
  if (!el) return;
  if ((el.getAttribute('data-y-on') || '').split(',').includes('click')) {{
    sendEvent({{ type: 'user_event', node_id: Number(el.getAttribute('data-y')), event: 'click', payload: null }});
  }}
}});
document.addEventListener('input', (e) => {{
  const el = e.target.closest('[data-y-on]');
  if (!el) return;
  if ((el.getAttribute('data-y-on') || '').split(',').includes('input')) {{
    sendEvent({{ type: 'user_event', node_id: Number(el.getAttribute('data-y')), event: 'input', payload: el.value }});
  }}
}});
setInterval(async () => {{
  const r = await fetch('/version');
  const d = await r.json();
  if (d.version !== currentVersion) {{
    currentVersion = d.version;
    document.getElementById('yuai-app').innerHTML = d.html;
  }}
}}, 500);
</script>
</body>
</html>"#,
                fragment = fragment,
                version = st.version
            );
            write_http(&mut stream, "200 OK", "text/html; charset=utf-8", &page)?;
        }
    }
    Ok(())
}

fn write_http(
    stream: &mut std::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        content_type,
        body.len(),
        body
    )
}

fn resolve_fixtures(
    vm: &mut Vm,
    demands: &[DemandOp],
    fixtures: &BTreeMap<String, serde_json::Value>,
) {
    for d in demands {
        if let DemandOp::Subscribe {
            demand_id,
            source,
            query,
            ..
        }
        | DemandOp::Refresh {
            demand_id,
            source,
            query,
            ..
        } = d
        {
            let key = format!("{}.{}", source, query);
            if let Some(val) = fixtures.get(&key) {
                let _ = vm.dispatch(InputEvent::DataResult {
                    demand_id: demand_id.clone(),
                    ok: true,
                    value: Value::from_json(val),
                });
            }
        }
    }
}

fn file_mtime(path: &PathBuf) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn latest_yuai_mtime(dir: &PathBuf, entry: &PathBuf) -> Option<SystemTime> {
    let mut latest = file_mtime(entry);
    fn walk(d: &std::path::Path, latest: &mut Option<SystemTime>) {
        let Ok(entries) = fs::read_dir(d) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !name.starts_with('.') && name != "target" && name != "node_modules" {
                    walk(&p, latest);
                }
            } else if p.extension().and_then(|s| s.to_str()) == Some("yuai") {
                if let Some(m) = fs::metadata(&p).ok().and_then(|md| md.modified().ok()) {
                    if latest.map_or(true, |cur| m > cur) {
                        *latest = Some(m);
                    }
                }
            }
        }
    }
    walk(dir, &mut latest);
    latest
}
