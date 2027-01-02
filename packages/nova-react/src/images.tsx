// Image-based controls, and the `Skin` container that scales a fixed design with the window
// (plugin.toml `layout = "scale"`). They take input as the drawn controls do
// (`useParamDrag`); only the drawing differs.
import { reportFailure, type RegisteredParamKey, type RegisteredSignalKey } from "@freqlab/nova-core";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
} from "react";

import { useNova } from "./context";
import { paramAria, useParamGestures, type ParamDragOptions } from "./drag";
import { meterAmount, useAnimationFrame, useParamByKey, useSignalEnvelope } from "./hooks";
import { BUTTON_KEYS, wantsKeysAttributes, type WantsKeys } from "./keyboard";
import { withClass } from "./class-name";

/**
 * An image, or the same image at several pixel densities: `{ 1: knob, 2: knob2x, 3: knob3x }`
 * (Vite imports of `knob.png`, `knob@2x.png`, ...). Nova picks the smallest one that is
 * sharp at the display's density times the skin's scale.
 */
export type ImageSource = string | Readonly<Record<number, string>>;

/** The image in `source` for `density` device pixels per CSS pixel: the smallest one at
 * least that dense, or the densest there is, with its own density. */
export function pickImage(source: ImageSource, density: number): { url: string; density: number } {
  if (typeof source === "string") return { url: source, density: 1 };
  const images = Object.entries(source)
    .map(([key, url]) => ({ url, density: Number(key) }))
    .filter((image) => image.density > 0)
    .sort((a, b) => a.density - b.density);
  return (
    images.find((image) => image.density >= density - 0.01) ?? images[images.length - 1] ?? { url: "", density: 1 }
  );
}

/** The URL `pickImage` chooses. */
export function imageFor(source: ImageSource, density: number): string {
  return pickImage(source, density).url;
}

/** Every URL in `source`, for preloading. */
export function imageUrls(source: ImageSource): string[] {
  return typeof source === "string" ? [source] : Object.values(source);
}

/** The display's device pixel ratio, updated when the window moves to another display or
 * the page zoom changes. */
export function useDevicePixelRatio(): number {
  return useSyncExternalStore(subscribeToPixelRatio, pixelRatio, () => 1);
}

const pixelRatio = () => window.devicePixelRatio || 1;

function subscribeToPixelRatio(onChange: () => void): () => void {
  if (typeof matchMedia !== "function") return () => undefined;
  let query: MediaQueryList;
  // A media query for the current ratio fires once, when it stops matching; the next
  // change needs a query for the new ratio.
  const watch = () => {
    query = matchMedia(`(resolution: ${pixelRatio()}dppx)`);
    query.addEventListener("change", changed);
  };
  const changed = () => {
    query.removeEventListener("change", changed);
    watch();
    onChange();
  };
  watch();
  return () => query.removeEventListener("change", changed);
}

const decoded = new Map<string, Promise<void>>();

/** Resolves once `url` is ready to paint, and rejects when it can't be loaded. */
function decodeImage(url: string): Promise<void> {
  const image = new Image();
  if (typeof image.decode === "function") {
    image.src = url;
    return image.decode();
  }
  return new Promise<void>((resolve, reject) => {
    image.onload = () => resolve();
    image.onerror = () => reject(new Error("the image didn't load"));
    image.src = url;
  });
}

/**
 * Loads and decodes images before they are shown, so the first paint isn't blank and a
 * filmstrip never flickers on its first frame change. A failed image resolves too (it is
 * reported in the console); each URL is fetched once.
 */
export function preloadImages(urls: readonly string[]): Promise<void> {
  if (typeof Image === "undefined") return Promise.resolve();
  return Promise.all(
    urls.map((url) => {
      let done = decoded.get(url);
      if (!done) {
        done = decodeImage(url).catch((error: unknown) => reportFailure(`loading the image ${url}`, error));
        decoded.set(url, done);
      }
      return done;
    }),
  ).then(() => undefined);
}

