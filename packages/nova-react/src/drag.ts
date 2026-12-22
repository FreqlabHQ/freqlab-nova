// One implementation of "drag a control to edit a parameter": pointer capture, gestures
// that always close (pointer up, cancel, lost capture, blur or unmount), fine control,
// wheel, keyboard nudges with their own gesture, double-click reset and slider
// accessibility. Knob, Slider, XYPad, ParamPanel and your own controls all use it.
import { controlPosition, type NovaState, type ParamState, type RegisteredParamKey } from "@freqlab/nova-core";
import { useEffect, useMemo, useRef, type KeyboardEvent, type PointerEvent, type WheelEvent } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import { useNova } from "./context";
import { useParamRefByKey, type ParamActions } from "./hooks";
import { SLIDER_KEYS, wantsKeysAttributes, type WantsKeys } from "./keyboard";
import { useLatest } from "./latest";

/** How `useParamDrag`'s control responds to drag, wheel and keys. */
export type ParamDragOptions = {
  /** Pixels of drag (up or right) for the whole range. Default 180. A function is asked
   * when a drag starts (a length that follows a layout, without re-rendering for it). */
  range?: number | (() => number);
  /** Multiplier while Shift is held. Default 0.1. */
  fine?: number;
  /** Change per wheel notch, normalised. Default 0.02; 0 turns the wheel off. */
  wheel?: number;
  /** Change per arrow key, normalised. Default 0.01 (PageUp/PageDown: ×10). */
  step?: number;
  /** "both" (default) sums horizontal and vertical movement. */
  axis?: "vertical" | "horizontal" | "both";
  /** When its keys stay in the editor in host keyboard mode: by default while it has
   * keyboard focus (Tab, a screen reader, editor keys), not after a plain click. See
   * `WantsKeys`. */
  wantsKeys?: WantsKeys;
};

/** What `useParamDrag` returns: props to spread on the control's element. */
export type ParamDragHandlers = {
  role: "slider";
  tabIndex: 0;
  /** The ARIA value is normalised, 0..1. */
  "aria-valuemin": 0;
  "aria-valuemax": 1;
  "aria-valuenow": number;
  /** The value as the parameter writes it ("1.80 kHz"). */
  "aria-valuetext": string;
  /** The parameter, for hosts that ask which parameter a control edits (`ControlTracker`). */
  "data-param": string;
  /** Starts a drag and its gesture on a primary-button press, capturing the pointer. */
  onPointerDown: (event: PointerEvent<Element>) => void;
  /** Moves the value with the drag: `range` pixels for the whole travel, times `fine`
   * while Shift is held. */
  onPointerMove: (event: PointerEvent<Element>) => void;
  onPointerUp: (event: PointerEvent<Element>) => void;
  onPointerCancel: (event: PointerEvent<Element>) => void;
  /** Ends the drag and its gesture when capture ends without a pointer up (the window lost
   * focus, the element was removed). */
  onLostPointerCapture: (event: PointerEvent<Element>) => void;
  /** Resets the parameter to its default. */
  onDoubleClick: () => void;
  /** Arrows step the value by `step`, Page keys by ten steps, Shift by `fine` of that;
   * Home and End go to the ends. A run of held keys is one gesture. */
  onKeyDown: (event: KeyboardEvent<Element>) => void;
  /** Ends the key gesture. */
  onKeyUp: (event: KeyboardEvent<Element>) => void;
  /** Closes a key gesture whose keyup will land elsewhere (focus moved mid-press). */
  onBlur: () => void;
  /** Moves the value by `wheel` per notch, times `fine` while Shift is held. A run of
   * notches is one gesture, ended 250 ms after the last. */
  onWheel: (event: WheelEvent<Element>) => void;
  /** `wantsKeys`, for the keyboard controller. */
  "data-nova-keys"?: string;
  /** "none" when `wantsKeys` gives the control no keys, for the keyboard controller. */
  "data-nova-focus-keys"?: string;
};

/** Keys that change a slider's value. Only these open a key gesture: Tab, modifiers and
 * shortcuts never do (their keyup can land on another element, leaving the host in touch). */
export const VALUE_KEYS: ReadonlySet<string> = new Set([
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "PageUp",
  "PageDown",
  "Home",
  "End",
]);

type Gestured = { begin: () => void; end: () => void };

