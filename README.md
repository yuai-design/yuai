# Yuai

A server-first, isomorphic UI language and portable bytecode VM with explicit input/output ports.

Core `yuai` is **completely language-agnostic**—it has zero awareness of HTTP, databases, the DOM, or host/target programming languages. It compiles `.yuai` files into compact `.ybc` bytecode bundles, emits a structured Contract Spec JSON (`yuai spec`), and supports external codegen plugins (`yuai codegen --plugin <cmd>`).

## Ecosystem

- [`yuai-ts`](https://github.com/yuai-design/yuai-ts) — TypeScript/JavaScript Wasm host runtime, browser DOM hydration kernel, and `yuai-codegen-ts` plugin.
- [`yuai-swift`](https://github.com/yuai-design/yuai-swift) — Native macOS & iOS SwiftUI driver (`libyuai.a` C FFI) and `yuai-codegen-swift` plugin.
- [`yuai-crystal`](https://github.com/yuai-design/yuai-crystal) — Crystal C-FFI bindings and `yuai-codegen-crystal` plugin.
- [`yuai-rust`](https://github.com/yuai-design/yuai-rust) — Rust typed source provider codegen plugin (`yuai-codegen-rust`).
- [`yuai-design.github.io`](https://yuai-design.github.io) — Org website built with Yuai itself via `yuai build-static` + client-side Wasm hydration.

## Quick Start

```sh
cargo test
cargo run -- compile examples/portable-todos.yuai -o target/demo
cargo run -- build-static examples/portable-todos.yuai -o target/site -d examples/todos-fixtures.json
cargo run -- render target/demo/portable-todos.ybc -d examples/todos-fixtures.json --driver tui
cargo run -- check examples/web-only-card.yuai --targets web,ios,tui
cargo run -- fix examples/web-only-card.yuai --targets web,ios,tui
cargo run -- spec examples/portable-todos.yuai
```

See [docs/architecture.md](docs/architecture.md) for the architecture overview.
