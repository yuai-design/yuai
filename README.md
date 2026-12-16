# Yuai

A meta language for UI powered by a tiny, portable, deterministic bytecode VM (`BUNDLE_VERSION = 11`) with explicit input/output ports.

The same compiled view can run beside native controls, render HTML on a server or resume in browser Wasm. A server-hosted VM can also drive a remote shell through ordered patches and events. The application supplies the transport and a compatible renderer. A matching bundle and `.ysnap` transfer VM state between hosts. Reconnect subscriptions and other external resources on arrival.

Core `yuai` is **completely language- and renderer-agnostic**. It compiles `.yuai` files into compact `.ybc` bytecode bundles (or lossless JSON via `yuai to-json`), emits a structured Contract Spec JSON (`yuai spec`), runs external source codegen plugins (`yuai codegen --plugin <cmd>`), and validates direct native platform components and typed per-component style schemas (`E0101`–`E0106`).

## Ecosystem

Host packages split cleanly into **source packages** (host language runtime + typed bindings) and **target packages** (rendering driver + single-file `.port.yuai` / `.pack.yuai` manifests):

See the [integration matrix](https://yuai-design.github.io/docs/integrations/) for local pairings, driver limitations and remote adapter work. Manifest declarations describe component contracts. Check the driver before relying on a control or semantic mapping.

### Source Packages (Host Languages)
- [`yuai-source-rust`](https://github.com/yuai-design/yuai-source-rust) — Rust native VM bindings & `yuai-codegen-rust`
- [`yuai-source-ts`](https://github.com/yuai-design/yuai-source-ts) — TypeScript/JS Wasm host runtime & `yuai-codegen-ts`
- [`yuai-source-swift`](https://github.com/yuai-design/yuai-source-swift) — Swift C-FFI runtime & `yuai-codegen-swift`
- [`yuai-source-crystal`](https://github.com/yuai-design/yuai-source-crystal) — Crystal C-FFI bindings & `yuai-codegen-crystal`
- [`yuai-source-jvm`](https://github.com/yuai-design/yuai-source-jvm) — Kotlin/JVM runtime & `yuai-codegen-jvm`
- [`yuai-source-go`](https://github.com/yuai-design/yuai-source-go) — Go C-FFI runtime & `yuai-codegen-go`
- [`yuai-source-python`](https://github.com/yuai-design/yuai-source-python) — Python C-FFI runtime & `yuai-codegen-python`
- [`yuai-source-dotnet`](https://github.com/yuai-design/yuai-source-dotnet) — C#/.NET P/Invoke runtime & `yuai-codegen-dotnet`

### Target Packages (Renderers & Manifests)
- [`yuai-target-web`](https://github.com/yuai-design/yuai-target-web) — Browser DOM hydration kernel + `web.port.yuai` (71 HTML5 elements + `module std`)
- [`yuai-target-swiftui`](https://github.com/yuai-design/yuai-target-swiftui) — SwiftUI driver + `ios.port.yuai` & `macos.port.yuai`
- [`yuai-target-compose`](https://github.com/yuai-design/yuai-target-compose) — Jetpack Compose driver + `android.port.yuai` & `material3.pack.yuai`
- [`yuai-target-gtk4`](https://github.com/yuai-design/yuai-target-gtk4) — GTK4 driver + `gtk4.port.yuai` & `adwaita.pack.yuai`
- [`yuai-target-winui`](https://github.com/yuai-design/yuai-target-winui) — WinUI 3 driver + `winui.port.yuai`
- [`yuai-target-gpui`](https://github.com/yuai-design/yuai-target-gpui) — GPUI driver + `gpui.port.yuai`
- [`yuai-target-garnet`](https://github.com/yuai-design/yuai-target-garnet) — Garnet UI driver + `garnet.port.yuai` & `garnet-charts.pack.yuai`
- [`yuai-target-ratatui`](https://github.com/yuai-design/yuai-target-ratatui) — Ratatui terminal driver + `tui.port.yuai`

### Website & Docs
- [`yuai-design.github.io`](https://yuai-design.github.io) — Website, interactive Playground, and docs built with Yuai itself via `yuai build-static` + client-side Wasm hydration.

## Quick Start

```sh
cargo test
cargo run -- compile examples/portable-todos.yuai -o target/demo
cargo run -- to-json ../yuai-target-web/web.port.yuai -o target/web.port.json
cargo run -- build-static examples/portable-todos.yuai -o target/site -d examples/todos-fixtures.json
cargo run -- render target/demo/portable-todos.ybc -d examples/todos-fixtures.json --driver tui
cargo run -- check examples/web-only-card.yuai --targets web,ios,macos,tui
cargo run -- fix examples/web-only-card.yuai --targets web,ios,tui
cargo run -- test examples/portable-todos.yuai
cargo run -- spec examples/portable-todos.yuai
```

See [docs/architecture.md](docs/architecture.md) for the architecture overview.
