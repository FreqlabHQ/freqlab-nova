// Typed-value entry, shared by Knob, NumberField and ParamPanel so they agree on the
// rules: the draft starts from the parameter's whole text (units included: "1.80 kHz"
// read back without its unit would be 1.8 Hz); Enter or blur commits, Escape cancels;
// an empty or unchanged draft sets nothing (clicking in and out mustn't round 1803 Hz to
// the 1800 its text shows, nor write automation); text the plugin refuses leaves the
// value as it was, with the reason logged; and focus goes back to the host afterwards.
import { reportFailure } from "@freqlab/nova-core";
import { useMemo, useRef, useState, type KeyboardEvent } from "react";

import { useKeyboard } from "./context";
import { useLatest } from "./latest";

export type ValueEntry = {
  /** The text being typed, or undefined while not editing. */
  draft: string | undefined;
  /** Starts editing from the parameter's current text. */
  start: () => void;
  change: (text: string) => void;
  /** Sets the typed value (if it's non-empty and changed) and stops editing. Safe to call
   * twice (Enter, then the blur that follows): only the first commits. */
  commit: () => void;
  /** Stops editing without setting anything. */
  cancel: () => void;
  /** Enter commits, Escape cancels; with `blur`, the field also gives up focus. */
  onKeyDown: (event: KeyboardEvent<HTMLInputElement>) => void;
};

/** @internal The one typed-value implementation (see the file comment). */
export function useValueEntry(
  param: { text: string; setText: (text: string) => Promise<void> },
  { blur = false }: { blur?: boolean } = {},
): ValueEntry {
  const keyboard = useKeyboard();
  const [draft, setDraft] = useState<string | undefined>(undefined);
  const latestParam = useLatest(param);
  // What has been typed, for callbacks that run before the next render (Enter right after a
  // keystroke). `editing` is false after Escape or a commit, so a blur that follows doesn't
  // commit again.
  const typed = useRef<string | undefined>(undefined);
  const editing = useRef(false);
  const actions = useMemo(() => {
    const commit = () => {
      if (!editing.current) return;
      editing.current = false;
      const current = latestParam.current;
      const text = (typed.current ?? "").trim();
      typed.current = undefined;
      setDraft(undefined);
      // The field shows the current value again whether or not the plugin took the text.
      if (text && text !== current.text.trim()) {
        current.setText(text).catch((error: unknown) => reportFailure(`setting the value to "${text}"`, error));
      }
      keyboard.restoreHostFocus();
    };
    const cancel = () => {
      editing.current = false;
      typed.current = undefined;
      setDraft(undefined);
      keyboard.restoreHostFocus();
    };
    return {
      start: () => {
        editing.current = true;
        typed.current = latestParam.current.text;
        setDraft(typed.current);
      },
      change: (text: string) => {
        typed.current = text;
        setDraft(text);
      },
      commit,
      cancel,
      onKeyDown: (event: KeyboardEvent<HTMLInputElement>) => {
        if (event.key !== "Enter" && event.key !== "Escape") return;
        if (event.key === "Enter") commit();
        else cancel();
        if (blur) event.currentTarget.blur();
      },
    };
  }, [keyboard, blur, latestParam]);
  return { draft, ...actions };
}
