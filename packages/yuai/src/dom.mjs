/**
 * Tiny zero-dependency Browser DOM Kernel (~60 LOC).
 * Works identically in Thin-Kernel (server-driven delta) mode and Client Wasm mode.
 */

const PRIMITIVE_TAG_MAP = {
  Box: ["div", null],
  Column: ["div", "display: flex; flex-direction: column"],
  Row: ["div", "display: flex; flex-direction: row"],
  Heading: ["h1", null],
  Text: ["p", null],
  Button: ["button", null],
  Input: ["input", null],
  Form: ["form", null],
  List: ["ul", null],
  Item: ["li", null],
};

export function createDomNode(node) {
  if (node.kind === "text") {
    const span = document.createElement("span");
    span.setAttribute("data-y", String(node.id));
    span.textContent = node.text;
    return span;
  }
  const [htmlTag, defaultStyle] = PRIMITIVE_TAG_MAP[node.tag] || [node.tag, null];
  const el = document.createElement(htmlTag);
  el.setAttribute("data-y", String(node.id));
  if (node.events && node.events.length > 0) {
    el.setAttribute("data-y-on", node.events.join(","));
  }
  if (node.style_id) {
    el.classList.add(node.style_id);
  }
  if (defaultStyle) {
    el.setAttribute("style", defaultStyle);
  }
  for (const [k, v] of Object.entries(node.style_props || {})) {
    el.style.setProperty(`--y-${k}`, v);
  }
  for (const [k, v] of Object.entries(node.attrs || {})) {
    const htmlAttr =
      k === "a11y-role"
        ? "role"
        : k === "a11y-label"
          ? "aria-label"
          : k === "a11y-hint"
            ? "aria-description"
            : k === "a11y-live"
              ? "aria-live"
              : k;
    el.setAttribute(htmlAttr, v);
  }
  for (const child of node.children || []) {
    el.appendChild(createDomNode(child));
  }
  return el;
}

export function applyPatches(rootEl, patches) {
  const find = (id) => rootEl.querySelector(`[data-y="${id}"]`);

  for (const patch of patches) {
    switch (patch.op) {
      case "replace_root": {
        rootEl.innerHTML = "";
        for (const node of patch.nodes) {
          rootEl.appendChild(createDomNode(node));
        }
        break;
      }
      case "set_text": {
        const el = find(patch.node_id);
        if (el) el.textContent = patch.text;
        break;
      }
      case "set_attr": {
        const el = find(patch.node_id);
        if (el) {
          el.setAttribute(patch.name, patch.value);
          if (patch.name === "value" && "value" in el) {
            el.value = patch.value;
          }
        }
        break;
      }
      case "remove_attr": {
        const el = find(patch.node_id);
        if (el) el.removeAttribute(patch.name);
        break;
      }
      case "set_style_prop": {
        const el = find(patch.node_id);
        if (el) el.style.setProperty(`--y-${patch.name}`, patch.value);
        break;
      }
      case "remove_style_prop": {
        const el = find(patch.node_id);
        if (el) el.style.removeProperty(`--y-${patch.name}`);
        break;
      }
      case "replace_node": {
        const el = find(patch.node_id);
        if (el && el.parentNode) {
          el.parentNode.replaceChild(createDomNode(patch.node), el);
        }
        break;
      }
      case "append_child": {
        const parent = find(patch.parent_id);
        if (parent) parent.appendChild(createDomNode(patch.node));
        break;
      }
      case "remove_node": {
        const el = find(patch.node_id);
        if (el && el.parentNode) el.parentNode.removeChild(el);
        break;
      }
    }
  }
}

export function bindEvents(rootEl, onUserEvent) {
  const handle = (eventName) => (domEvent) => {
    const target = domEvent.target?.closest?.("[data-y-on]");
    if (!target || !rootEl.contains(target)) return;
    const allowed = (target.getAttribute("data-y-on") || "").split(",");
    if (!allowed.includes(eventName)) return;

    const nodeId = Number(target.getAttribute("data-y"));
    let payload = null;
    if (eventName === "input") {
      payload = target.value ?? "";
    } else if (eventName === "submit") {
      domEvent.preventDefault();
      payload = Object.fromEntries(new FormData(target).entries());
    }

    onUserEvent({
      type: "user_event",
      node_id: nodeId,
      event: eventName,
      payload,
    });
  };

  const listeners = [
    ["click", handle("click")],
    ["input", handle("input")],
    ["submit", handle("submit")],
  ];
  for (const [name, fn] of listeners) {
    rootEl.addEventListener(name, fn);
  }
  return () => {
    for (const [name, fn] of listeners) {
      rootEl.removeEventListener(name, fn);
    }
  };
}