/** A parameter read when asked, with its actions: what `useParamRef` returns. */
type ParamRef = { readonly current: ParamState } & ParamActions;

const clamp01 = (value: number) => Math.min(1, Math.max(0, value));

/**
 * @internal A host gesture that opens at most once and always closes: `finish` is
 * idempotent, and unmounting while open closes it. `end` goes to whichever parameter
 * `start` began, even if the control has switched parameters since.
 */
export function useGestureLatch(param: Gestured): { start: () => void; finish: () => void; isOpen: () => boolean } {
  const latest = useLatest(param);
  const open = useRef<Gestured | undefined>(undefined);
  const latch = useMemo(
    () => ({
      start: () => {
        if (open.current) return;
        open.current = latest.current;
        open.current.begin();
      },
      finish: () => {
        const began = open.current;
        if (!began) return;
        open.current = undefined;
        began.end();
      },
      isOpen: () => open.current !== undefined,
    }),
    [latest],
  );
  useEffect(() => latch.finish, [latch]);
  return latch;
}

/**
 * @internal Arrow, Page and Home/End keys for one parameter. A run of held or repeated
 * keys is one gesture (one undo step, one automation write) that closes on keyup, blur or
 * unmount. `axis` picks the arrows: "horizontal" Left/Right, "vertical" Up/Down (and
 * PageUp/PageDown), "both" (default) all of them and Home/End. `onKeyDown` returns true
 * when it handled the key.
 */
export function useParamKeysByKey(key: string, options?: ParamKeyOptions): ParamKeyHandlers {
  return useParamKeys(useParamRefByKey(key), options);
}

type ParamKeyOptions = Pick<ParamDragOptions, "step" | "fine" | "axis">;
type ParamKeyHandlers = {
  onKeyDown: (event: KeyboardEvent<Element>) => boolean;
  onKeyUp: () => void;
  onBlur: () => void;
};

function useParamKeys(
  param: ParamRef,
  { step = 0.01, fine = 0.1, axis = "both" }: ParamKeyOptions = {},
): ParamKeyHandlers {
  const gesture = useGestureLatch(param);
  return useMemo(() => {
    const horizontal = axis !== "vertical";
    const vertical = axis !== "horizontal";
    return {
      onKeyDown: (event: KeyboardEvent<Element>) => {
        if (!VALUE_KEYS.has(event.key) || event.altKey || event.ctrlKey || event.metaKey) return false;
        if (event.key === "Home" || event.key === "End") {
          if (axis !== "both") return false;
          event.preventDefault();
          gesture.start();
          param.setPosition(event.key === "Home" ? 0 : 1);
          return true;
        }
        const big = event.key === "PageUp" || event.key === "PageDown";
        const up =
          (vertical && (event.key === "ArrowUp" || event.key === "PageUp")) ||
          (horizontal && event.key === "ArrowRight");
        const down =
          (vertical && (event.key === "ArrowDown" || event.key === "PageDown")) ||
          (horizontal && event.key === "ArrowLeft");
        if (!up && !down) return false;
        event.preventDefault();
        gesture.start();
        const amount = (big ? step * 10 : step) * (event.shiftKey ? fine : 1);
        // Along the control's travel: up and right move toward its end, inverted or not.
        const position = controlPosition(param.spec, param.current.normalized);
        param.setPosition(clamp01(position + (up ? amount : -amount)));
        return true;
      },
      onKeyUp: gesture.finish,
      onBlur: gesture.finish,
    };
  }, [param, gesture, step, fine, axis]);
}

type ParamAria = { "aria-valuenow": number; "aria-valuetext": string };

/** @internal The ARIA value of a parameter a component already reads (`useParam`). */
export function paramAria(param: Pick<ParamState, "normalized" | "text">): ParamAria {
  return { "aria-valuenow": param.normalized, "aria-valuetext": param.text };
}

/** A parameter's ARIA value, re-rendering when it changes: for an element that doesn't
 * read the parameter otherwise. */
function useParamAria(key: string): ParamAria {
  const client = useNova();
  return paramAria(
    useStore(
      client.store,
      useShallow((s: NovaState) => ({ normalized: s.params[key]?.normalized ?? 0, text: s.params[key]?.text ?? "" })),
    ),
  );
}

