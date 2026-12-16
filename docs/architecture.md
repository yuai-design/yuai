# Yuai Architecture & Design Specification

Yuai is a **meta language for UI** and a tiny, deterministic bytecode VM (`BUNDLE_VERSION = 11`) designed for cross-platform, server-rendered, and native UI with strict I/O isolation.

## 1. Core Principle: UI as a Pure Reactive Transducer

A Yuai application has **zero awareness of HTTP, databases, the DOM, or native OS APIs**. It communicates with its host exclusively through typed Input and Output Ports:

```text
  INPUT PORTS                                           OUTPUT PORTS
  ───────────                                           ────────────
  • DataResult / StreamDelta (queries & streams) ──┐       ┌──▶  • UI Patches (HTML / DOM / Native)
  • UserEvent / HostEvent (UI & shortcuts)       ──┼─▶ VM ─┼──▶  • Demand Ops (Subscribe / Refresh / Unsubscribe)
  • CommandResult (mutation acks)                ──┤       ├──▶  • Command Invocations (side-effect intents)
  • RouteChanged / TargetChanged                 ──┘       └──▶  • Listener & Navigation Intents
```

With the same bundle, initial route, target and ordered inputs, the VM produces deterministic batches. Replaying a session includes provider replies. A different device profile can select a different branch.

## 2. Universal VM + Bytecode + Lossless JSON

Instead of compiling each app to its own Wasm or native binary:
- The **Yuai Compiler** (`yuai compile`) compiles `.yuai` source into:
  - `app.ybc` — compact `postcard` binary bytecode bundle (schemas, enums, themes, styles, stores, functions, components, ports/packs, tests).
  - `app.css` — statically extracted scoped stylesheet with native `@media` lowering.
  - `app.manifest.json` — summary manifest for host tooling.
- `yuai to-json` exports **any** `.yuai` file (app, module, `.port.yuai`, or `.pack.yuai`) or `.ybc` bundle to lossless JSON so external tools and drivers can read only the fields they need without parsing Yuai.
- Rust accepts full bundle JSON through `Bundle::from_json`. C and Wasm constructors take binary bundles. Use `yuai spec` for the version 2 binding contract and `yuai to-json --port-only` for a single port schema. A schema-only export omits executable adapters.

## 3. Direct-Binding Target Manifests, Add-On Packs & `yuai:*` Protocols

- **Direct Platform Surfaces (`.port.yuai`)**: Every target ships a single-file `.port.yuai` manifest (plus companion `.port.json`) declaring its **real native components** (including lowercase elements like `<web::img />`, `<web::div />`, `<gpui::div />`, and PascalCase native views like `<gtk4::Box />`, `<ios::VStack />`, `<android::Column />`, `<winui::StackPanel />`, `<tui::Block />`), `global property`/`global event` contracts, semantic `protocols`, typed `style_type` value grammars (`dimension(...)`, `number(min..max)`, `color`, enum unions), reusable `style_group` blocks, and portable `module std` adapters.
- **Add-On Library Packs (`.pack.yuai`)**: UI frameworks and widget libraries ship as `pack <name> for <target>` (e.g., `adwaita` for `gtk4`, `material3` for `android`, `garnet_charts` for `garnet`) and attach via `[targets.<name>]` (`base = ...`, `packs = [...]`) in `yuai.toml`. Guard pack-only UI with `when target { pack(adwaita) => ... }`.
- **Target Sovereignty vs. `yuai:*` Semantic Protocols**: Unprefixed attributes, props, events, and styles are 100% owned by the target. Language-owned cross-platform semantics (`yuai:role`, `yuai:label`, `yuai:hint`, `yuai:live`, `yuai:expanded`, `yuai:selected`, `yuai:disabled`, `yuai:test-id`, `yuai:tooltip`, `yuai:autofocus`, `yuai:focus-trap`, `yuai:key`) are validated by Yuai across every target and need driver-specific mappings. The web focus-trap attribute is a marker. Some native drivers still read legacy accessibility keys.
- **Static Compatibility Checking (`yuai check` / `yuai lsp`)**:
  - `E0101` — Precompiled bundle `requires` gap against a target port.
  - `E0102` / `E0103` — Style property unsupported on active target(s).
  - `E0104` — Target or pack component used outside a matching `when target` (`port(...)` / `pack(...)`) guard.
  - `E0105` — Style property invalid on that specific component (e.g. `object-fit` on `web::div`).
  - `E0106` — Static style value violates the property's `StyleValueSchema` on that target (e.g. `border-style: dotted` on `gpui`, `padding: 2rem` on `gtk4`, `opacity: 1.5`).
  - Inactive `when target` arms are pruned when compiling/checking a target subset so unloaded platform manifests are not required.

## 4. Host ABI (4 Core Operations)

```text
init(bundle, route, target)  -> (vm, OutputBatch)
restore(bundle, snapshot)    -> vm
dispatch(vm, InputEvent)     -> OutputBatch
snapshot(vm)                 -> Bytes (.ysnap, optional HMAC-SHA256 signing)
```

### Execution modes

- **Local execution.** Bind a Rust or C-backed host to native controls, or load the browser Wasm build. Explicitly advertise supported packs on the runtime target. Keep the driver’s implemented controls and the selected manifest in sync.
- **Web SSR.** Resolve request data with the VM and emit HTML and CSS. The static CLI uses fixtures and embeds an unsigned snapshot. Publish only public data.
- **Remote UI.** Keep a VM per session or restore a verified snapshot for each interaction. The application supplies authorization, ordered transport, reconnect behavior and a patch or tree adapter. The current SwiftUI and Compose roots expect local hosts.
- **Handoff.** Restore with the matching bundle. The VM rebuilds handlers and dependency information. Existing DOM nodes can stay mounted. Reconnect subscriptions, listeners and buffers in the receiving host and settle pending commands separately. Signing authenticates bytes but does not encrypt them or prevent replay.

Unmount cleanup releases unused instance state and node identities. Cached demands and unbounded stream collections can still grow. Measure snapshot sizes and prefer bounded windows for long-running feeds.

See the [wire protocol](https://yuai-design.github.io/docs/wire/) and [integration recipes](https://yuai-design.github.io/docs/providers/).

## 5. Language Constructs

- `schema Name { field: Type, ... }` & `enum Name { Variant, ... }` — Typed data shapes exchanged across ports with exhaustiveness checking in `when`.
- `source Name { query ...; stream ...; command ... invalidates [...] }` — External data contracts with demand-tracked `Pending | Ready(T) | Stale(T) | Failed(E)` values and stream combinators (`.latest()`, `.collect()`, `.window(N)`, `.keyed("id")`, `.fold(init, (acc, x) => ...)`).
- `store Name { signal ...; signal x => ...; fun action(...) { ... } }` — Deterministic shared reactive stores.
- `theme { token: value; when target { ... } }` & `style name(...) { ...; when target { ... }; when state { ... } }` — Design tokens and scoped, parameterized, target-adaptive styles.
- `port name { ... }` & `pack name for target { ... }` — Direct-binding target and pack manifests.
- `component Name { property ...; signal ...; event ...; fun ...; style ...; fun render { ... } }` — Composable UI components with default & named `<Slot>`s, `<Host onShortcut(...)={...} />` ambient listeners, and pure helper functions.
- `test "name" { render ...; provide ...; click ...; expect ...; expect_renders <= N }` — First-class deterministic VM tests executed via `yuai test`.
