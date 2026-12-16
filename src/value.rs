use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// First-class reactive signal reference stored in VM values and snapshots.
/// Completely deterministic and serializable with zero closures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignalRef {
    /// Per-invocation command lifecycle signal backed by `command_states[command_id]`.
    Command(u32),
    /// Constant idle command signal (default before first invocation, or after resetting to `Idle`).
    CommandIdle,
    /// Scoped bound command signal (`signal toggle = DemoTodos.toggle`), callable as `toggle(id: ...)`.
    BoundCommand {
        source: String,
        command: String,
        #[serde(default)]
        last_id: Option<u32>,
    },
    /// Query or stream demand signal backed by `source_cache[demand_id]` or `stream_views[view_key]`.
    Demand {
        demand_id: String,
        view_key: Option<String>,
    },
}

/// Strictly serializable, deterministic runtime value.
/// Supports structured data, inline binary buffers (`Bytes`), opaque host
/// resource references (`Handle`), and first-class reactive `Signal` references.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    Handle {
        kind: String,
        id: u64,
        version: u64,
    },
    Signal(SignalRef),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
}

impl Value {
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0 && !f.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Bytes(b) => !b.is_empty(),
            Value::Handle { .. } => true,
            Value::Signal(SignalRef::CommandIdle) => false,
            Value::Signal(SignalRef::BoundCommand { last_id: None, .. }) => false,
            Value::Signal(_) => true,
            Value::List(l) => !l.is_empty(),
            Value::Map(m) => !m.is_empty(),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn to_display_string(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Int(n) => n.to_string(),
            Value::Float(f) => f.to_string(),
            Value::String(s) => s.clone(),
            Value::Bytes(b) => format!("<bytes:{}>", b.len()),
            Value::Handle { kind, id, version } => format!("<handle:{}#{}@{}>", kind, id, version),
            Value::Signal(SignalRef::CommandIdle) => "Idle".to_string(),
            Value::Signal(SignalRef::BoundCommand { last_id: None, .. }) => "Idle".to_string(),
            Value::Signal(SignalRef::BoundCommand { last_id: Some(id), .. }) => {
                format!("<signal:command#{}>", id)
            }
            Value::Signal(SignalRef::Command(id)) => format!("<signal:command#{}>", id),
            Value::Signal(SignalRef::Demand { demand_id, .. }) => {
                format!("<signal:demand:{}>", demand_id)
            }
            Value::List(_) | Value::Map(_) => self.to_json().to_string(),
        }
    }

    pub fn get_field(&self, field: &str) -> Value {
        match self {
            Value::Map(map) => match field {
                "length" | "len" => map
                    .get(field)
                    .cloned()
                    .unwrap_or_else(|| Value::Int(map.len() as i64)),
                "isEmpty" => map
                    .get(field)
                    .cloned()
                    .unwrap_or_else(|| Value::Bool(map.is_empty())),
                _ => map.get(field).cloned().unwrap_or(Value::Null),
            },
            Value::List(list) => match field {
                "length" | "len" => Value::Int(list.len() as i64),
                "isEmpty" => Value::Bool(list.is_empty()),
                "first" => list.first().cloned().unwrap_or(Value::Null),
                "last" => list.last().cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            },
            Value::String(s) => match field {
                "length" | "len" => Value::Int(s.chars().count() as i64),
                "isEmpty" => Value::Bool(s.is_empty()),
                _ => Value::Null,
            },
            Value::Bytes(b) => match field {
                "length" | "len" => Value::Int(b.len() as i64),
                "isEmpty" => Value::Bool(b.is_empty()),
                _ => Value::Null,
            },
            Value::Handle { kind, id, version } => match field {
                "kind" => Value::String(kind.clone()),
                "id" => Value::Int(*id as i64),
                "version" => Value::Int(*version as i64),
                _ => Value::Null,
            },
            _ => Value::Null,
        }
    }

    pub fn get_index(&self, idx: &Value) -> Value {
        match (self, idx) {
            (Value::List(list), Value::Int(i)) => {
                let len = list.len() as i64;
                let pos = if *i < 0 { len + *i } else { *i };
                if pos >= 0 && (pos as usize) < list.len() {
                    list[pos as usize].clone()
                } else {
                    Value::Null
                }
            }
            (Value::Bytes(bytes), Value::Int(i)) => {
                if *i >= 0 && (*i as usize) < bytes.len() {
                    Value::Int(bytes[*i as usize] as i64)
                } else {
                    Value::Null
                }
            }
            (Value::Map(map), idx) => map
                .get(&idx.to_display_string())
                .cloned()
                .unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    pub fn from_json(v: &serde_json::Value) -> Self {
        match v {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Value::Int(i)
                } else {
                    Value::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            serde_json::Value::String(s) => Value::String(s.clone()),
            serde_json::Value::Array(arr) => {
                Value::List(arr.iter().map(Value::from_json).collect())
            }
            serde_json::Value::Object(obj) => {
                if let Some(arr) = obj.get("$bytes").and_then(|v| v.as_array()) {
                    let bytes: Vec<u8> = arr
                        .iter()
                        .filter_map(|b| b.as_u64().map(|n| n as u8))
                        .collect();
                    return Value::Bytes(bytes);
                }
                if let Some(kind) = obj.get("$handle").and_then(|v| v.as_str()) {
                    let id = obj.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                    let version = obj.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
                    return Value::Handle {
                        kind: kind.to_string(),
                        id,
                        version,
                    };
                }
                if let Some(skind) = obj.get("$signal").and_then(|v| v.as_str()) {
                    return match skind {
                        "command_idle" => Value::Signal(SignalRef::CommandIdle),
                        "bound_command" => Value::Signal(SignalRef::BoundCommand {
                            source: obj
                                .get("source")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            command: obj
                                .get("command")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            last_id: obj.get("last_id").and_then(|v| v.as_u64()).map(|n| n as u32),
                        }),
                        "command" => Value::Signal(SignalRef::Command(
                            obj.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                        )),
                        "demand" => Value::Signal(SignalRef::Demand {
                            demand_id: obj
                                .get("demand_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            view_key: obj
                                .get("view_key")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        }),
                        _ => Value::Null,
                    };
                }
                let mut map = BTreeMap::new();
                for (k, val) in obj {
                    map.insert(k.clone(), Value::from_json(val));
                }
                Value::Map(map)
            }
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => serde_json::Value::Number((*i).into()),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Value::String(s) => serde_json::Value::String(s.clone()),
            Value::Bytes(b) => serde_json::json!({ "$bytes": b }),
            Value::Handle { kind, id, version } => serde_json::json!({
                "$handle": kind,
                "id": id,
                "version": version,
            }),
            Value::Signal(SignalRef::CommandIdle) => serde_json::json!({
                "$signal": "command_idle",
            }),
            Value::Signal(SignalRef::BoundCommand {
                source,
                command,
                last_id,
            }) => serde_json::json!({
                "$signal": "bound_command",
                "source": source,
                "command": command,
                "last_id": last_id,
            }),
            Value::Signal(SignalRef::Command(id)) => serde_json::json!({
                "$signal": "command",
                "id": id,
            }),
            Value::Signal(SignalRef::Demand {
                demand_id,
                view_key,
            }) => serde_json::json!({
                "$signal": "demand",
                "demand_id": demand_id,
                "view_key": view_key,
            }),
            Value::List(l) => serde_json::Value::Array(l.iter().map(Value::to_json).collect()),
            Value::Map(m) => {
                let mut obj = serde_json::Map::new();
                for (k, val) in m {
                    obj.insert(k.clone(), val.to_json());
                }
                serde_json::Value::Object(obj)
            }
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_display_string())
    }
}

/// Built-in reactive state for external source queries and streams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QueryState {
    Pending,
    Ready(Value),
    /// Previous value shown while an invalidated query refreshes in the background.
    Stale(Value),
    /// Structured or string failure payload from the host.
    Failed(Value),
}

/// Built-in reactive lifecycle state for external source commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CommandState {
    Idle,
    Running,
    Succeeded(Value),
    Failed(Value),
}
