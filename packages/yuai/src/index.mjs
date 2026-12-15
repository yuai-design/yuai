import { createRequire } from "node:module";
import { applyPatches, bindEvents } from "./dom.mjs";

const require = createRequire(import.meta.url);
const wasm = require("../pkg/yuai.js");

export { applyPatches, bindEvents };
export const {
  YuaiVm,
  compile_source,
  bundle_css,
  bundle_manifest,
  sign_snapshot,
  verify_snapshot,
} = wasm;

/**
 * Create a Yuai host bound to external data sources.
 *
 * `sources` maps SourceName -> { queries: { queryName(args) }, commands: { cmdName(args) } }.
 * The exact same API powers Node.js SSR, stateless server delta endpoints, and client hydration.
 */
export function createHost(bundleBytes, sources = {}) {
  const css = wasm.bundle_css(bundleBytes);
  const manifest = JSON.parse(wasm.bundle_manifest(bundleBytes));

  async function resolveStep(vm, initialBatch, maxRounds = 8) {
    let batch = initialBatch;
    const allPatches = [...batch.patches];
    const allCommands = [...batch.commands];

    for (let round = 0; round < maxRounds; round++) {
      // 1. Execute any outbound commands first
      if (batch.commands.length > 0) {
        const cmdResults = await Promise.all(
          batch.commands.map(async (cmd) => {
            const fn = sources?.[cmd.source]?.commands?.[cmd.command];
            if (!fn) {
              return { command_id: cmd.command_id, ok: false, value: `Unbound command ${cmd.source}.${cmd.command}` };
            }
            try {
              const value = await fn(cmd.args);
              return { command_id: cmd.command_id, ok: true, value: value ?? null };
            } catch (err) {
              return { command_id: cmd.command_id, ok: false, value: String(err) };
            }
          }),
        );
        for (const res of cmdResults) {
          batch = JSON.parse(
            vm.dispatch(JSON.stringify({ type: "command_result", ...res })),
          );
          allPatches.push(...batch.patches);
          allCommands.push(...batch.commands);
        }
      }

      // 2. Resolve any newly subscribed or invalidated/refreshed demands in parallel
      const subs = batch.demands.filter((d) => d.op === "subscribe" || d.op === "refresh");
      if (subs.length === 0) break;

      const results = await Promise.all(
        subs.map(async (sub) => {
          const isStream = sub.kind === "stream";
          const fn = isStream
            ? sources?.[sub.source]?.streams?.[sub.query] || sources?.[sub.source]?.queries?.[sub.query]
            : sources?.[sub.source]?.queries?.[sub.query];
          if (!fn) {
            return { demand_id: sub.demand_id, ok: false, value: `Unbound ${sub.kind || "query"} ${sub.source}.${sub.query}` };
          }
          try {
            const value = await fn(sub.args);
            return { demand_id: sub.demand_id, ok: true, value: value ?? null };
          } catch (err) {
            return { demand_id: sub.demand_id, ok: false, value: String(err) };
          }
        }),
      );

      let nextBatch = { patches: [], demands: [], commands: [] };
      for (const res of results) {
        const stepOut = JSON.parse(
          vm.dispatch(JSON.stringify({ type: "data_result", ...res })),
        );
        nextBatch.patches.push(...stepOut.patches);
        nextBatch.demands.push(...stepOut.demands);
        nextBatch.commands.push(...stepOut.commands);
      }

      allPatches.push(...nextBatch.patches);
      allCommands.push(...nextBatch.commands);
      batch = nextBatch;
    }

    return { patches: allPatches, commands: allCommands };
  }

  return {
    css,
    manifest,

    /** Server-Side Render: boots VM, resolves demands in parallel, returns HTML + snapshot. */
    async ssr(route = { path: "/", params: {} }, { includeSnapshot = true } = {}) {
      const vm = new wasm.YuaiVm(bundleBytes, JSON.stringify(route));
      const initOut = JSON.parse(vm.take_initial_output());
      await resolveStep(vm, initOut);
      const html = vm.render_ssr_fragment(includeSnapshot);
      const snapshot = vm.snapshot();
      vm.free();
      return { html, snapshot, css };
    },

    /** Stateless Server Delta: rematerializes VM from snapshot, handles event, returns patches + new snapshot. */
    async handleEvent(snapshotBytes, event) {
      const vm = wasm.YuaiVm.restore(bundleBytes, snapshotBytes);
      const firstBatch = JSON.parse(vm.dispatch(JSON.stringify(event)));
      const { patches, commands } = await resolveStep(vm, firstBatch);
      const html = vm.render_html();
      const snapshot = vm.snapshot();
      vm.free();
      return { patches, commands, snapshot, html };
    },

    /** Browser Hydration: restores VM from SSR snapshot and attaches live DOM event bindings. */
    hydrate(rootEl, snapshotBytes) {
      const vm = wasm.YuaiVm.restore(bundleBytes, snapshotBytes);
      const unbind = bindEvents(rootEl, async (userEvent) => {
        const firstBatch = JSON.parse(vm.dispatch(JSON.stringify(userEvent)));
        const { patches } = await resolveStep(vm, firstBatch);
        applyPatches(rootEl, patches);
      });
      return {
        snapshot: () => vm.snapshot(),
        destroy: () => {
          unbind();
          vm.free();
        },
      };
    },
  };
}
