export interface Route {
  path: string;
  params?: Record<string, string>;
}

export interface SourceBinding {
  queries?: Record<string, (args: Record<string, unknown>) => unknown | Promise<unknown>>;
  commands?: Record<string, (args: Record<string, unknown>) => unknown | Promise<unknown>>;
}

export interface UserEvent {
  type: "user_event";
  node_id: number;
  event: string;
  payload?: unknown;
}

export interface Patch {
  op:
    | "replace_root"
    | "set_text"
    | "set_attr"
    | "remove_attr"
    | "replace_node"
    | "append_child"
    | "remove_node";
  [key: string]: unknown;
}

export interface YuaiHost {
  css: string;
  manifest: Record<string, unknown>;
  ssr(
    route?: Route,
    options?: { includeSnapshot?: boolean },
  ): Promise<{ html: string; snapshot: Uint8Array; css: string }>;
  handleEvent(
    snapshotBytes: Uint8Array,
    event: UserEvent,
  ): Promise<{
    patches: Patch[];
    commands: Array<{ command_id: number; source: string; command: string; args: Record<string, unknown> }>;
    snapshot: Uint8Array;
    html: string;
  }>;
  hydrate(
    rootEl: HTMLElement,
    snapshotBytes: Uint8Array,
  ): { snapshot(): Uint8Array; destroy(): void };
}

export function compile_source(source: string): Uint8Array;
export function bundle_css(bundleBytes: Uint8Array): string;
export function bundle_manifest(bundleBytes: Uint8Array): string;
export function createHost(
  bundleBytes: Uint8Array,
  sources?: Record<string, SourceBinding>,
): YuaiHost;