/** What a `Skin` tells its children about its scale. */
type SkinState = {
  /** The scale in steps (rounded up to the next half), for choosing image density: it
   * changes rarely, so a resize drag doesn't re-render every image. */
  density: number;
  /** The exact scale the design is drawn at now. */
  scale: () => number;
  /** Calls `listener` whenever the exact scale changes. */
  subscribe: (listener: () => void) => () => void;
};

const NO_SKIN: SkinState = { density: 1, scale: () => 1, subscribe: () => () => undefined };

const SkinContext = createContext<SkinState>(NO_SKIN);

/**
 * The scale the enclosing `Skin` draws its design at (1 outside a Skin). The component
 * re-renders whenever it changes, which during a resize drag is every frame: for geometry
 * that follows the scale. Images pick their density without it.
 */
export function useSkinScale(): number {
  const skin = useContext(SkinContext);
  return useSyncExternalStore(skin.subscribe, skin.scale, skin.scale);
}

/** The image to draw `source` with here: dense enough for the display and the skin's scale. */
function usePickedImage(source: ImageSource): { url: string; density: number } {
  const ratio = useDevicePixelRatio();
  const { density } = useContext(SkinContext);
  return pickImage(source, ratio * density);
}

/** The URL to draw `source` with here: dense enough for the display and the skin's scale. */
export function useImage(source: ImageSource): string {
  return usePickedImage(source).url;
}

function cssUrl(url: string): string {
  return `url("${url.replace(/["\\\n]/g, (c) => `\\${c}`)}")`;
}

/** Width and height in CSS pixels (design pixels inside a `Skin`); CSS sizes it when unset. */
export type ImageBox = {
  width?: number;
  /** The width when unset. */
  height?: number;
};

function boxStyle({ width, height }: ImageBox, style?: CSSProperties): CSSProperties {
  return { width, height: height ?? width, ...style };
}

/** A filmstrip's image. */
export type FilmstripProps = {
  /** The strip: every frame the same size, stacked top to bottom (or left to right). */
  src: ImageSource;
  frames: number;
  /** "vertical" (default, KnobMan's usual export) or "horizontal". */
  orientation?: "vertical" | "horizontal";
};

/** The frame of `frames` that shows `position` (0..1). */
export function filmstripFrame(position: number, frames: number): number {
  if (!(frames > 1)) return 0;
  const clamped = Math.min(1, Math.max(0, Number.isFinite(position) ? position : 0));
  return Math.round(clamped * (frames - 1));
}

/** Background styles showing one frame of a strip, at any element size: the strip is
 * stretched to `frames` times the element and positioned in percentages, so frames line
 * up exactly at every scale. */
export function filmstripStyle(
  url: string,
  frames: number,
  frame: number,
  orientation: "vertical" | "horizontal" = "vertical",
): CSSProperties {
  const count = Math.max(1, Math.floor(frames));
  const at = count > 1 ? (Math.min(count - 1, Math.max(0, frame)) / (count - 1)) * 100 : 0;
  const vertical = orientation === "vertical";
  return {
    backgroundImage: cssUrl(url),
    backgroundRepeat: "no-repeat",
    backgroundSize: vertical ? `100% ${count * 100}%` : `${count * 100}% 100%`,
    backgroundPosition: vertical ? `0 ${at}%` : `${at}% 0`,
  };
}

/** One frame of a filmstrip, for custom image controls. */
export function Filmstrip({
  src,
  frames,
  orientation,
  frame,
  className,
  style,
  ...box
}: FilmstripProps & ImageBox & { frame: number; className?: string; style?: CSSProperties }) {
  const url = useImage(src);
  return (
    <div
      className={withClass("nova-filmstrip", className)}
      aria-hidden="true"
      data-frame={frame}
      style={{ ...filmstripStyle(url, frames, frame, orientation), ...boxStyle(box, style) }}
    />
  );
}

/** Props every image control takes. */
export type ImageControlProps = ImageBox & {
  param: RegisteredParamKey;
  /** The accessible name; the parameter's name by default. */
  label?: string;
  className?: string;
  style?: CSSProperties;
  /** Drag, wheel and key behaviour (as for `useParamDrag`). */
  drag?: ParamDragOptions;
  /** When its keys stay in the editor in host keyboard mode (default: while it has
   * keyboard focus). See `WantsKeys`. */
  wantsKeys?: WantsKeys;
};

