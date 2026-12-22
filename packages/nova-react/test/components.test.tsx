// @vitest-environment happy-dom
import { fnv1a32, type GeneratedBindings, type ParamSpec } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { bufferToBase64, encodeBatch } from "@freqlab/nova-core/testing";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import {
  ABToggle,
  Choice,
  Knob,
  Meter,
  NovaProvider,
  NumberField,
  ParamPanel,
  paramKeyAt,
  PianoKeyboard,
  PresetBrowser,
  Slider,
  Toggle,
  UndoButtons,
  XYPad,
} from "../src";
import { traceWaveform } from "../src/components";

/** The points `traceWaveform` draws, in order. */
function tracedPoints(data: number[], width: number, height: number, gain?: number): [number, number][] {
  const points: [number, number][] = [];
  const record = (x: number, y: number) => void points.push([x, y]);
  traceWaveform({ moveTo: record, lineTo: record }, data, width, height, gain);
  return points;
}

const spec = (key: string, extra: Partial<ParamSpec>): ParamSpec => ({
  key,
  id: fnv1a32(key),
  name: key,
  kind: "float",
  min: 0,
  max: 1,
  default: 0,
  unit: "",
  taper: "linear",
  skew: 1,
  precision: 2,
  choices: [],
  group: "",
  automatable: true,
  bypass: false,
  ...extra,
});
const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test",
    name: "Test",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    gain: spec("gain", { min: -60, max: 12, unit: "dB", precision: 1 }),
    mode: spec("mode", { kind: "choice", max: 2, choices: ["Clean", "Warm", "Space"] }),
    lowcut: spec("lowcut", { kind: "bool", name: "Low Cut" }),
    x: spec("x", {}),
    y: spec("y", {}),
  },
  signals: {},
};

/** The store's state for a parameter the bindings declare. */
function paramState(client: ReturnType<typeof connectBrowser>, key: string) {
  const state = client.store.getState().params[key];
  if (!state) throw new Error(`no parameter "${key}" in the store`);
  return state;
}

async function setup(ui: React.ReactNode) {
  const client = connectBrowser(bindings, { signals: [] });
  await client.ready;
  render(<NovaProvider client={client}>{ui}</NovaProvider>);
  const value = (key: string) => paramState(client, key).value;
  return { client, value };
}

afterEach(() => cleanup());

const wait = () => act(() => new Promise((resolve) => setTimeout(resolve, 20)));

