// State saved with the session besides parameters: the editor's own state and the plugin
// data the DSP also sees.
import type { StoreApi } from "zustand/vanilla";

import { reconcile } from "../reconcile";
import type { PluginCalls } from "./calls";
import type { HistoryRecorder } from "./history";
import type { NovaClient, NovaState } from "./types";

export type SessionState = Pick<NovaClient, "setData" | "setEditorState">;

const sameJson = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export function createSessionState(
  store: StoreApi<NovaState>,
  calls: PluginCalls,
  recorder: HistoryRecorder,
): SessionState {
  return {
    setData(patch) {
      const current = store.getState().data;
      // What the patch replaces, so undo can put it back (a missing key comes back as a
      // deletion).
      const before: Record<string, unknown> = {};
      for (const key of Object.keys(patch)) before[key] = key in current ? current[key] : null;
      if (Object.keys(patch).some((key) => !sameJson(before[key], patch[key] ?? null))) {
        recorder.data(before, { ...patch });
      }
      const next: Record<string, unknown> = { ...current };
      for (const [key, value] of Object.entries(patch)) {
        if (value === null) delete next[key];
        else next[key] = value;
      }
      const data = reconcile(current, next);
      if (data !== current) store.setState({ data });
      void calls.notify("nova.data.set", { patch });
    },
    setEditorState(patch) {
      const current = store.getState().editorState;
      const next = reconcile(current, { ...current, ...patch });
      if (next !== current) store.setState({ editorState: next });
      void calls.notify("nova.editorState.set", { state: next });
    },
  };
}