/** @internal Untyped `useParamDrag`. */
export function useParamDragByKey(key: string, options?: ParamDragOptions): ParamDragHandlers {
  return { ...useParamGestures(key, options), ...useParamAria(key) };
}

/**
 * @internal Everything `useParamDrag` returns but the ARIA value, without subscribing to
 * the parameter: for controls that read it themselves (`useParam`) and add
 * `paramAria(handle)`, so each holds one store subscription.
 */
export function useParamGestures(
  key: string,
  options: ParamDragOptions = {},
): Omit<ParamDragHandlers, keyof ParamAria> {
  const { range = 180, fine = 0.1, wheel = 0.02, step = 0.01, axis = "both", wantsKeys } = options;
  const param = useParamRefByKey(key);
  const keys = useParamKeys(param, { step, fine });
  const dragGesture = useGestureLatch(param);
  const wheelGesture = useGestureLatch(param);
  const drag = useRef<{ x: number; y: number; start: number; range: number; pointer: number } | undefined>(undefined);
  const wheelTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  // A pending wheel timer is cleared on unmount (the latch closes the gesture itself).
  useEffect(
    () => () => {
      if (wheelTimer.current !== undefined) clearTimeout(wheelTimer.current);
      wheelTimer.current = undefined;
    },
    [],
  );

  const handlers = useMemo(() => {
    const finishDrag = () => {
      drag.current = undefined;
      dragGesture.finish();
    };
    return {
      role: "slider" as const,
      tabIndex: 0 as const,
      "aria-valuemin": 0 as const,
      "aria-valuemax": 1 as const,
      onPointerDown: (event: PointerEvent<Element>) => {
        if (event.button !== 0 || drag.current) return;
        drag.current = {
          x: event.clientX,
          y: event.clientY,
          start: controlPosition(param.spec, param.current.normalized),
          range: typeof range === "function" ? range() : range,
          pointer: event.pointerId,
        };
        event.currentTarget.setPointerCapture?.(event.pointerId);
        dragGesture.start();
      },
      onPointerMove: (event: PointerEvent<Element>) => {
        const current = drag.current;
        if (!current || current.pointer !== event.pointerId) return;
        const dx = event.clientX - current.x;
        const dy = current.y - event.clientY;
        const delta = axis === "vertical" ? dy : axis === "horizontal" ? dx : dx + dy;
        const scale = event.shiftKey ? fine : 1;
        param.setPosition(clamp01(current.start + (delta / current.range) * scale));
      },
      onPointerUp: (event: PointerEvent<Element>) => {
        if (drag.current && drag.current.pointer !== event.pointerId) return;
        event.currentTarget.releasePointerCapture?.(event.pointerId);
        finishDrag();
      },
      onPointerCancel: finishDrag,
      onLostPointerCapture: finishDrag,
      onDoubleClick: () => param.reset(),
      onKeyDown: keys.onKeyDown,
      onKeyUp: keys.onKeyUp,
      onBlur: keys.onBlur,
      onWheel: (event: WheelEvent<Element>) => {
        if (!wheel || event.deltaY === 0) return;
        // A run of wheel notches is one gesture: one undo step, one automation write.
        wheelGesture.start();
        if (wheelTimer.current !== undefined) clearTimeout(wheelTimer.current);
        const amount = wheel * (event.shiftKey ? fine : 1) * (event.deltaY < 0 ? 1 : -1);
        param.setPosition(clamp01(controlPosition(param.spec, param.current.normalized) + amount));
        wheelTimer.current = setTimeout(() => {
          wheelTimer.current = undefined;
          wheelGesture.finish();
        }, 250);
      },
    };
  }, [param, keys, dragGesture, wheelGesture, range, fine, wheel, axis]);
  return { ...handlers, ...wantsKeysAttributes(wantsKeys, SLIDER_KEYS), "data-param": key };
}

/**
 * Handlers to spread on any element to make it a parameter control:
 * `<div {...useParamDrag("cutoff")} />`. Drag, Shift for fine control, wheel, arrow
 * keys, Home/End, double-click to reset; every edit is one host gesture, and gestures
 * close even when the pointer or focus is lost, or the control unmounts. The element
 * re-renders when the value changes, so its ARIA value stays current.
 */
export function useParamDrag(key: RegisteredParamKey, options?: ParamDragOptions): ParamDragHandlers {
  return useParamDragByKey(key, options);
}
