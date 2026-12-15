# Yuai

A server-first, isomorphic UI language and portable bytecode VM with explicit input/output ports.

Yuai applications have **zero awareness of HTTP, databases, the DOM, or platform APIs**. The same compiled bytecode bundle (`.ybc`) runs identically on the server (SSR / stateless deltas), in the browser (Wasm hydration), in the terminal (ANSI TUI), and natively on macOS & iOS (SwiftUI via C FFI).

## Highlights

- **First-class UI constructs**: `schema`, `source` (`query`, `stream`, `command` + declarative `invalidates`), `target`, `component` (`property`, `state`, scoped `style`, `fun render`), `<slot />`, `<Form>`, and `when target { ... }` pattern matching.
- **Portable `.ybc` bytecode & `.ysnap` snapshots**: Compact binary bundles and HMAC-SHA256-signable runtime snapshots for instant rematerialization and cross-device handoff.
- **`requires <-> provides` capability checking & auto-fix**: `yuai check --targets web,ios,tui` and `yuai fix --targets web,ios,tui` automatically scope target-specific style rules into `when target` blocks.
- **Multi-platform output drivers**:
  - **Web / Node.js**: Wasm runner (`packages/yuai`) with SSR, stateless deltas, browser DOM kernel, ARIA lowering, and native CSS `@media` lowering.
  - **Terminal (TUI)**: Built-in Unicode/ANSI driver (`yuai render --driver tui`).
  - **macOS & iOS**: Shared SwiftUI driver (`packages/yuai-apple`) linked against `libyuai.a`.
- **Language tooling**: `yuai spec` (language-agnostic Contract Spec JSON), `yuai codegen` (`json`, `crystal`, `ts`, `rust`, `swift`, or `--plugin <cmd>`), `yuai lsp` (JSON-RPC 2.0 Language Server), `yuai dev` (state-preserving hot reload), and `tree-sitter-yuai`.

## Quick Start

```sh
# Run tests
cargo test

# Compile a .yuai file to .ybc + .css + .manifest.json
cargo run -- compile examples/portable-todos.yuai -o target/demo

# Render the exact same .ybc bundle to Terminal (TUI) or HTML
cargo run -- render target/demo/portable-todos.ybc -d examples/todos-fixtures.json --driver tui
cargo run -- render target/demo/portable-todos.ybc -d examples/todos-fixtures.json --driver html

# Check & auto-fix target compatibility
cargo run -- check examples/web-only-card.yuai --targets web,ios,tui
cargo run -- fix examples/web-only-card.yuai --targets web,ios,tui

# Emit language-agnostic Contract Spec JSON or typed provider bindings
cargo run -- spec examples/portable-todos.yuai
cargo run -- codegen examples/portable-todos.yuai --lang crystal
```

See [docs/architecture.md](docs/architecture.md) for the full architecture overview.
