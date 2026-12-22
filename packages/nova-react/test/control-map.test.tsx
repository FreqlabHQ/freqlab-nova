// @vitest-environment happy-dom
import type { ControlBox } from "@freqlab/nova-core";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ControlTracker, isHostControlClick, measureControls, paramKeyAt, zoomCorrection } from "../src/control-map";

function box(element: Element, left: number, top: number, width: number, height: number) {
  element.getBoundingClientRect = () => ({
    left,
    top,
    width,
    height,
    x: left,
    y: top,
    right: left + width,
    bottom: top + height,
    toJSON: () => ({}),
  });
}

function page(html: string): HTMLElement {
  document.body.innerHTML = html;
  return document.body;
}

afterEach(() => {
  document.body.innerHTML = "";
  vi.useRealTimers();
});

describe("paramKeyAt", () => {
  it("finds the parameter of the control around an element or text", () => {
    page(`<div data-param="cutoff"><span id="inner">Cutoff</span></div><p id="other">x</p>`);
    const inner = document.getElementById("inner")!;
    expect(paramKeyAt(inner)).toBe("cutoff");
    expect(paramKeyAt(inner.firstChild)).toBe("cutoff");
    expect(paramKeyAt(document.getElementById("other"))).toBeUndefined();
    expect(paramKeyAt(null)).toBeUndefined();
  });

  it("takes the innermost control", () => {
    page(`<div data-param="row"><button data-param="knob" id="dial"></button></div>`);
    expect(paramKeyAt(document.getElementById("dial"))).toBe("knob");
  });
});

describe("zoomCorrection", () => {
  it("scales boxes up only when the engine reports them unzoomed", () => {
    expect(zoomCorrection(400, 800, 2)).toBe(2);
    expect(zoomCorrection(800, 800, 2)).toBe(1);
    expect(zoomCorrection(800, 800, 1)).toBe(1);
    expect(zoomCorrection(0, 800, 2)).toBe(1);
    expect(zoomCorrection(400, 800, Number.NaN)).toBe(1);
  });
});

describe("measureControls", () => {
  it("measures visible controls in editor pixels", () => {
    const root = page(
      `<div data-param="gain" id="a"></div><div data-param="mix" id="b"></div><div data-param=" " id="c"></div>`,
    );
    box(document.getElementById("a")!, 10.4, 20, 50, 60);
    box(document.getElementById("b")!, 0, 0, 0, 0);
    box(document.getElementById("c")!, 0, 0, 10, 10);
    expect(measureControls(root)).toEqual([{ key: "gain", x: 10, y: 20, width: 50, height: 60 }]);
    expect(measureControls(root, 2)).toEqual([{ key: "gain", x: 21, y: 40, width: 100, height: 120 }]);
  });

  it("reports a control once when its parts name the same parameter", () => {
    const root = page(`<div data-param="gain" id="knob"><button data-param="gain" id="dial"></button></div>`);
    box(document.getElementById("knob")!, 0, 0, 60, 90);
    box(document.getElementById("dial")!, 2, 2, 56, 56);
    expect(measureControls(root)).toEqual([{ key: "gain", x: 0, y: 0, width: 60, height: 90 }]);
  });
});

describe("isHostControlClick", () => {
  it("is Command+Control (Ctrl+Start on Windows), with or without Option", () => {
    expect(isHostControlClick({ ctrlKey: true, metaKey: true })).toBe(true);
    expect(isHostControlClick({ ctrlKey: true, metaKey: false })).toBe(false);
    expect(isHostControlClick({ ctrlKey: false, metaKey: true })).toBe(false);
  });
});

function trackedClient(controlClicks: boolean, handled = true) {
  const reports: ControlBox[][] = [];
  const clicks: [string, boolean][] = [];
  const client = {
    store: { getState: () => ({ controlClicks }) },
    reportControls: (boxes: readonly ControlBox[]) => {
      reports.push([...boxes]);
    },
    controlClick: async (key: string, secondary: boolean) => {
      clicks.push([key, secondary]);
      return handled;
    },
  };
  return { client: client as unknown as ConstructorParameters<typeof ControlTracker>[0], reports, clicks };
}

