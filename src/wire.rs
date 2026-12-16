use crate::html;
use crate::ir::Bundle;
use crate::protocol::{
    DemandOp, InputEvent, OutputBatch, RenderedNode, StreamDeliveryOp,
};
use crate::signing;
use crate::value::Value;
use crate::vm::Vm;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const WIRE_VERSION: u32 = 1;

/// How a client should run after receiving a server-rendered handoff envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// Hydrate a local client VM from the signed snapshot and use the Source Bridge for remote data.
    #[default]
    Hydrate,
    /// Keep UI execution on the server (e.g. htmx or thin-client patch mode).
    Server,
    /// Start in server mode immediately and upgrade to a hydrated client VM once Wasm loads.
    Auto,
}

/// Server -> Client VM handoff envelope (`yuai-wire/v1`).
///
/// Works identically for Web (`<script type="application/yuai-handoff+json">`)
/// and native clients (`GET /_yuai/handoff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffEnvelope {
    pub version: u32,
    pub bundle_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_hash: Option<String>,
    /// Base64-encoded HMAC-SHA256 signed `.ysnap` bytes.
    pub snapshot: String,
    pub bridge_url: String,
    #[serde(default)]
    pub mode: HandoffMode,
}

impl HandoffEnvelope {
    /// Snapshot a live server `Vm`, sign it with `secret`, and build a handoff envelope.
    pub fn from_vm(
        vm: &Vm,
        secret: &[u8],
        bundle_url: impl Into<String>,
        bridge_url: impl Into<String>,
        mode: HandoffMode,
    ) -> Result<Self, String> {
        let raw_snap = vm.snapshot().map_err(|e| format!("snapshot failed: {e}"))?;
        let signed = signing::sign_snapshot(&raw_snap, secret);
        let b64 = base64::engine::general_purpose::STANDARD.encode(signed);
        Ok(Self {
            version: WIRE_VERSION,
            bundle_url: bundle_url.into(),
            bundle_hash: None,
            snapshot: b64,
            bridge_url: bridge_url.into(),
            mode,
        })
    }

    pub fn with_bundle_hash(mut self, hash: impl Into<String>) -> Self {
        self.bundle_hash = Some(hash.into());
        self
    }

    /// Verify the HMAC signature and restore a client (or stateless server) `Vm`.
    pub fn restore_vm(&self, bundle: Bundle, secret: &[u8]) -> Result<Vm, String> {
        let signed = base64::engine::general_purpose::STANDARD
            .decode(&self.snapshot)
            .map_err(|e| format!("invalid base64 snapshot: {e}"))?;
        Vm::restore_signed(bundle, &signed, secret)
    }

    /// Restore a client `Vm` without verifying the server's HMAC secret (e.g. browser client
    /// restoring a server-issued signed snapshot whose raw `.ysnap` payload follows the 32-byte MAC).
    pub fn restore_vm_client(&self, bundle: Bundle) -> Result<Vm, String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&self.snapshot)
            .map_err(|e| format!("invalid base64 snapshot: {e}"))?;
        // Signed snapshots are `[32-byte HMAC-SHA256][postcard snapshot]`; fall back to raw if unsigned.
        if bytes.len() > 32 {
            if let Ok(vm) = Vm::restore(bundle.clone(), &bytes[32..]) {
                return Ok(vm);
            }
        }
        Vm::restore(bundle, &bytes).map_err(|e| format!("restore failed: {e}"))
    }

    /// Render a complete SSR HTML snippet containing compiled CSS, the `data-yuai-root` DOM,
    /// and the `<script type="application/yuai-handoff+json">` handoff envelope.
    pub fn render_ssr_document(&self, bundle: &Bundle, nodes: &[RenderedNode]) -> String {
        let css = html::compile_css(bundle);
        let mut out = String::new();
        if !css.trim().is_empty() {
            out.push_str("<style data-yuai-css>");
            out.push_str(&css);
            out.push_str("</style>\n");
        }
        out.push_str("<div data-yuai-root>");
        out.push_str(&html::render_nodes_html(nodes));
        out.push_str("</div>\n");
        let json = serde_json::to_string(self).unwrap_or_else(|_| "{}".into());
        let safe_json = json.replace("</", "<\\/");
        out.push_str("<script type=\"application/yuai-handoff+json\">");
        out.push_str(&safe_json);
        out.push_str("</script>");
        out
    }
}

/// Client VM -> Server Source Bridge request (`yuai-wire/v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeRequest {
    Subscribe {
        demand_id: String,
        source: String,
        query: String,
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
    },
    Unsubscribe {
        demand_id: String,
    },
    Refresh {
        demand_id: String,
        source: String,
        query: String,
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
    },
    Command {
        command_id: u32,
        source: String,
        command: String,
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
    },
}