/** The parameter's menu on right-click: the host's own where it has one, Nova's otherwise. */
function useParamMenu(key: string) {
  const client = useNova();
  return (event: MouseEvent) => {
    event.preventDefault();
    void client.showParamMenu(key, event.clientX, event.clientY);
  };
}

/**
 * A knob drawn from a filmstrip (KnobMan, a 3D render, Figma frames): the frame follows
 * the parameter's position along its travel, taper included. Drag, Shift for fine steps,
 * wheel, arrow/Page/Home/End keys, double-click to reset, right-click for the parameter's menu.
 */
export function FilmstripKnob({
  param: key,
  label,
  src,
  frames,
  orientation,
  className,
  style,
  drag,
  wantsKeys,
  ...box
}: ImageControlProps & FilmstripProps) {
  const param = useParamByKey(key);
  const handlers = useParamGestures(key, { wantsKeys, ...drag });
  const menu = useParamMenu(key);
  const url = useImage(src);
  const frame = filmstripFrame(param.position, frames);
  return (
    <div
      className={withClass("nova-image-control nova-filmstrip-knob", className)}
      aria-label={label ?? param.spec.name}
      data-knob={key}
      data-frame={frame}
      {...handlers}
      {...paramAria(param)}
      onContextMenu={menu}
      style={{ ...filmstripStyle(url, frames, frame, orientation), ...boxStyle(box, style) }}
    />
  );
}

/**
 * A slider drawn from a filmstrip of its positions. It moves with the pointer along
 * `axis` (one pixel of drag is one pixel of travel, at any skin scale), and takes the same
 * wheel, keys and double-click reset as a knob.
 */
export function FilmstripSlider({
  param: key,
  label,
  src,
  frames,
  orientation,
  axis = "vertical",
  className,
  style,
  drag,
  wantsKeys,
  width,
  height,
}: ImageControlProps & FilmstripProps & { axis?: "vertical" | "horizontal" }) {
  const param = useParamByKey(key);
  const skin = useContext(SkinContext);
  const travel = (axis === "vertical" ? (height ?? width) : width) ?? 180;
  // The skin's exact scale, read as each drag starts: the fader follows the pointer at any
  // window size without re-rendering while the window is resized.
  const range = useCallback(() => travel * skin.scale(), [travel, skin]);
  const handlers = useParamGestures(key, { range, wantsKeys, ...drag, axis });
  const menu = useParamMenu(key);
  const url = useImage(src);
  const frame = filmstripFrame(param.position, frames);
  return (
    <div
      className={withClass("nova-image-control nova-filmstrip-slider", className)}
      aria-label={label ?? param.spec.name}
      aria-orientation={axis}
      data-frame={frame}
      {...handlers}
      {...paramAria(param)}
      onContextMenu={menu}
      style={{ ...filmstripStyle(url, frames, frame, orientation), ...boxStyle({ width, height }, style) }}
    />
  );
}

/**
 * A knob whose image rotates: an SVG (or PNG) pointer layer turned from `start` degrees
 * through `sweep`, over an optional static `background` and under an optional static
 * `foreground` (a highlight). Vector layers stay sharp at any scale.
 */
export function SvgKnob({
  param: key,
  label,
  src,
  background,
  foreground,
  start = -135,
  sweep = 270,
  className,
  style,
  drag,
  wantsKeys,
  ...box
}: ImageControlProps & {
  src: ImageSource;
  background?: ImageSource;
  foreground?: ImageSource;
  start?: number;
  sweep?: number;
}) {
  const param = useParamByKey(key);
  const handlers = useParamGestures(key, { wantsKeys, ...drag });
  const menu = useParamMenu(key);
  const pointer = useImage(src);
  const under = useImage(background ?? "");
  const over = useImage(foreground ?? "");
  const angle = start + Math.min(1, Math.max(0, param.position)) * sweep;
  const layer: CSSProperties = { position: "absolute", inset: 0, width: "100%", height: "100%", pointerEvents: "none" };
  return (
    <div
      className={withClass("nova-image-control nova-svg-knob", className)}
      aria-label={label ?? param.spec.name}
      data-knob={key}
      {...handlers}
      {...paramAria(param)}
      onContextMenu={menu}
      style={{ position: "relative", ...boxStyle(box, style) }}
    >
      {background !== undefined && <img src={under} alt="" draggable={false} style={layer} />}
      <img
        src={pointer}
        alt=""
        draggable={false}
        data-angle={angle}
        style={{ ...layer, transform: `rotate(${angle}deg)` }}
      />
      {foreground !== undefined && <img src={over} alt="" draggable={false} style={layer} />}
    </div>
  );
}