const click = (target: Element, type: string, init: MouseEventInit & { button?: number }) => {
  const Event = type.startsWith("pointer") ? PointerEvent : MouseEvent;
  const event = new Event(type, { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  return event;
};

describe("ControlTracker", () => {
  it("reports the control boxes once per change and again after the page changes", async () => {
    vi.useFakeTimers();
    page(`<div data-param="gain" id="a"></div>`);
    box(document.getElementById("a")!, 5, 5, 40, 40);
    const { client, reports } = trackedClient(false);
    const tracker = new ControlTracker(client);
    tracker.start({ layout: true });
    expect(reports).toEqual([[{ key: "gain", x: 5, y: 5, width: 40, height: 40 }]]);

    // Text changing (a value display mid-drag) doesn't measure again.
    document.getElementById("a")!.textContent = "-3.0 dB";
    await vi.advanceTimersByTimeAsync(100);
    expect(reports).toHaveLength(1);

    const added = document.createElement("div");
    added.setAttribute("data-param", "mix");
    box(added, 50, 5, 40, 40);
    document.body.append(added);
    await vi.advanceTimersByTimeAsync(100);
    expect(reports).toHaveLength(2);
    expect(reports[1]!.map((b) => b.key)).toEqual(["gain", "mix"]);

    // A resize that moves nothing sends nothing.
    window.dispatchEvent(new Event("resize"));
    await vi.advanceTimersByTimeAsync(100);
    expect(reports).toHaveLength(2);

    tracker.stop();
    added.remove();
    await vi.advanceTimersByTimeAsync(100);
    expect(reports).toHaveLength(2);
  });

  it("reports nothing without layout", () => {
    page(`<div data-param="gain"></div>`);
    const { client, reports } = trackedClient(false);
    const tracker = new ControlTracker(client);
    tracker.start({ layout: false });
    expect(reports).toEqual([]);
    tracker.stop();
  });

  it("hands Command+Control clicks on a control to a host that takes them", () => {
    page(`<button data-param="gain" id="a"><span id="label">Gain</span></button><button id="plain"></button>`);
    const control = document.getElementById("a")!;
    const seen: string[] = [];
    for (const type of ["pointerdown", "pointerup", "click", "contextmenu"])
      control.addEventListener(type, () => seen.push(type));
    const { client, clicks } = trackedClient(true);
    const tracker = new ControlTracker(client);
    tracker.start({ layout: false });

    const down = click(document.getElementById("label")!, "pointerdown", {
      ctrlKey: true,
      metaKey: true,
      altKey: true,
    });
    click(control, "pointerup", { ctrlKey: true, metaKey: true });
    click(control, "click", { ctrlKey: true, metaKey: true });
    click(control, "contextmenu", { ctrlKey: true, metaKey: true });
    click(control, "pointerdown", { ctrlKey: true, metaKey: true, button: 2 });
    expect(clicks).toEqual([
      ["gain", false],
      ["gain", true],
    ]);
    expect(down.defaultPrevented).toBe(true);
    expect(seen).toEqual([]);

    // Other clicks, and Command+Control clicks off a control, reach the page.
    click(control, "pointerdown", { ctrlKey: true });
    click(control, "click", {});
    click(document.getElementById("plain")!, "pointerdown", { ctrlKey: true, metaKey: true });
    expect(seen).toEqual(["pointerdown", "click"]);
    expect(clicks).toHaveLength(2);
    tracker.stop();
  });

  it("leaves every click to the page when the host takes none", () => {
    page(`<button data-param="gain" id="a"></button>`);
    const control = document.getElementById("a")!;
    const seen: string[] = [];
    control.addEventListener("pointerdown", () => seen.push("pointerdown"));
    const { client, clicks } = trackedClient(false);
    const tracker = new ControlTracker(client);
    tracker.start({ layout: false });
    click(control, "pointerdown", { ctrlKey: true, metaKey: true });
    expect(seen).toEqual(["pointerdown"]);
    expect(clicks).toEqual([]);
    tracker.stop();
  });
});
