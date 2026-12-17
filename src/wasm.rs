#[cfg(feature = "compiler")]
use crate::{compiler, highlight, ports};
use crate::html;
use crate::ir::Bundle;
use crate::protocol::{InputEvent, JsonInputEvent, Route};
use crate::signing;
use crate::vm::Vm;
use wasm_bindgen::prelude::*;

#[cfg(feature = "compiler")]
fn parse_extra_ports(ports_json: Option<String>) -> Result<Vec<crate::ir::PortDef>, String> {
    let Some(raw) = ports_json.filter(|s| !s.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let val: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let items = match val {
        serde_json::Value::Array(arr) => arr,
        other => vec![other],
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = serde_json::to_string(&item).map_err(|e| e.to_string())?;
        out.push(ports::port_def_from_json(&s)?);
    }
    Ok(out)
}

/// Compile `.yuai` source directly to `.ybc` bundle bytes (enabled with `--features wasm-compiler`).
/// Optional `ports_json` accepts a `.port.json` object or JSON array of port/pack manifests.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn compile_source(source: &str, ports_json: Option<String>) -> Result<Vec<u8>, JsValue> {
    let extra_ports = parse_extra_ports(ports_json).map_err(|e| JsValue::from_str(&e))?;
    let bundle = compiler::compile_with_ports(source, &extra_ports)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    bundle
        .to_bytes()
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Compile and run port/style lint checks on `.yuai` source, returning structured JSON diagnostics
/// (`{ ok, diagnostics: [{ severity, code, line, col, message, prop_name?, missing_on?, supported_on? }] }`).
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn check_source_json(
    source: &str,
    targets_json: Option<String>,
    ports_json: Option<String>,
) -> String {
    let targets: Vec<String> = targets_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| vec!["web".into(), "ios".into(), "tui".into()]);
    let extra_ports = match parse_extra_ports(ports_json) {
        Ok(p) => p,
        Err(msg) => {
            return serde_json::json!({
                "ok": false,
                "diagnostics": [{ "severity": "error", "code": "E0001", "line": 1, "col": 1, "message": msg }]
            })
            .to_string();
        }
    };

    match compiler::compile_with_ports(source, &extra_ports) {
        Err(err) => serde_json::json!({
            "ok": false,
            "diagnostics": [{
                "severity": "error",
                "code": "E0001",
                "line": err.line,
                "col": err.col,
                "message": err.message,
            }]
        })
        .to_string(),
        Ok(_) => {
            let mut diags = Vec::new();
            if let Ok(port_diags) = ports::check_source_with_ports(source, &targets, &extra_ports) {
                for d in port_diags {
                    let message = match d.code {
                        "E0104" => format!(
                            "component `<{}>` is not provided by: {} (provided by: {})",
                            d.prop_name,
                            d.missing_on.join(", "),
                            d.supported_on.join(", ")
                        ),
                        "E0105" | "E0106" => d.detail.clone().unwrap_or_else(|| {
                            format!(
                                "style property `{}` invalid on {}",
                                d.prop_name,
                                d.missing_on.join(", ")
                            )
                        }),
                        _ => format!(
                            "style property `{}` is not supported on: {} (wrap in `when target`)",
                            d.prop_name,
                            d.missing_on.join(", ")
                        ),
                    };
                    diags.push(serde_json::json!({
                        "severity": "warning",
                        "code": d.code,
                        "line": d.line,
                        "col": d.col,
                        "message": message,
                        "prop_name": d.prop_name,
                        "missing_on": d.missing_on,
                        "supported_on": d.supported_on,
                    }));
                }
            }
            serde_json::json!({
                "ok": true,
                "diagnostics": diags,
            })
            .to_string()
        }
    }
}

/// Tokenize `.yuai` source into semantic syntax-highlighting tokens (`[{ kind, text }]`).
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn tokenize_yuai_json(source: &str) -> String {
    let tokens = highlight::tokenize(source, "yuai");
    serde_json::to_string(&tokens).unwrap_or_else(|_| "[]".into())
}

/// Sign `.ysnap` bytes with HMAC-SHA256 for safe stateless round-trips through untrusted clients.
#[wasm_bindgen]
pub fn sign_snapshot(snapshot_bytes: &[u8], secret: &[u8]) -> Vec<u8> {
    signing::sign_snapshot(snapshot_bytes, secret)
}

