// Factory and user presets, and whole-state export and import for A/B comparison.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import type { GeneratedBindings } from "../types";
import type { ParamSync } from "./params";
import type { NovaClient, UserPreset } from "./types";

export type Presets = Pick<
  NovaClient,
  | "presets"
  | "loadPreset"
  | "listUserPresets"
  | "saveUserPreset"
  | "loadUserPreset"
  | "deleteUserPreset"
  | "exportState"
  | "importState"
>;

export function createPresets(options: {
  bindings: GeneratedBindings;
  runtime: FrontendRuntime;
  params: ParamSync;
}): Presets {
  const { bindings, runtime, params } = options;
  return {
    presets: bindings.presets ?? [],
    async loadPreset(key) {
      // The plugin records it as the current preset and pushes the editor state.
      await params.replacingState(() => runtime.invoke("nova.presets.load", { key }));
    },
    listUserPresets: () => runtime.invoke<{ presets: UserPreset[]; folder: string | null }>("nova.presets.user.list"),
    async saveUserPreset(name, options = {}) {
      // Coalesced edits first, so the preset has them.
      params.flush();
      const response = await runtime.invoke<{ path: string }>("nova.presets.user.save", {
        name,
        category: options.category ?? "",
        path: options.path ?? null,
      });
      return response.path;
    },
    async loadUserPreset(path) {
      const response = await params.replacingState(() =>
        runtime.invoke<{ name: string }>("nova.presets.user.load", { path }),
      );
      return response.name;
    },
    async deleteUserPreset(path) {
      await runtime.invoke("nova.presets.user.delete", { path });
    },
    async exportState() {
      params.flush();
      const response = await runtime.invoke<{ state: unknown }>("nova.state.export");
      return response.state;
    },
    async importState(state) {
      await params.replacingState(() => runtime.invoke("nova.state.import", { state }));
    },
  };
}