/**
 * A bool or choice parameter drawn from a sprite with one frame per state (off/on, or
 * each choice in order). A click moves to the next state (wrapping); a bool is a switch to
 * assistive technology, a choice a button that names its current choice.
 */
export function ImageSwitch({
  param: key,
  label,
  src,
  frames: framesProp,
  orientation,
  className,
  style,
  wantsKeys,
  ...box
}: Omit<ImageControlProps, "drag"> & Omit<FilmstripProps, "frames"> & { frames?: number }) {
  const param = useParamByKey(key);
  const menu = useParamMenu(key);
  const url = useImage(src);
  const states = param.spec.kind === "choice" ? Math.max(1, param.spec.choices.length) : 2;
  const state = param.spec.kind === "choice" ? Math.round(param.value - param.spec.min) : param.value >= 0.5 ? 1 : 0;
  const name = label ?? param.spec.name;
  const bool = param.spec.kind !== "choice";
  return (
    <button
      type="button"
      className={withClass("nova-image-control nova-image-switch", className)}
      role={bool ? "switch" : undefined}
      aria-checked={bool ? state === 1 : undefined}
      aria-label={bool ? name : `${name}: ${param.text}`}
      data-param={key}
      data-frame={state}
      {...wantsKeysAttributes(wantsKeys, BUTTON_KEYS)}
      onClick={() => {
        param.begin();
        if (bool) param.set(state === 1 ? param.spec.min : param.spec.max);
        else param.set(param.spec.min + ((state + 1) % states));
        param.end();
      }}
      onContextMenu={menu}
      style={{ ...filmstripStyle(url, framesProp ?? states, state, orientation), ...boxStyle(box, style) }}
    />
  );
}

/**
 * A momentary button drawn from a sprite: frame 0 at rest, 1 pressed, then (if the
 * sprite has them) 2 hovered and 3 disabled. For actions (a preset step, a randomiser),
 * not parameters: use `ImageSwitch` for those.
 */
export function ImageButton({
  src,
  frames = 2,
  orientation,
  label,
  onClick,
  disabled = false,
  className,
  style,
  ...box
}: ImageBox &
  FilmstripProps & {
    label: string;
    onClick: () => void;
    disabled?: boolean;
    className?: string;
    style?: CSSProperties;
  }) {
  const url = useImage(src);
  const [pressed, setPressed] = useState(false);
  const [hovered, setHovered] = useState(false);
  const frame = disabled && frames > 3 ? 3 : pressed ? 1 : hovered && frames > 2 ? 2 : 0;
  return (
    <button
      type="button"
      className={withClass("nova-image-control nova-image-button", className)}
      aria-label={label}
      disabled={disabled}
      data-frame={frame}
      onClick={onClick}
      onPointerDown={() => setPressed(true)}
      onPointerUp={() => setPressed(false)}
      onPointerLeave={() => {
        setPressed(false);
        setHovered(false);
      }}
      onPointerEnter={() => setHovered(true)}
      style={{ ...filmstripStyle(url, frames, frame, orientation), ...boxStyle(box, style) }}
    />
  );
}

/**
 * A meter drawn from a filmstrip (LED ladders, VU needles): a `peak` or `rms` signal with
 * meter ballistics picks the frame each animation frame, without re-rendering.
 * `decibels` maps -60..0 dBFS across the strip instead of linear level.
 */