impl BridgeRequest {
    /// Extract all remote source demands and commands emitted by a client VM's `OutputBatch`.
    pub fn from_output_batch(batch: &OutputBatch) -> Vec<Self> {
        let mut out = Vec::with_capacity(batch.commands.len() + batch.demands.len());
        for cmd in &batch.commands {
            let args = cmd
                .args
                .iter()
                .map(|(k, v)| (k.clone(), v.to_json()))
                .collect();
            out.push(Self::Command {
                command_id: cmd.command_id,
                source: cmd.source.clone(),
                command: cmd.command.clone(),
                args,
            });
        }
        for d in &batch.demands {
            match d {
                DemandOp::Subscribe {
                    demand_id,
                    source,
                    query,
                    args,
                    ..
                } => {
                    let jargs = args.iter().map(|(k, v)| (k.clone(), v.to_json())).collect();
                    out.push(Self::Subscribe {
                        demand_id: demand_id.clone(),
                        source: source.clone(),
                        query: query.clone(),
                        args: jargs,
                    });
                }
                DemandOp::Unsubscribe { demand_id } => {
                    out.push(Self::Unsubscribe {
                        demand_id: demand_id.clone(),
                    });
                }
                DemandOp::Refresh {
                    demand_id,
                    source,
                    query,
                    args,
                } => {
                    let jargs = args.iter().map(|(k, v)| (k.clone(), v.to_json())).collect();
                    out.push(Self::Refresh {
                        demand_id: demand_id.clone(),
                        source: source.clone(),
                        query: query.clone(),
                        args: jargs,
                    });
                }
            }
        }
        out
    }
}

/// Server Source Bridge -> Client VM response (`yuai-wire/v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeResponse {
    DataResult {
        demand_id: String,
        ok: bool,
        value: serde_json::Value,
    },
    StreamDelta {
        demand_id: String,
        #[serde(default)]
        op: StreamDeliveryOp,
        value: serde_json::Value,
    },
    CommandResult {
        command_id: u32,
        ok: bool,
        value: serde_json::Value,
    },
    /// Server-initiated invalidation notice prompting the client VM to refresh listed demands.
    Invalidate {
        demands: Vec<String>,
    },
}

impl BridgeResponse {
    /// Convert a wire response into a `Vm` `InputEvent` (returns `None` for `Invalidate`).
    pub fn to_input_event(&self) -> Option<InputEvent> {
        match self {
            Self::DataResult {
                demand_id,
                ok,
                value,
            } => Some(InputEvent::DataResult {
                demand_id: demand_id.clone(),
                ok: *ok,
                value: Value::from_json(value),
            }),
            Self::StreamDelta {
                demand_id,
                op,
                value,
            } => Some(InputEvent::StreamDelta {
                demand_id: demand_id.clone(),
                op: *op,
                value: Value::from_json(value),
            }),
            Self::CommandResult {
                command_id,
                ok,
                value,
            } => Some(InputEvent::CommandResult {
                command_id: *command_id,
                ok: *ok,
                value: Value::from_json(value),
            }),
            Self::Invalidate { .. } => None,
        }
    }
}

/// Batched HTTP POST body for `POST /_yuai/bridge`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeBatchRequest {
    pub requests: Vec<BridgeRequest>,
}

/// Batched HTTP POST response from `POST /_yuai/bridge`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeBatchResponse {
    pub responses: Vec<BridgeResponse>,
}

// ============================================================================
// Incremental Adoption: htmx Server-Driven HTML Adapter
// ============================================================================

/// Configuration for rendering a Yuai `Vm` as an htmx-interactive HTML fragment.
#[derive(Debug, Clone)]
pub struct HtmxConfig {
    /// Endpoint receiving htmx events (e.g. `"/_yuai/htmx"`).
    pub event_url: String,
    /// DOM `id` of the swappable root container (e.g. `"yuai-app"`).
    pub root_id: String,
    /// Whether to prepend `<style data-yuai-css>...</style>` on initial renders.
    pub include_css: bool,
}

impl Default for HtmxConfig {
    fn default() -> Self {
        Self {
            event_url: "/_yuai/htmx".into(),
            root_id: "yuai-app".into(),
            include_css: false,
        }
    }
}

/// Incoming htmx event request (from `hx-vals` form/JSON payload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HtmxEventRequest {
    pub node_id: u32,
    pub event: String,
    pub snapshot: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Render a server `Vm` as a self-contained htmx HTML fragment carrying an HMAC-signed `.ysnap`