/// Verify an HMAC-SHA256 signed snapshot and return the raw `.ysnap` bytes.
#[wasm_bindgen]
pub fn verify_snapshot(signed_bytes: &[u8], secret: &[u8]) -> Result<Vec<u8>, JsValue> {
    signing::verify_snapshot(signed_bytes, secret)
        .map(|s| s.to_vec())
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Lower the structured Style IR from a `.ybc` bundle into CSS for web hosts.
#[wasm_bindgen]
pub fn bundle_css(bundle_bytes: &[u8]) -> Result<String, JsValue> {
    let bundle = Bundle::from_bytes(bundle_bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(html::compile_css(&bundle))
}

/// Extract the JSON port manifest from a compiled `.ybc` bundle.
#[wasm_bindgen]
pub fn bundle_manifest(bundle_bytes: &[u8]) -> Result<String, JsValue> {
    let bundle = Bundle::from_bytes(bundle_bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(bundle.manifest_json().to_string())
}

/// Portable Yuai VM exposed to Node.js and Browsers via wasm-bindgen.
#[wasm_bindgen]
pub struct YuaiVm {
    inner: Vm,
    initial_output: Option<String>,
}

#[wasm_bindgen]
impl YuaiVm {
    /// Core ABI 1: Initialize a fresh VM from `.ybc` bundle bytes and a JSON route.
    #[wasm_bindgen(constructor)]
    pub fn init(bundle_bytes: &[u8], route_json: Option<String>) -> Result<YuaiVm, JsValue> {
        let bundle =
            Bundle::from_bytes(bundle_bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let route: Route = match route_json {
            Some(s) if !s.trim().is_empty() => {
                serde_json::from_str(&s).map_err(|e| JsValue::from_str(&e.to_string()))?
            }
            _ => Route::default(),
        };
        let (vm, batch) = Vm::init(bundle, route);
        Ok(YuaiVm {
            inner: vm,
            initial_output: Some(batch.to_json().to_string()),
        })
    }

    /// Core ABI 2: Restore a VM from `.ybc` bundle bytes and `.ysnap` snapshot bytes.
    pub fn restore(bundle_bytes: &[u8], snapshot_bytes: &[u8]) -> Result<YuaiVm, JsValue> {
        let bundle =
            Bundle::from_bytes(bundle_bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let vm = Vm::restore(bundle, snapshot_bytes)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(YuaiVm {
            inner: vm,
            initial_output: None,
        })
    }

    /// Initialize the VM with an explicit target descriptor JSON (optional).
    pub fn set_target(&mut self, target_json: &str) -> Result<String, JsValue> {
        let target: crate::protocol::Target =
            serde_json::from_str(target_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let batch = self.inner.dispatch(InputEvent::TargetChanged { target });
        Ok(batch.to_json().to_string())
    }

    /// Take the initial OutputBatch JSON produced by `init`.
    pub fn take_initial_output(&mut self) -> Option<String> {
        self.initial_output.take()
    }

    /// Core ABI 3: Dispatch a JSON InputEvent and return the OutputBatch as JSON.
    pub fn dispatch(&mut self, input_json: &str) -> Result<String, JsValue> {
        let json_ev: JsonInputEvent =
            serde_json::from_str(input_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let ev: InputEvent = json_ev.into();
        let batch = self.inner.dispatch(ev);
        Ok(batch.to_json().to_string())
    }

    /// Core ABI 4: Serialize the full VM state to compact `.ysnap` bytes.
    pub fn snapshot(&self) -> Result<Vec<u8>, JsValue> {
        self.inner
            .snapshot()
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Render the current VM tree to an HTML string (with `data-y` anchors).
    pub fn render_html(&self) -> String {
        html::render_nodes_html(&self.inner.rendered)
    }

    /// Render a complete SSR HTML fragment including `<style>` and embedded base64 snapshot.
    pub fn render_ssr_fragment(&self, include_snapshot: bool) -> Result<String, JsValue> {
        let snap = if include_snapshot {
            Some(
                self.inner
                    .snapshot()
                    .map_err(|e| JsValue::from_str(&e.to_string()))?,
            )
        } else {
            None
        };
        Ok(html::render_ssr_fragment(
            &self.inner.bundle,
            &self.inner.rendered,
            snap.as_deref(),
        ))
    }

    /// Render the current VM tree via the Terminal/ANSI TUI driver.
    pub fn render_tui(&self, color: bool) -> String {
        crate::tui::render_tui(&self.inner.bundle, &self.inner.rendered, color)
    }
}