export function ImageMeter({
  signal,
  src,
  frames,
  orientation,
  decibels = false,
  attack = 0.005,
  release = 0.25,
  className,
  style,
  ...box
}: ImageBox &
  FilmstripProps & {
    signal: RegisteredSignalKey;
    decibels?: boolean;
    attack?: number;
    release?: number;
    className?: string;
    style?: CSSProperties;
  }) {
  const url = useImage(src);
  const level = useSignalEnvelope(signal, { attack, release });
  const element = useRef<HTMLDivElement>(null);
  const shown = useRef(-1);
  useAnimationFrame(() => {
    const frame = filmstripFrame(meterAmount(level.current, decibels), frames);
    if (frame === shown.current || !element.current) return;
    shown.current = frame;
    element.current.style.backgroundPosition = filmstripStyle(url, frames, frame, orientation)
      .backgroundPosition as string;
    element.current.dataset.frame = String(frame);
  });
  return (
    <div
      ref={element}
      className={withClass("nova-image-meter", className)}
      aria-hidden="true"
      data-frame={0}
      style={{ ...filmstripStyle(url, frames, 0, orientation), ...boxStyle(box, style) }}
    />
  );
}

/** A static image (a background, a logo, a label plate) at the right density. */
export function SkinImage({
  src,
  alt = "",
  className,
  style,
  ...box
}: ImageBox & { src: ImageSource; alt?: string; className?: string; style?: CSSProperties }) {
  const url = useImage(src);
  return (
    <img
      src={url}
      alt={alt}
      aria-hidden={alt === "" ? true : undefined}
      draggable={false}
      decoding="async"
      className={withClass("nova-skin-image", className)}
      style={{ display: "block", ...boxStyle(box, style) }}
    />
  );
}

/** @internal Border-image styles for a 9-slice image of `density`: the slices are in the
 * image's own pixels, the borders in CSS pixels. */
export function nineSliceStyle(
  url: string,
  density: number,
  slice: readonly [number, number, number, number],
): CSSProperties {
  const widths = slice.map((s) => `${s}px`).join(" ");
  return {
    borderStyle: "solid",
    borderWidth: widths,
    borderImageSource: cssUrl(url),
    borderImageSlice: `${slice.map((s) => s * density).join(" ")} fill`,
    borderImageWidth: widths,
    borderImageRepeat: "stretch",
  };
}

/**
 * A panel drawn from a 9-slice image: the corners stay as they are, the edges stretch
 * along one axis and the middle both ways, so one small image frames a box of any size.
 * `slice` is [top, right, bottom, left] in the 1x image's pixels.
 */
export function NineSlice({
  src,
  slice,
  className,
  style,
  children,
  ...box
}: ImageBox & {
  src: ImageSource;
  slice: readonly [number, number, number, number];
  className?: string;
  style?: CSSProperties;
  children?: ReactNode;
}) {
  const { url, density } = usePickedImage(src);
  return (
    <div
      className={withClass("nova-nine-slice", className)}
      style={{ ...nineSliceStyle(url, density, slice), ...boxStyle(box, style) }}
    >
      {children}
    </div>
  );
}

/** Places a child of a `Skin` at design coordinates (pixels of the design). */
export function SkinItem({
  x,
  y,
  width,
  height,
  className,
  style,
  children,
}: {
  x: number;
  y: number;
  width?: number;
  height?: number;
  className?: string;
  style?: CSSProperties;
  children?: ReactNode;
}) {
  return (
    <div
      className={withClass("nova-skin-item", className)}
      style={{ position: "absolute", left: x, top: y, width, height, ...style }}
    >
      {children}
    </div>
  );
}

/** The uniform scale that fits a `width` x `height` design into `box`. */
export function skinScale(
  box: { width: number; height: number },
  width: number,
  height: number,
  fit: "contain" | "cover" = "contain",
): number {
  if (!(width > 0 && height > 0 && box.width > 0 && box.height > 0)) return 1;
  const x = box.width / width;
  const y = box.height / height;
  return fit === "contain" ? Math.min(x, y) : Math.max(x, y);
}

