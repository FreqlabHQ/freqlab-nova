// Ready-made controls, bound to a parameter or signal by key. Every edit is a gesture
// (begin, set..., end), so automation records one move; signal displays update outside
// React state, so audio-rate data never re-renders the editor.
import { reportAs, type RegisteredParamKey, type RegisteredSignalKey } from "@freqlab/nova-core";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  type CanvasHTMLAttributes,
  type KeyboardEvent,
  type PointerEvent,
} from "react";

import { useFittedCanvas } from "./canvas";
import { withClass } from "./class-name";
import { paramAria, useParamKeysByKey } from "./drag";
import {
  meterAmount,
  useABCompare,
  useAnimationFrame,
  useParam,
  useSignalEnvelope,
  useSignalFrame,
  useUndo,
} from "./hooks";
import { CHOICE_KEYS, SLIDER_KEYS, wantsKeysAttributes, type WantsKeys } from "./keyboard";
import { useLatest } from "./latest";
import { useValueEntry } from "./value-entry";

/**
 * Pointer handling for controls that set a value from where the pointer is: the primary
 * button only, one pointer at a time, and a gesture that always closes (pointer up,
 * cancel, lost capture, or the control unmounting), so the host never stays in "touch".
 */
function usePointerGesture(callbacks: {
  begin: () => void;
  move: (event: PointerEvent<HTMLElement>) => void;
  end: () => void;
}) {
  const latest = useLatest(callbacks);
  const active = useRef<number | undefined>(undefined);
  const finish = useCallback(() => {
    if (active.current === undefined) return;
    active.current = undefined;
    latest.current.end();
  }, [latest]);
  // Unmounting mid-drag still ends the gesture.
  useEffect(() => finish, [finish]);
  return {
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      if (event.button !== 0 || active.current !== undefined) return;
      active.current = event.pointerId;
      event.currentTarget.setPointerCapture?.(event.pointerId);
      latest.current.begin();
      latest.current.move(event);
    },
    onPointerMove: (event: PointerEvent<HTMLElement>) => {
      if (active.current === event.pointerId) latest.current.move(event);
    },
    onPointerUp: (event: PointerEvent<HTMLElement>) => {
      if (active.current === event.pointerId) finish();
    },
    onPointerCancel: finish,
    onLostPointerCapture: finish,
  };
}

/** A position in 0..1 along an element, or undefined for a zero-size element. */
function fraction(position: number, start: number, size: number): number | undefined {
  if (!(size > 0)) return undefined;
  return Math.min(1, Math.max(0, (position - start) / size));
}

/** An on/off switch for a bool parameter (or any parameter treated as on at 0.5). */
export function Toggle({ param, label }: { param: RegisteredParamKey; label?: string }) {
  const handle = useParam(param);
  const on = handle.value >= 0.5;
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      className="nova-toggle"
      data-param={param}
      data-on={on || undefined}
      onClick={() => {
        handle.begin();
        handle.set(on ? handle.spec.min : handle.spec.max);
        handle.end();
      }}
    >
      {label ?? handle.spec.name}
    </button>
  );
}

/**
 * A choice parameter as a radio group of buttons (`variant="tabs"`, the default) or a
 * dropdown. The radio group is one Tab stop: arrow keys (and Home/End) move between the
 * choices and select them, as radio buttons do.
 */
export function Choice({
  param,
  label,
  variant = "tabs",
  className,
  wantsKeys,
}: {
  param: RegisteredParamKey;
  label?: string;
  variant?: "tabs" | "select";
  /** Added to the default class names. */
  className?: string;
  /** When its arrow keys stay in the editor in host keyboard mode (default: while it has
   * keyboard focus). See `WantsKeys`. */
  wantsKeys?: WantsKeys;
}) {
  const handle = useParam(param);
  const selected = Math.round(handle.value);
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const choose = (index: number) => {
    if (index === selected) return;
    handle.begin();
    handle.set(index);
    handle.end();
  };
  const count = handle.spec.choices.length;
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (count === 0) return;
    const from = Math.min(count - 1, Math.max(0, selected));
    let next: number;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") next = (from + 1) % count;
    else if (event.key === "ArrowLeft" || event.key === "ArrowUp") next = (from - 1 + count) % count;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = count - 1;
    else return;
    event.preventDefault();
    choose(next);
    buttons.current[next]?.focus();
  };
  if (variant === "select") {
    return (
      <label
        className={withClass("nova-choice nova-choice-select", className)}
        data-param={param}
        {...wantsKeysAttributes(wantsKeys, CHOICE_KEYS)}
      >
        <span className="nova-label">{label ?? handle.spec.name}</span>
        <select value={selected} onChange={(event) => choose(Number(event.target.value))}>
          {handle.spec.choices.map((choice, index) => (
            <option key={choice} value={index}>
              {choice}
            </option>
          ))}
        </select>
      </label>
    );
  }
  return (
    <div
      className={withClass("nova-choice nova-tabs", className)}
      role="radiogroup"
      aria-label={label ?? handle.spec.name}
      data-param={param}
      onKeyDown={onKeyDown}
      {...wantsKeysAttributes(wantsKeys, CHOICE_KEYS)}
    >
      {handle.spec.choices.map((choice, index) => (
        <button
          key={choice}
          ref={(element) => {
            buttons.current[index] = element;
          }}
          type="button"
          role="radio"
          aria-checked={selected === index}
          // Roving tabindex: only the selected choice (or the first, if none is) is a Tab stop.
          tabIndex={selected === index || (index === 0 && (selected < 0 || selected >= count)) ? 0 : -1}
          onClick={() => choose(index)}
        >
          {choice}
        </button>
      ))}
    </div>
  );
}

