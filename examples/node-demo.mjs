import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { compile_source, createHost } from "../packages/yuai/src/index.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const source = fs.readFileSync(path.join(__dirname, "todos.yuai"), "utf8");

// 1. Compile .yuai -> .ybc bytecode bundle via Wasm
const bundleBytes = compile_source(source);
console.log(`Compiled todos.yuai -> ${bundleBytes.length} bytes (.ybc)`);

// 2. Provide an external data source (could be Postgres, REST, GraphQL, or in-memory)
const db = [
  { id: 1, title: "Design Yuai ports", done: true },
  { id: 2, title: "Build Rust bytecode VM", done: true },
  { id: 3, title: "Run in Node.js via Wasm", done: false },
];

const host = createHost(bundleBytes, {
  Todos: {
    queries: {
      list({ filter = "" }) {
        const q = String(filter).toLowerCase();
        return db.filter((t) => t.title.toLowerCase().includes(q));
      },
    },
    commands: {
      toggle({ id }) {
        const todo = db.find((t) => t.id === id);
        if (todo) todo.done = !todo.done;
        return todo;
      },
    },
  },
});

// 3. Server-Side Render
const ssr = await host.ssr({ path: "/" });
console.log("\n--- SSR HTML ---");
console.log(ssr.html);
console.log(`Snapshot size: ${ssr.snapshot.length} bytes`);

// 4. Stateless Server Delta: rematerialize VM from snapshot & dispatch an onInput event
const inputMatch = ssr.html.match(/<input data-y="(\d+)"/);
const inputId = Number(inputMatch[1]);

const delta = await host.handleEvent(ssr.snapshot, {
  type: "user_event",
  node_id: inputId,
  event: "input",
  payload: "Wasm",
});

console.log("\n--- Stateless Delta Patches (filter='Wasm') ---");
console.log(JSON.stringify(delta.patches, null, 2));
console.log("\n--- Updated HTML ---");
console.log(delta.html);
console.log(`New snapshot size: ${delta.snapshot.length} bytes`);