/// so existing htmx frontends can adopt Yuai on the backend with zero frontend rewrite.
pub fn render_htmx_fragment(
    bundle: &Bundle,
    vm: &Vm,
    secret: &[u8],
    config: &HtmxConfig,
) -> Result<String, String> {
    let raw_snap = vm.snapshot().map_err(|e| format!("snapshot failed: {e}"))?;
    let signed = signing::sign_snapshot(&raw_snap, secret);
    let snap_b64 = base64::engine::general_purpose::STANDARD.encode(signed);

    let mut out = String::new();
    if config.include_css {
        let css = html::compile_css(bundle);
        if !css.trim().is_empty() {
            out.push_str("<style data-yuai-css>");
            out.push_str(&css);
            out.push_str("</style>\n");
        }
    }
    out.push_str(&format!(
        "<div id=\"{}\" data-yuai-root data-yuai-htmx>",
        escape_attr(&config.root_id)
    ));
    let base_html = html::render_nodes_html(&vm.rendered);
    out.push_str(&inject_htmx_attrs(&base_html, &snap_b64, config));
    out.push_str("</div>");
    Ok(out)
}

/// Statelessly handle an htmx event: verify the signed snapshot, restore the `Vm`,
/// dispatch the `UserEvent`, resolve any emitted source demands/commands via `resolve`,
/// and return the freshly rendered htmx HTML fragment with an updated signed snapshot.
pub fn handle_htmx_event<F>(
    bundle: Bundle,
    secret: &[u8],
    req: &HtmxEventRequest,
    config: &HtmxConfig,
    mut resolve: F,
) -> Result<String, String>
where
    F: FnMut(&BridgeRequest) -> Option<BridgeResponse>,
{
    let signed = base64::engine::general_purpose::STANDARD
        .decode(&req.snapshot)
        .map_err(|e| format!("invalid base64 snapshot: {e}"))?;
    let mut vm = Vm::restore_signed(bundle.clone(), &signed, secret)?;

    let mut batch = vm.dispatch(InputEvent::UserEvent {
        node_id: req.node_id,
        event: req.event.clone(),
        payload: Value::from_json(&req.payload),
    });

    for _round in 0..8 {
        let requests = BridgeRequest::from_output_batch(&batch);
        if requests.is_empty() {
            break;
        }
        let mut next_batch = OutputBatch::default();
        let mut progressed = false;
        for br in &requests {
            if let Some(resp) = resolve(br) {
                if let Some(ev) = resp.to_input_event() {
                    let b = vm.dispatch(ev);
                    next_batch.demands.extend(b.demands);
                    next_batch.commands.extend(b.commands);
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
        batch = next_batch;
    }

    render_htmx_fragment(&bundle, &vm, secret, config)
}

fn inject_htmx_attrs(html_str: &str, snap_b64: &str, config: &HtmxConfig) -> String {
    // Rewrites `data-y="<id>" data-y-on="<events>"` into standard htmx attributes while preserving `data-y`.
    let mut out = String::with_capacity(html_str.len() + 256);
    let mut rest = html_str;
    while let Some(pos) = rest.find("data-y=\"") {
        out.push_str(&rest[..pos]);
        let after_id = &rest[pos + 8..];
        let Some(id_end) = after_id.find('"') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let node_id = &after_id[..id_end];
        let after_id_attr = &after_id[id_end + 1..];

        if let Some(on_rest) = after_id_attr.strip_prefix(" data-y-on=\"") {
            if let Some(on_end) = on_rest.find('"') {
                let events = &on_rest[..on_end];
                let primary_event = events.split(',').next().unwrap_or("click").trim();
                let trigger = match primary_event {
                    "input" => "input changed delay:150ms",
                    other => other,
                };
                let vals = serde_json::json!({
                    "node_id": node_id.parse::<u32>().unwrap_or(0),
                    "event": primary_event,
                    "snapshot": snap_b64,
                })
                .to_string();
                out.push_str(&format!(
                    "data-y=\"{}\" data-y-on=\"{}\" hx-post=\"{}\" hx-target=\"#{}\" hx-swap=\"outerHTML\" hx-trigger=\"{}\" hx-vals='{}'",
                    node_id,
                    escape_attr(events),
                    escape_attr(&config.event_url),
                    escape_attr(&config.root_id),
                    escape_attr(trigger),
                    vals.replace('\'', "&#39;"),
                ));
                rest = &on_rest[on_end + 1..];
                continue;
            }
        }

        out.push_str("data-y=\"");
        out.push_str(node_id);
        out.push('"');
        rest = after_id_attr;
    }
    out.push_str(rest);
    out
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
