#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
YUAI="${YUAI:-$ROOT/yuai/target/debug/yuai}"

if [ ! -x "$YUAI" ]; then
  (cd "$ROOT/yuai" && cargo build -q --bin yuai)
fi

"$YUAI" conformance "$ROOT/yuai-target-web/web.port.json" "$ROOT/yuai-target-web/src/dom.mjs" --strict --min-coverage 100
"$YUAI" conformance "$ROOT/yuai-target-gpui/gpui.port.json" "$ROOT/yuai-target-gpui/src/gpui_render.rs" --strict --min-coverage 100
"$YUAI" conformance "$ROOT/yuai-target-swiftui/ios.port.json" "$ROOT/yuai-target-swiftui/Sources/YuaiTargetSwiftUI/YuaiView.swift" --strict --min-coverage 55
"$YUAI" conformance "$ROOT/yuai-target-compose/android.port.json" "$ROOT/yuai-target-compose/src/main/kotlin/design/yuai/target/compose/YuaiView.kt" --strict --min-coverage 45
"$YUAI" conformance "$ROOT/yuai-target-compose/material3.pack.json" "$ROOT/yuai-target-compose/src/main/kotlin/design/yuai/target/compose/YuaiView.kt" --strict --min-coverage 25
"$YUAI" conformance "$ROOT/yuai-target-gtk4/gtk4.port.json" "$ROOT/yuai-target-gtk4/src/gtk4_render.rs" --strict
"$YUAI" conformance "$ROOT/yuai-target-winui/winui.port.json" "$ROOT/yuai-target-winui/src/Yuai.Target.WinUI/YuaiRootView.cs" --strict
"$YUAI" conformance "$ROOT/yuai-target-ratatui/tui.port.json" "$ROOT/yuai-target-ratatui/src/lib.rs" --strict
