// The editor's keyboard: the host's keyboard mode, text focus and the key chords the UI
// claims from the host.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";
import type { StoreApi } from "zustand/vanilla";

import type { PluginCalls } from "./calls";
import type { NovaClient, NovaState } from "./types";

export type Keyboard = {
  readonly api: Pick<NovaClient, "setKeyboardMode" | "setTextFocus" | "setEditorKeys" | "claimKeys">;
  /** Gives every claimed chord back to the host. */
  dispose: () => void;
};

export function createKeyboard(store: StoreApi<NovaState>, runtime: FrontendRuntime, calls: PluginCalls): Keyboard {
  // Claims from every component, combined.
  const claims = new Map<symbol, readonly string[]>();
  const pushClaims = () => {
    const chords = [...new Set([...claims.values()].flat())];
    void calls.notify("nova.keyboard.capture", { chords });
  };

  const api: Keyboard["api"] = {
    async setKeyboardMode(mode, textFocused) {
      const response = await runtime.invoke<{ mode: NovaState["keyboardMode"] }>("nova.keyboard.mode", {
        mode,
        textFocused,
      });
      store.setState({ keyboardMode: response.mode });
      return response.mode;
    },
    setTextFocus(focused) {
      void calls.notify("nova.keyboard.textFocus", { focused });
    },
    async setEditorKeys(on) {
      if (store.getState().editorKeys === on) return;
      store.setState({ editorKeys: on });
      await calls.notify("nova.keyboard.editorKeys", { on });
    },
    claimKeys(chords) {
      const owner = Symbol("keys");
      claims.set(owner, chords);
      pushClaims();
      return () => {
        if (claims.delete(owner)) pushClaims();
      };
    },
  };

  return {
    api,
    dispose() {
      if (claims.size === 0) return;
      claims.clear();
      pushClaims();
    },
  };
}