describe("components", () => {
  it("Toggle switches a bool and Choice picks from tabs or a dropdown", async () => {
    const { client, value } = await setup(
      <>
        <Toggle param={"lowcut"} />
        <Choice param={"mode"} />
        <Choice param={"mode"} variant="select" label="Mode list" />
      </>,
    );
    const toggle = screen.getByRole("switch", { name: "Low Cut" });
    fireEvent.click(toggle);
    await wait();
    expect(value("lowcut")).toBe(1);
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(screen.getByRole("radio", { name: "Space" }));
    await wait();
    expect(value("mode")).toBe(2);
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "1" } });
    await wait();
    expect(value("mode")).toBe(1);
    client.dispose();
  });

  it("Slider moves with arrow keys and resets on double-click; NumberField takes units", async () => {
    const { client, value } = await setup(
      <>
        <Slider param={"gain"} />
        <NumberField param={"gain"} label="Gain value" />
      </>,
    );
    const slider = screen.getByRole("slider", { name: "gain" });
    const before = value("gain");
    fireEvent.keyDown(slider, { key: "ArrowUp" });
    await wait();
    expect(value("gain")).toBeGreaterThan(before);
    fireEvent.doubleClick(slider);
    await wait();
    expect(value("gain")).toBe(0);
    const field = screen.getByLabelText<HTMLInputElement>("Gain value");
    fireEvent.focus(field);
    fireEvent.change(field, { target: { value: "-9 dB" } });
    fireEvent.blur(field);
    await wait();
    expect(value("gain")).toBe(-9);
    client.dispose();
  });

  it("XYPad sets both parameters in one gesture each", async () => {
    const { client, value } = await setup(<XYPad x={"x"} y={"y"} />);
    const pad = screen.getByRole("slider", { name: "x / y" });
    pad.getBoundingClientRect = () => ({
      left: 0,
      top: 0,
      width: 100,
      height: 100,
      right: 100,
      bottom: 100,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    pad.setPointerCapture = () => undefined;
    fireEvent.pointerDown(pad, { clientX: 25, clientY: 25, pointerId: 1 });
    fireEvent.pointerUp(pad, { pointerId: 1 });
    await wait();
    expect(value("x")).toBeCloseTo(0.25, 2);
    expect(value("y")).toBeCloseTo(0.75, 2);
    client.dispose();
  });

  it("PresetBrowser saves a user preset; ABToggle and UndoButtons drive their hooks", async () => {
    const { client, value } = await setup(
      <>
        <PresetBrowser />
        <ABToggle />
        <UndoButtons />
      </>,
    );
    fireEvent.change(screen.getByLabelText("Preset name"), { target: { value: "Bright" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await wait();
    expect(screen.getByRole("option", { name: "Bright" })).toBeTruthy();
    // A typed value is one undo step.
    await act(() => client.setText("gain", "-12"));
    await wait();
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    await wait();
    expect(value("gain")).toBe(0);
    fireEvent.click(screen.getByRole("button", { name: "B" }));
    await wait();
    expect(screen.getByRole("button", { name: "B" }).getAttribute("aria-pressed")).toBe("true");
    client.dispose();
  });
});

describe("controls name their parameter", () => {
  it("every built-in control carries its key in data-param, so hosts can find it", async () => {
    await setup(
      <>
        <Knob param={"gain"} />
        <Toggle param={"lowcut"} />
        <Choice param={"mode"} />
        <Slider param={"x"} label="Slide" />
        <NumberField param={"y"} label="Typed" />
        <XYPad x={"x"} y={"y"} label="Pad" />
      </>,
    );
    expect(paramKeyAt(screen.getByRole("slider", { name: "gain" }))).toBe("gain");
    expect(paramKeyAt(screen.getByRole("switch", { name: "Low Cut" }))).toBe("lowcut");
    expect(paramKeyAt(screen.getByRole("radio", { name: "Warm" }))).toBe("mode");
    expect(paramKeyAt(screen.getByRole("slider", { name: "Slide" }))).toBe("x");
    expect(paramKeyAt(screen.getByRole("textbox"))).toBe("y");
    expect(paramKeyAt(screen.getByRole("slider", { name: "Pad" }))).toBe("x");
  });

  it("the parameter view's sliders say the value as text, and value buttons say whose value", async () => {
    const { client } = await setup(
      <>
        <ParamPanel keys={["gain"]} />
        <Knob param={"y"} label="Tone" />
      </>,
    );
    act(() => client.set("gain", -12));
    const panel = within(screen.getByRole("group", { name: "Parameters" }));
    expect(panel.getByRole("slider", { name: "gain" }).getAttribute("aria-valuetext")).toBe("-12.0 dB");
    expect(panel.getByRole("button", { name: "gain: -12.0 dB, type a value" }).textContent).toBe("-12.0 dB");
    expect(screen.getByRole("button", { name: "Tone: 0.00, type a value" }).textContent).toBe("0.00");
  });
});

describe("gestures always close", () => {
  /** Counts begin/end commands and notes the client sends. */
  function spy(client: ReturnType<typeof connectBrowser>) {
    const calls: string[] = [];
    const invoke = client.runtime.invoke.bind(client.runtime);
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
      if (command === "nova.param.begin" || command === "nova.param.end") calls.push(command.slice(11));
      if (command === "nova.notes.send") {
        for (const note of (args?.notes as { on: boolean; key: number }[]) ?? [])
          calls.push(`${note.on ? "on" : "off"}:${note.key}`);
      }
      return invoke(command, args as never);
    };
    return calls;
  }

  const sized = (element: HTMLElement) => {
    element.getBoundingClientRect = () => ({
      left: 0,
      top: 0,
      width: 100,
      height: 100,
      right: 100,
      bottom: 100,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    element.setPointerCapture = () => undefined;
  };

  it("a cancelled pointer, a second pointer, a right-click and unmounting never leave a gesture open", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    const { unmount } = render(
      <NovaProvider client={client}>
        <Slider param={"gain"} />
      </NovaProvider>,
    );
    const slider = screen.getByRole("slider", { name: "gain" });
    sized(slider);
    fireEvent.pointerDown(slider, { button: 2, clientX: 50, pointerId: 1 });
    expect(calls).toEqual([]);
    fireEvent.pointerDown(slider, { button: 0, clientX: 50, pointerId: 1 });
    fireEvent.pointerDown(slider, { button: 0, clientX: 60, pointerId: 2 });
    fireEvent.pointerCancel(slider, { pointerId: 1 });
    expect(calls).toEqual(["begin", "end"]);
    fireEvent.pointerDown(slider, { button: 0, clientX: 70, pointerId: 3 });
    unmount();
    await wait();
    expect(calls).toEqual(["begin", "end", "begin", "end"]);
    client.dispose();
  });

  it("the keyboard releases a held note when the pointer is cancelled or the keyboard goes away", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    const { container, unmount } = render(
      <NovaProvider client={client}>
        <PianoKeyboard first={60} last={64} />
      </NovaProvider>,
    );
    const key = container.querySelector('[data-note="60"]') as SVGRectElement;
    (key as unknown as HTMLElement).setPointerCapture = () => undefined;
    fireEvent.pointerDown(key, { button: 0, pointerId: 1 });
    fireEvent.pointerCancel(container.querySelector("svg")!, { pointerId: 1 });
    fireEvent.pointerDown(key, { button: 0, pointerId: 2 });
    unmount();
    await wait();
    expect(calls).toEqual(["on:60", "off:60", "on:60", "off:60"]);
    client.dispose();
  });

  it("NumberField discards a draft on Escape", async () => {
    const { client, value } = await setup(<NumberField param={"gain"} label="Gain field" />);
    const field = screen.getByLabelText<HTMLInputElement>("Gain field");
    fireEvent.focus(field);
    fireEvent.change(field, { target: { value: "-9" } });
    fireEvent.keyDown(field, { key: "Escape" });
    fireEvent.blur(field);
    await wait();
    expect(value("gain")).toBe(0);
    client.dispose();
  });

  it("Meter draws a peak signal and PianoKeyboard lights the notes signal", async () => {
    const meterBindings: GeneratedBindings = {
      ...bindings,
      signals: {
        "output.peak": { key: "output.peak", id: fnv1a32("output.peak"), kind: "peak", source: "output", size: 1 },
        notes: { key: "notes", id: fnv1a32("notes"), kind: "notes", source: "output", size: 64 },
      },
    };
    // A stub engine: browser mode then streams no synthetic frames over the test's own.
    const engine = {
      connect: () => undefined,
      setParam: () => undefined,
      notes: () => undefined,
      midi: () => undefined,
      data: () => undefined,
      message: () => undefined,
    };
    const client = connectBrowser(meterBindings, { signals: [], engine });
    await client.ready;
    const { container } = render(
      <NovaProvider client={client}>
        <Meter signal={"output.peak"} />
        <PianoKeyboard first={60} last={64} signal={"notes"} />
      </NovaProvider>,
    );
    const batch = encodeBatch([
      { id: fnv1a32("output.peak"), kind: 1, sequence: 1, sampleRate: 48000, samplePosition: 0, data: [0.5] },
      { id: fnv1a32("notes"), kind: 5, sequence: 1, sampleRate: 48000, samplePosition: 0, data: [62, 0.8, 0, -1] },
    ]);
    window.__novaSignals?.("base64", bufferToBase64(batch));
    await act(() => new Promise((resolve) => setTimeout(resolve, 120)));
    const bar = container.querySelector(".nova-meter-bar") as HTMLElement;
    expect(bar.style.transform).toMatch(/scaleX\(0\.\d+\)/);
    expect(container.querySelector('[data-note="62"]')?.hasAttribute("data-on")).toBe(true);
    expect(container.querySelector('[data-note="60"]')?.hasAttribute("data-on")).toBe(false);
    client.dispose();
  });
});

describe("Scope", () => {
  it("fills between each point's minimum and maximum", () => {
    // Two points: [min, max] = [-0.5, 0.5] and [0, 1], on a 100 × 200 canvas.
    const outline = tracedPoints([-0.5, 0.5, 0, 1], 100, 200);
    // Top edge left to right (the maxima), then the bottom edge back (the minima).
    expect(outline).toEqual([
      [0, 100 - 0.5 * 90],
      [100, 100 - 1 * 90],
      [100, 100 - 0 * 90],
      [0, 100 + 0.5 * 90],
    ]);
    expect(tracedPoints([], 100, 200)).toEqual([]);
    // Gain scales and clips.
    expect(tracedPoints([0, 0.5], 10, 200, 4)[0]?.[1]).toBe(100 - 90);
  });
});
