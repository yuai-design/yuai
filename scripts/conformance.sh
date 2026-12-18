#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
INTERNAL="${YUAI_INTERNAL:-$ROOT/yuai/target/debug/yuai-internal}"

if [ ! -x "$INTERNAL" ]; then
  (cd "$ROOT/yuai" && cargo build -q --features internal-tools --bin yuai-internal)
fi

"$INTERNAL" conformance "$ROOT/yuai-target-web/web.port.json" "$ROOT/yuai-target-web/src/dom.mjs" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-gpui/gpui.port.json" "$ROOT/yuai-target-gpui/src/gpui_render.rs" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-swiftui/ios.port.json" "$ROOT/yuai-target-swiftui/Sources/YuaiTargetSwiftUI/YuaiView.swift" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-swiftui/macos.port.json" "$ROOT/yuai-target-swiftui/Sources/YuaiTargetSwiftUI/YuaiView.swift" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-compose/android.port.json" "$ROOT/yuai-target-compose/src/main/kotlin/design/yuai/target/compose/YuaiView.kt" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-compose/material3.pack.json" "$ROOT/yuai-target-compose/src/main/kotlin/design/yuai/target/compose/YuaiView.kt" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-gtk4/gtk4.port.json" "$ROOT/yuai-target-gtk4/src/gtk4_render.rs" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-gtk4/adwaita.pack.json" "$ROOT/yuai-target-gtk4/src/gtk4_render.rs" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-winui/winui.port.json" "$ROOT/yuai-target-winui/src/Yuai.Target.WinUI/YuaiRootView.cs" --strict --min-coverage 100
"$INTERNAL" conformance "$ROOT/yuai-target-ratatui/tui.port.json" "$ROOT/yuai-target-ratatui/src/lib.rs" --strict --min-coverage 100
