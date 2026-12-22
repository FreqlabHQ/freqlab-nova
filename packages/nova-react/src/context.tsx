import { reportAs, type NovaClient } from "@freqlab/nova-core";
import { installNativeCursorBridge } from "@freqlab/nova-frontend-runtime";
import { createContext, useContext, useEffect, useLayoutEffect, useMemo, type ReactNode } from "react";

import { ControlTracker } from "./control-map";
import { KeyboardController } from "./keyboard";

type NovaContextValue = { client: NovaClient; keyboard: KeyboardController; controls: ControlTracker };

const NovaContext = createContext<NovaContextValue | undefined>(undefined);

/** `NovaProvider` props. */
export type NovaProviderProps = {
  /** The page's connection (`mountNovaEditor` makes it; `connectNova` otherwise). Whoever
   * made it disposes it. */
  client: NovaClient;
  /** The chord that hands the keyboard to the editor in host mode (default
   * `EDITOR_KEYS_CHORD`, "Mod+Shift+E"), or `null` for none. */
  editorKeysChord?: string | null;
  children: ReactNode;
};

/**
 * Gives the editor its client, installs host key routing, applies the saved keyboard mode,
 * tells the host which parameter each control edits (`ControlTracker`) and, in hosts that
 * need it, has the plugin set the page's cursors. Put it at the root of the editor.
 * Everything it installs is removed when it unmounts.
 */
export function NovaProvider({ client, editorKeysChord, children }: NovaProviderProps) {
  // Both are inert until started, so a render React repeats or discards leaves nothing behind.
  const value = useMemo(
    () => ({
      client,
      keyboard: new KeyboardController(client, { editorKeysChord }),
      controls: new ControlTracker(client),
    }),
    [client, editorKeysChord],
  );

  // A layout effect: key routing has to be listening before the listeners that
  // components add in their own effects (the frontend runtime's IME isolation sees keys
  // first), and a parent's layout effect runs before any child's effect.
  useLayoutEffect(() => {
    const { keyboard, controls } = value;
    let cancelled = false;
    keyboard.start();
    client.ready.then(
      () => {
        if (cancelled) return;
        keyboard.apply(client.store.getState().keyboardMode).catch(reportAs("applying the keyboard mode"));
        // Only a plugin's host asks about controls, and only VST3 hosts ask where they are.
        if (client.isNative) {
          controls.start({ layout: client.store.getState().runtime?.pluginFormat === "vst3" });
        }
      },
      // A failed connection is in the store (`useNovaReady().error`).
      () => undefined,
    );
    return () => {
      cancelled = true;
      controls.stop();
      keyboard.stop();
    };
  }, [client, value]);

  // Some hosts don't show the cursors the page's CSS asks for; in those the plugin sets
  // them natively. The plugin says whether its host is one (`nativeCursorBridge`).
  useEffect(() => {
    if (!client.isNative) return undefined;
    const onError = reportAs("reading the runtime context");
    return installNativeCursorBridge({ runtime: client.runtime, onError }).dispose;
  }, [client]);

  return <NovaContext.Provider value={value}>{children}</NovaContext.Provider>;
}

export function useNovaContext(): NovaContextValue {
  const value = useContext(NovaContext);
  if (!value) throw new Error("Nova hooks must be used inside <NovaProvider>");
  return value;
}

/** The editor's client, from the enclosing `NovaProvider`; throws outside one. */
export function useNova(): NovaClient {
  return useNovaContext().client;
}

/** The editor's `KeyboardController`, from the enclosing `NovaProvider`: for switching the
 * keyboard mode or handing keys to the editor. Throws outside a provider. */
export function useKeyboard(): KeyboardController {
  return useNovaContext().keyboard;
}
