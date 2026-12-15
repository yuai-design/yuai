# Yuai Architecture & Design Specification (v0.1)

Yuai is a UI language and tiny portable bytecode VM designed for **server-rendered and isomorphic UI** with strict I/O isolation.

## 1. Core Principle: UI as a Pure Reactive Transducer

A Yuai application has **zero awareness of HTTP, databases, the DOM, or timers**. It communicates with its host exclusively through typed Input and Output Ports:

```text
  INPUT PORTS                                           OUTPUT PORTS
  ───────────                                           ────────────
  • DataResult (query/stream payloads)  ──┐       ┌──▶  • UI Patches (HTML / Deltas / DOM)
  • UserEvent (typed UI events)         ──┼─▶ VM ─┼──▶  • Demand Ops (Subscribe / Unsubscribe)
  • CommandResult (mutation acks)       ──┤       ├──▶  • Command Invocations (side-effect intents)
  • RouteChanged / Env                  ──┘       └──▶  • Navigation Intents
```

Because the VM is pure and sandboxed, the **exact same bytecode bundle (`.ybc`) and Wasm VM (`yuai-vm.wasm`)** run identically on the server (Rust, Node.js, Edge Workers) and in the browser. Only the host port bindings change.

## 2. Universal VM + App Bytecode

Instead of compiling each app to its own Wasm binary:
- The **Yuai Compiler** (`yuai compile`) compiles `.yuai` source into:
  - `app.ybc` — compact binary bytecode bundle (schemas, templates, bytecode, scoped CSS).
  - `app.css` — statically extracted scoped stylesheet.
  - `app.manifest.json` — typed port manifest for host bindings.
- The **Yuai VM** (`yuai-vm`) executes any `.ybc` bundle natively (Rust) or via Wasm (`wasm-bindgen` for Node.js & Browsers).

## 3. Host ABI (4 Core Operations)

```text
init(bundle, route, env)     -> (vm, OutputBatch)
restore(bundle, snapshot)    -> vm
dispatch(vm, InputEvent)     -> OutputBatch
snapshot(vm)                 -> Bytes (.ysnap)
```

### Execution Modes Supported by One ABI
1. **Static SSR**: Host calls `init`, resolves `demands` in parallel (direct DB/service calls), feeds `DataResult`s via `dispatch` until settled, renders HTML + embeds serialized snapshot.
2. **Stateless Server Deltas (HTMX-style)**: Host receives `(snapshot, UserEvent)`, calls `restore` → `dispatch` → returns `(new_snapshot, patches)` to a tiny browser DOM kernel.
3. **Stateful Server Live (LiveView-style)**: Host keeps the VM alive in memory per WebSocket/SSE connection.
4. **Browser Hydration / Takeover**: Browser boots `yuai-vm.wasm`, calls `restore(bundle, embedded_snapshot)`, and binds DOM events locally—zero re-render, zero double-fetch.

## 4. Language Constructs (v0.1 Subset)

- `schema Name { field: Type, ... }` — Data shapes exchanged across ports.
- `source Name { query ...; command ... }` — External data contracts; queries automatically generate demand-tracked `Pending | Ready(T) | Failed(E)` reactive values.
- `component Name { property ...; state ...; style ... { ... }; fun render { ... } }` — First-class UI components with compile-time scoped styles and serializable event intents (`onClick`, `onInput`, `onSubmit`).
