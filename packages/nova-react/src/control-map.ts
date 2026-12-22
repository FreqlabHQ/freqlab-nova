// Which parameter each control on the page edits, for hosts that ask about a control rather
// than a parameter. Every nova-react control carries its parameter key in `data-param`
// (`useParamDrag` adds it; put it on your own controls too). From that:
//
// - VST3 hosts ask which parameter is under a point (`IParameterFinder`: Cubase's Quick
//   Controls and control-surface learn). The plugin must answer at once and the page can't,
//   so the page keeps the plugin's copy of its control boxes current (`reportControls`).
// - Pro Tools takes Command+Control clicks on a control (its automation menu and lane; on
//   Windows Ctrl+Start). Where the host says it does (`controlClicks`), those clicks go to
//   the host and the control never sees them.
import type { ControlBox, NovaClient } from "@freqlab/nova-core";

/** The attribute that names a control's parameter. */
export const PARAM_ATTRIBUTE = "data-param";

const SELECTOR = `[${PARAM_ATTRIBUTE}]`;

const keyOf = (element: Element | null | undefined) => element?.getAttribute(PARAM_ATTRIBUTE)?.trim();

/** The parameter of the control at or around `target`, if any. */
export function paramKeyAt(target: EventTarget | null): string | undefined {
  const element = target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
  return keyOf(element?.closest(SELECTOR)) || undefined;
}

/**
 * The factor from `getBoundingClientRect` to the editor's CSS pixels while the root is
 * zoomed (`setUserScale`). Engines disagree on whether boxes inside a CSS-zoomed element
 * are reported zoomed, so the root's own box decides: it spans the viewport either way.
 */
export function zoomCorrection(rootWidth: number, viewportWidth: number, zoom: number): number {
  if (!(zoom > 0) || zoom === 1 || !(rootWidth > 0)) return 1;
  return Math.abs(rootWidth * zoom - viewportWidth) < Math.abs(rootWidth - viewportWidth) ? zoom : 1;
}

/** The boxes of the visible controls under `root`, in CSS pixels of the editor: one per
 * control, its outermost element (a knob names its parameter on its dial and around it). */
export function measureControls(root: ParentNode, correction = 1): ControlBox[] {
  const boxes: ControlBox[] = [];
  for (const element of root.querySelectorAll(SELECTOR)) {
    const key = keyOf(element);
    if (!key || keyOf(element.parentElement?.closest(SELECTOR)) === key) continue;
    const rect = element.getBoundingClientRect();
    if (!(rect.width > 0 && rect.height > 0)) continue;
    boxes.push({
      key,
      x: Math.round(rect.left * correction),
      y: Math.round(rect.top * correction),
      width: Math.round(rect.width * correction),
      height: Math.round(rect.height * correction),
    });
  }
  return boxes;
}

/** Command+Control on macOS, Ctrl+Start on Windows: what Pro Tools reserves on a control
 * (AAX's Command and Control modifiers). */
export function isHostControlClick(event: { ctrlKey: boolean; metaKey: boolean }): boolean {
  return event.ctrlKey && event.metaKey;
}

/** Pointer and mouse events of a click that the control must not see once the host has it. */
const CLICK_EVENTS = ["pointerup", "mousedown", "mouseup", "click", "auxclick", "dblclick", "contextmenu"] as const;

function movesControls(record: MutationRecord): boolean {
  if (record.type === "attributes") return true;
  const elements = (nodes: NodeList) => Array.prototype.some.call(nodes, (node: Node) => node.nodeType === 1);
  return elements(record.addedNodes) || elements(record.removedNodes);
}

/** How long after a change the boxes are measured again: one measurement per burst. */
const SETTLE_MS = 50;

/** The part of the client a `ControlTracker` uses. */
export type TrackedClient = Pick<NovaClient, "store" | "reportControls" | "controlClick">;

/**
 * Keeps the plugin's copy of the control boxes current and hands host control clicks over.
 * One per page; `NovaProvider` starts it inside a plugin.
 */
export class ControlTracker {
  private stops: (() => void)[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private last = "";

  constructor(
    private readonly client: TrackedClient,
    private readonly win: Window = window,
  ) {}

  /** Starts tracking. `layout` reports control boxes (only VST3 hosts ask for them). */
  start({ layout }: { layout: boolean }): void {
    this.stop();
    const win = this.win;
    const listen = <K extends keyof WindowEventMap>(
      type: K,
      listener: (event: WindowEventMap[K]) => void,
      options?: AddEventListenerOptions,
    ) => {
      win.addEventListener(type, listener, options);
      this.stops.push(() => win.removeEventListener(type, listener, options));
    };

    // Capture on the window runs before React's listeners on its root. A click the host
    // takes is stopped here; this returns its parameter.
    const hostClick = (event: MouseEvent) => {
      if (!this.client.store.getState().controlClicks || !isHostControlClick(event)) return undefined;
      const key = paramKeyAt(event.target);
      if (key === undefined) return undefined;
      event.preventDefault();
      event.stopImmediatePropagation();
      return key;
    };
    listen(
      "pointerdown",
      (event) => {
        const key = hostClick(event);
        if (key !== undefined) void this.client.controlClick(key, event.button === 2);
      },
      { capture: true },
    );
    for (const type of CLICK_EVENTS) listen(type, hostClick, { capture: true });

    if (!layout) return;
    const schedule = () => this.schedule();
    listen("resize", schedule);
    listen("scroll", schedule, { capture: true, passive: true });
    // Page switches and reveals that animate settle at their end; images and fonts that
    // finish loading can move what's around them.
    listen("transitionend", schedule, { capture: true });
    listen("animationend", schedule, { capture: true });
    listen("load", schedule, { capture: true });
    const doc = win.document;
    // Elements added or removed and class or visibility changes; not text (a value
    // display changes every frame of a drag) or inline styles (a fill's width).
    const mutations = new MutationObserver((records) => {
      if (records.some(movesControls)) schedule();
    });
    mutations.observe(doc.documentElement, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: [PARAM_ATTRIBUTE, "class", "hidden"],
    });
    this.stops.push(() => mutations.disconnect());
    if (typeof ResizeObserver === "function") {
      const sizes = new ResizeObserver(schedule);
      sizes.observe(doc.documentElement);
      this.stops.push(() => sizes.disconnect());
    }
    this.measure();
  }

  stop(): void {
    for (const stop of this.stops.splice(0)) stop();
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
    this.last = "";
  }

  /** Measures soon, once per burst of changes. A timer rather than an animation frame:
   * frames stop while the host hides the editor, and the host may still ask. */
  private schedule(): void {
    if (this.timer !== undefined) return;
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.measure();
    }, SETTLE_MS);
  }

  private measure(): void {
    const doc = this.win.document;
    const root = doc.documentElement;
    const zoom = Number.parseFloat(this.win.getComputedStyle(root).zoom || "1");
    const correction = zoomCorrection(root.getBoundingClientRect().width, this.win.innerWidth, zoom);
    const boxes = measureControls(doc, correction);
    const serialized = JSON.stringify(boxes);
    if (serialized === this.last) return;
    this.last = serialized;
    this.client.reportControls(boxes);
  }
}
