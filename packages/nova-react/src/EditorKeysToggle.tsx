// The editor's own version of REAPER's per-plug-in "Send all keyboard input to plug-in".
import { reportFailure } from "@freqlab/nova-core";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import { useKeyboard, useNova } from "./context";
import { EDITOR_KEYS_CHORD } from "./keyboard";
import { withClass } from "./class-name";

const isMac = () => typeof navigator !== "undefined" && navigator.platform.includes("Mac");

/** A chord as people read it on this platform: "⌘⇧E" on macOS, "Ctrl+Shift+E" elsewhere. */
export function chordLabel(chord: string): string {
  const mac = isMac();
  const parts = chord.split("+").map((part) => part.trim());
  const key = (parts.pop() ?? "").replace(/^Key/, "");
  const names: Record<string, [string, string]> = {
    mod: ["⌘", "Ctrl"],
    primary: ["⌘", "Ctrl"],
    meta: ["⌘", "Win"],
    ctrl: ["⌃", "Ctrl"],
    alt: ["⌥", "Alt"],
    shift: ["⇧", "Shift"],
  };
  const mods = parts.map((part) => names[part.toLowerCase()]?.[mac ? 0 : 1] ?? part);
  return mac ? `${mods.join("")}${key.toUpperCase()}` : [...mods, key.toUpperCase()].join("+");
}

/**
 * Hands the keyboard to the editor until Escape or focus leaves it (the same as the
 * editor-keys chord, `EDITOR_KEYS_CHORD`). With `persist`, it switches this instance's saved
 * keyboard mode between "host" and "editor" instead, kept with the session: a "send keys to
 * the plugin" preference.
 */
export function EditorKeysToggle({
  persist = false,
  label = "Keys",
  chord = EDITOR_KEYS_CHORD,
  className,
}: {
  persist?: boolean;
  label?: string;
  /** The chord to show in the tooltip; match `editorKeysChord` if you changed it. */
  chord?: string | null;
  className?: string;
}) {
  const client = useNova();
  const keyboard = useKeyboard();
  const { mode, editorKeys } = useStore(
    client.store,
    useShallow((state) => ({ mode: state.keyboardMode, editorKeys: state.editorKeys })),
  );
  const on = mode === "editor" || (!persist && editorKeys);
  const shortcut = chord ? ` (${chordLabel(chord)})` : "";
  const title = persist
    ? on
      ? "The editor keeps the keyboard; click to send keys to the host"
      : "Send keys to the editor, not the host"
    : mode === "editor"
      ? "The editor keeps the keyboard (editor mode)"
      : on
        ? "The editor has the keyboard; Escape gives it back to the host"
        : `Give the keyboard to the editor${shortcut}`;
  return (
    <button
      type="button"
      className={withClass("nova-keys-toggle", className)}
      aria-pressed={on}
      aria-keyshortcuts={!persist && chord ? chord.replace(/\bMod\b/i, isMac() ? "Meta" : "Control") : undefined}
      disabled={!persist && mode !== "host"}
      title={title}
      onClick={() => {
        if (persist) {
          keyboard
            .apply(mode === "editor" ? "host" : "editor")
            .catch((error: unknown) => reportFailure("switching the keyboard mode", error));
        } else {
          void keyboard.setEditorKeys(!editorKeys);
        }
      }}
    >
      {label}
    </button>
  );
}