/**
 * A linear fader: drag or click on the track, arrow keys (Shift for fine steps,
 * PageUp/PageDown for big ones, Home/End for the ends), double-click to reset. Keys
 * behave as on a Knob (`useParamDrag`): a held key is one gesture, and its ARIA value is
 * the normalised position with the parameter's text.
 */
export function Slider({
  param,
  label,
  orientation = "horizontal",
  wantsKeys,
}: {
  param: RegisteredParamKey;
  label?: string;
  orientation?: "horizontal" | "vertical";
  /** When its keys stay in the editor in host keyboard mode (default: while it has
   * keyboard focus). See `WantsKeys`. */
  wantsKeys?: WantsKeys;
}) {
  const handle = useParam(param);
  const track = useRef<HTMLDivElement>(null);
  const keys = useParamKeysByKey(param);
  const gesture = usePointerGesture({
    begin: handle.begin,
    end: handle.end,
    move: (event) => {
      const rect = track.current?.getBoundingClientRect();
      if (!rect) return;
      const position =
        orientation === "horizontal"
          ? fraction(event.clientX, rect.left, rect.width)
          : fraction(event.clientY, rect.top, rect.height);
      if (position === undefined) return;
      handle.setPosition(orientation === "horizontal" ? position : 1 - position);
    },
  });
  return (
    <div className={`nova-slider nova-slider-${orientation}`} data-param={param}>
      <div className="nova-label">{label ?? handle.spec.name}</div>
      <div
        ref={track}
        className="nova-slider-track"
        role="slider"
        tabIndex={0}
        aria-label={label ?? handle.spec.name}
        aria-orientation={orientation}
        aria-valuemin={0}
        aria-valuemax={1}
        {...paramAria(handle)}
        {...wantsKeysAttributes(wantsKeys, SLIDER_KEYS)}
        onKeyDown={keys.onKeyDown}
        onKeyUp={keys.onKeyUp}
        onBlur={keys.onBlur}
        onDoubleClick={() => handle.reset()}
        {...gesture}
      >
        <div
          className="nova-slider-fill"
          style={
            orientation === "horizontal"
              ? { width: `${handle.position * 100}%` }
              : { height: `${handle.position * 100}%` }
          }
        />
      </div>
      <div className="nova-value">{handle.text}</div>
    </div>
  );
}

/** A typed value: shows the parameter's text; Enter sets it (units understood), Escape cancels. */
export function NumberField({ param, label }: { param: RegisteredParamKey; label?: string }) {
  const handle = useParam(param);
  const entry = useValueEntry(handle, { blur: true });
  return (
    <label className="nova-number" data-param={param}>
      <span className="nova-label">{label ?? handle.spec.name}</span>
      <input
        className="nova-value-input"
        value={entry.draft ?? handle.text}
        onFocus={(event) => {
          entry.start();
          event.currentTarget.select();
        }}
        onChange={(event) => entry.change(event.target.value)}
        onBlur={entry.commit}
        onKeyDown={entry.onKeyDown}
      />
    </label>
  );
}

/**
 * Two parameters on one pad: `x` left to right, `y` bottom to top. Drag anywhere on it, or
 * focus it and use the arrow keys (Left/Right move `x`, Up/Down and PageUp/PageDown move
 * `y`; Shift for fine steps). Each held key is one gesture on its parameter.
 */