/** The skin's exact scale, with listeners: an external store for `useSkinScale`. */
function createScale() {
  let scale = 1;
  const listeners = new Set<() => void>();
  return {
    get: () => scale,
    set: (next: number) => {
      if (next === scale) return;
      scale = next;
      for (const listener of listeners) listener();
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

/** `Skin` props. */
export type SkinProps = {
  /** The design's size in its own pixels: plugin.toml's `[ui] size` for a "scale" layout. */
  width: number;
  /** The design's height in its own pixels. */
  height: number;
  /** Drawn under everything, at the design's size. */
  background?: ImageSource;
  /** "contain" (default) shows the whole design, letterboxed if the window's shape
   * differs; "cover" fills the window and crops. With `keep_aspect_ratio` (the default for
   * `layout = "scale"`) the window keeps the design's shape and both are the same. */
  fit?: "contain" | "cover";
  /** Images to load and decode before the skin is shown (the background is included), so
   * it appears whole rather than piece by piece. Shown anyway after `revealAfter` ms. */
  images?: readonly ImageSource[];
  /** Milliseconds to wait for `images` before showing the skin anyway. Default 2000. */
  revealAfter?: number;
  /** CSS image-rendering for the design: "auto" (smooth) or "pixelated" for pixel art. */
  imageRendering?: "auto" | "pixelated";
  /** Added to the outer element's `nova-skin` class. */
  className?: string;
  /** Children are placed in design pixels (`SkinItem`, or absolute positioning). */
  children?: ReactNode;
};

/**
 * A fixed design laid out in its own pixels and scaled uniformly to fill its parent (the
 * editor window): the pairing for image-based skins and plugin.toml `layout = "scale"`.
 * Images are picked for the display density times the scale, so they stay sharp when the
 * window grows; the scale is applied before the browser paints each resize (no lag
 * frame), and drawn with a transform, not zoom, so text and vectors re-rasterise crisply.
 */
export function Skin({
  width,
  height,
  background,
  fit = "contain",
  images = [],
  revealAfter = 2000,
  imageRendering = "auto",
  className,
  children,
}: SkinProps) {
  const outer = useRef<HTMLDivElement>(null);
  const design = useRef<HTMLDivElement>(null);
  // The exact scale lives outside React state, so a resize drag re-renders nothing but
  // what asks for it (`useSkinScale`); image density follows it in steps.
  const [exact] = useState(createScale);
  const [density, setDensity] = useState(1);
  const skin = useMemo(() => ({ density, scale: exact.get, subscribe: exact.subscribe }), [density, exact]);
  const [revealed, setRevealed] = useState(images.length === 0 && background === undefined);
  const ratio = useDevicePixelRatio();

  useLayoutEffect(() => {
    const element = outer.current;
    if (!element) return;
    const apply = () => {
      const scale = skinScale({ width: element.clientWidth, height: element.clientHeight }, width, height, fit);
      if (design.current) {
        design.current.style.transform = `translate(-50%, -50%) scale(${scale})`;
        design.current.dataset.scale = scale.toFixed(4);
      }
      exact.set(scale);
      setDensity(Math.max(0.5, Math.ceil(scale * 2) / 2));
    };
    apply();
    if (typeof ResizeObserver === "undefined") return;
    // Resize observations are delivered after layout and before paint, so the new scale
    // lands in the same frame as the new window size.
    const observer = new ResizeObserver(apply);
    observer.observe(element);
    return () => observer.disconnect();
  }, [width, height, fit, exact]);

  const sources = background === undefined ? images : [background, ...images];
  const urls = sources.map((source) => imageFor(source, ratio * density)).join("\n");
  useEffect(() => {
    if (revealed) return;
    let live = true;
    const timer = setTimeout(() => live && setRevealed(true), revealAfter);
    void preloadImages(urls.split("\n").filter(Boolean)).then(() => live && setRevealed(true));
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [urls, revealAfter, revealed]);

  return (
    <SkinContext.Provider value={skin}>
      <div ref={outer} className={withClass("nova-skin", className)} data-ready={revealed ? "true" : "false"}>
        <div
          ref={design}
          className="nova-skin-design"
          style={{ width, height, imageRendering, visibility: revealed ? undefined : "hidden" }}
        >
          {background !== undefined && (
            <SkinImage src={background} width={width} height={height} className="nova-skin-background" />
          )}
          {children}
        </div>
      </div>
    </SkinContext.Provider>
  );
}