export function XYPad({
  x,
  y,
  label,
  wantsKeys,
}: {
  x: RegisteredParamKey;
  y: RegisteredParamKey;
  label?: string;
  /** When its keys stay in the editor in host keyboard mode (default: while it has
   * keyboard focus). See `WantsKeys`. */
  wantsKeys?: WantsKeys;
}) {
  const horizontal = useParam(x);
  const vertical = useParam(y);
  const pad = useRef<HTMLDivElement>(null);
  const xKeys = useParamKeysByKey(x, { axis: "horizontal" });
  const yKeys = useParamKeysByKey(y, { axis: "vertical" });
  const gesture = usePointerGesture({
    begin: () => {
      horizontal.begin();
      vertical.begin();
    },
    end: () => {
      horizontal.end();
      vertical.end();
    },
    move: (event) => {
      const rect = pad.current?.getBoundingClientRect();
      if (!rect) return;
      const across = fraction(event.clientX, rect.left, rect.width);
      const down = fraction(event.clientY, rect.top, rect.height);
      if (across === undefined || down === undefined) return;
      horizontal.setPosition(across);
      vertical.setPosition(1 - down);
    },
  });
  return (
    <div
      ref={pad}
      className="nova-xy"
      // One parameter per control for the host: the horizontal one.
      data-param={x}
      // No ARIA role is two-dimensional: a slider whose value text names both parameters.
      role="slider"
      aria-roledescription="XY pad"
      tabIndex={0}
      aria-label={label ?? `${horizontal.spec.name} / ${vertical.spec.name}`}
      aria-valuemin={0}
      aria-valuemax={1}
      aria-valuenow={horizontal.normalized}
      aria-valuetext={`${horizontal.spec.name} ${horizontal.text}, ${vertical.spec.name} ${vertical.text}`}
      {...wantsKeysAttributes(wantsKeys, SLIDER_KEYS)}
      onKeyDown={(event) => {
        if (!xKeys.onKeyDown(event)) yKeys.onKeyDown(event);
      }}
      onKeyUp={() => {
        xKeys.onKeyUp();
        yKeys.onKeyUp();
      }}
      onBlur={() => {
        xKeys.onBlur();
        yKeys.onBlur();
      }}
      {...gesture}
    >
      <div
        className="nova-xy-dot"
        style={{ left: `${horizontal.position * 100}%`, bottom: `${vertical.position * 100}%` }}
      />
    </div>
  );
}

/**
 * A level meter for a `peak` or `rms` signal, with meter ballistics. Writes its bar's style
 * each frame (no re-renders). `decibels` maps -60..0 dBFS onto the bar instead of linear.
 * `peakHold` (seconds) adds a marker that stays at the highest level that long before it
 * falls back.
 */
export function Meter({
  signal,
  orientation = "horizontal",
  decibels = false,
  attack = 0.005,
  release = 0.25,
  peakHold,
}: {
  signal: RegisteredSignalKey;
  orientation?: "horizontal" | "vertical";
  decibels?: boolean;
  attack?: number;
  release?: number;
  peakHold?: number;
}) {
  const level = useSignalEnvelope(signal, { attack, release, hold: peakHold });
  const bar = useRef<HTMLDivElement>(null);
  const marker = useRef<HTMLDivElement>(null);
  // The amounts each element shows, in thousandths of the meter (finer than a pixel of
  // any meter): a level that hasn't moved builds no string and writes no style.
  const shown = useRef({ bar: -1, marker: -1 });
  useEffect(() => {
    shown.current = { bar: -1, marker: -1 };
  }, [orientation]);
  useAnimationFrame(() => {
    const horizontal = orientation === "horizontal";
    if (bar.current) {
      const filled = Math.round(meterAmount(level.current, decibels) * 1000);
      if (filled !== shown.current.bar) {
        shown.current.bar = filled;
        bar.current.style.transform = `scale${horizontal ? "X" : "Y"}(${filled / 1000})`;
      }
    }
    if (marker.current) {
      // The marker is the leading edge of a box as large as the meter, slid back from full.
      const short = 1000 - Math.round(meterAmount(level.peak, decibels) * 1000);
      if (short !== shown.current.marker) {
        shown.current.marker = short;
        marker.current.style.transform = horizontal ? `translateX(-${short / 10}%)` : `translateY(${short / 10}%)`;
      }
    }
  });
  return (
    <div className={`nova-meter nova-meter-${orientation}`} aria-hidden="true">
      <div ref={bar} className="nova-meter-bar" />
      {peakHold !== undefined && <div ref={marker} className="nova-meter-peak" />}
    </div>
  );
}

/** The part of a canvas path `traceWaveform` draws with. */
export type PathSink = { moveTo(x: number, y: number): void; lineTo(x: number, y: number): void };

/**
 * Traces the outline of a waveform signal's frame (`[min, max]` pairs per point, as
 * `kind = "waveform"` signals send them) onto `path`: the top edge left to right, then the
 * bottom edge back, in canvas pixels. `gain` scales the samples, clipped to ±1. Returns
 * false when the frame has no points. Allocates nothing, so it can run every frame.
 * @internal Exported for tests.
 */
export function traceWaveform(
  path: PathSink,
  data: ArrayLike<number>,
  width: number,
  height: number,
  gain = 1,
): boolean {
  const points = Math.floor(data.length / 2);
  if (points < 1) return false;
  const mid = height / 2;
  const y = (value: number) => mid - Math.max(-1, Math.min(1, (value || 0) * gain)) * mid * 0.9;
  const x = (index: number) => (points === 1 ? 0 : (index / (points - 1)) * width);
  path.moveTo(x(0), y(data[1] ?? 0));
  for (let index = 1; index < points; index += 1) path.lineTo(x(index), y(data[index * 2 + 1] ?? 0));
  for (let index = points - 1; index >= 0; index -= 1) path.lineTo(x(index), y(data[index * 2] ?? 0));
  return true;
}

/**
 * A waveform signal (`kind = "waveform"`) drawn on a canvas: the area between each
 * point's minimum and maximum, filled. `autoGain` scales quiet signals up (up to 4×) so a
 * soft sound stays visible.
 */
export function Scope({
  signal,
  color = "currentColor",
  autoGain = false,
  className,
  ...rest
}: {
  signal: RegisteredSignalKey;
  /** A CSS colour; `currentColor` (the default) follows the canvas's CSS `color`. */
  color?: string;
  autoGain?: boolean;
  className?: string;
} & Omit<CanvasHTMLAttributes<HTMLCanvasElement>, "color">) {
  const { ref: canvas, fit } = useFittedCanvas();
  // The canvas's live computed style, asked for once.
  const computed = useRef<CSSStyleDeclaration | undefined>(undefined);
  useLayoutEffect(() => {
    if (canvas.current) computed.current = getComputedStyle(canvas.current);
  }, [canvas]);
  useSignalFrame(signal, (waveform) => {
    const element = fit();
    const context = element?.getContext("2d");
    if (!element || !context) return;
    const { width, height } = element;
    context.clearRect(0, 0, width, height);
    let gain = 1;
    if (autoGain) {
      let peak = 0;
      for (const value of waveform.data) peak = Math.max(peak, Math.abs(value));
      gain = Math.min(4, 0.9 / Math.max(0.225, peak));
    }
    context.beginPath();
    if (!traceWaveform(context, waveform.data, width, height, gain)) return;
    context.closePath();
    // A canvas context doesn't take `currentColor` from the element's CSS: resolve it.
    const paint = color === "currentColor" ? (computed.current?.color ?? color) : color;
    context.fillStyle = paint;
    context.strokeStyle = paint;
    // One CSS pixel.
    context.lineWidth = window.devicePixelRatio || 1;
    context.fill();
    context.stroke();
  });
  return (
    <canvas role="img" aria-label="Waveform" {...rest} ref={canvas} className={className ?? "nova-scope-canvas"} />
  );
}

/** A/B comparison buttons, with a copy to the other slot. */
export function ABToggle() {
  const ab = useABCompare();
  return (
    <div className="nova-ab" role="group" aria-label="A/B compare">
      {(["A", "B"] as const).map((slot) => (
        <button
          key={slot}
          type="button"
          aria-pressed={ab.slot === slot}
          onClick={() => void ab.select(slot).catch(reportAs(`switching to ${slot}`))}
        >
          {slot}
        </button>
      ))}
      <button
        type="button"
        onClick={() => void ab.copy().catch(reportAs("copying the state"))}
        title={`Copy ${ab.slot} to ${ab.slot === "A" ? "B" : "A"}`}
      >
        Copy
      </button>
    </div>
  );
}

/** Undo and redo buttons for parameter edits (Mod+Z / Mod+Shift+Z with `keys`). */
export function UndoButtons({ keys = false }: { keys?: boolean }) {
  const history = useUndo({ keys });
  return (
    <div className="nova-undo" role="group" aria-label="Undo">
      <button type="button" disabled={!history.canUndo} onClick={() => history.undo()}>
        Undo
      </button>
      <button type="button" disabled={!history.canRedo} onClick={() => history.redo()}>
        Redo
      </button>
    </div>
  );
}
