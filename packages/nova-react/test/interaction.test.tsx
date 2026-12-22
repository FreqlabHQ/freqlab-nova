// @vitest-environment happy-dom
import { fnv1a32, type GeneratedBindings, type ParamSpec } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  Choice,
  Knob,
  NovaProvider,
  NumberField,
  ParamPanel,
  PianoKeyboard,
  PresetBrowser,
  Slider,
  XYPad,
  useParamDrag,
  useSignalFrame,
} from "../src";
import { presetSelection } from "../src/PresetBrowser";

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
    cutoff: spec("cutoff", { min: 20, max: 20000, unit: "Hz", default: 1803, taper: "log" }),
    mode: spec("mode", { kind: "choice", max: 2, choices: ["Clean", "Warm", "Space"] }),
    reduction: spec("reduction", { min: 0, max: 24, unit: "dB", readonly: true, automatable: false }),
    x: spec("x", {}),
    y: spec("y", {}),
  },
  signals: { scope: { key: "scope", id: fnv1a32("scope"), kind: "waveform", source: "output", size: 2 } },
};

/** Records begin/end, set/setText and notes as the client sends them. */
function spy(client: ReturnType<typeof connectBrowser>) {
  const calls: string[] = [];
  const invoke = client.runtime.invoke.bind(client.runtime);
  (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
    const key = Object.values(bindings.params).find((candidate) => candidate.id === args?.id)?.key;
    if (command === "nova.param.begin" || command === "nova.param.end") calls.push(`${command.slice(11)}:${key}`);
    if (command === "nova.param.setText") calls.push(`setText:${key}`);
    if (command === "nova.notes.send") {
      for (const note of (args?.notes as { on: boolean; key: number }[]) ?? [])
        calls.push(`${note.on ? "on" : "off"}:${note.key}`);
    }
    return invoke(command, args as never);
  };
  return calls;
}

async function setup(ui: React.ReactNode) {
  const client = connectBrowser(bindings, { signals: [] });
  await client.ready;
  const calls = spy(client);
  const view = render(<NovaProvider client={client}>{ui}</NovaProvider>);
  const state = (key: string) => {
    const found = client.store.getState().params[key];
    if (!found) throw new Error(`no parameter "${key}" in the store`);
    return found;
  };
  return { client, calls, state, ...view };
}

const wait = () => act(() => new Promise((resolve) => setTimeout(resolve, 20)));
const gestures = (calls: string[]) => calls.filter((call) => call.startsWith("begin") || call.startsWith("end"));

afterEach(() => cleanup());

describe("ParamPanel", () => {
  it("opens a key gesture only on value keys, and closes it on blur and unmount", async () => {
    const { client, calls, unmount } = await setup(<ParamPanel keys={["gain"]} />);
    const slider = screen.getByRole("slider", { name: "gain" });
    fireEvent.keyDown(slider, { key: "Tab" });
    fireEvent.keyDown(slider, { key: "Shift" });
    expect(gestures(calls)).toEqual([]);
    fireEvent.keyDown(slider, { key: "ArrowRight" });
    // The keyup lands elsewhere (focus moved): blur closes it.
    fireEvent.blur(slider);
    expect(gestures(calls)).toEqual(["begin:gain", "end:gain"]);
    fireEvent.keyDown(slider, { key: "ArrowRight" });
    unmount();
    await wait();
    expect(gestures(calls)).toEqual(["begin:gain", "end:gain", "begin:gain", "end:gain"]);
    client.dispose();
  });

  it("leaves an unchanged typed value alone", async () => {
    const { client, calls, state } = await setup(<ParamPanel keys={["cutoff"]} />);
    const shown = state("cutoff").text;
    fireEvent.click(screen.getByRole("button", { name: `cutoff: ${shown}, type a value` }));
    const field = screen.getByLabelText("cutoff value");
    fireEvent.blur(field);
    await wait();
    expect(calls).not.toContain("setText:cutoff");
    expect(state("cutoff").value).toBeCloseTo(1803, 0);
    client.dispose();
  });

  it("shows read-only outputs without an editable control", async () => {
    const { client, container } = await setup(<ParamPanel />);
    const row = container.querySelector('[data-param="reduction"]')!;
    expect(row.hasAttribute("data-readonly")).toBe(true);
    expect(row.querySelector("input")).toBeNull();
    expect(row.querySelector("button")).toBeNull();
    expect(screen.getAllByRole("slider").map((slider) => slider.getAttribute("aria-label"))).not.toContain("reduction");
    client.dispose();
  });
});

describe("typed values", () => {
  it("Knob and NumberField set nothing for an empty or unchanged draft", async () => {
    const { client, calls } = await setup(
      <>
        <Knob param={"cutoff"} />
        <NumberField param={"gain"} label="Gain field" />
      </>,
    );
    fireEvent.click(screen.getByTitle("Click to type a value"));
    const knobField = screen.getByLabelText("cutoff value");
    fireEvent.change(knobField, { target: { value: "  " } });
    fireEvent.keyDown(knobField, { key: "Enter" });
    const field = screen.getByLabelText("Gain field");
    fireEvent.focus(field);
    fireEvent.blur(field);
    await wait();
    expect(calls.filter((call) => call.startsWith("setText"))).toEqual([]);
    fireEvent.focus(field);
    fireEvent.change(field, { target: { value: "-6 dB" } });
    fireEvent.keyDown(field, { key: "Enter" });
    fireEvent.blur(field);
    await wait();
    expect(calls.filter((call) => call.startsWith("setText"))).toEqual(["setText:gain"]);
    client.dispose();
  });
});

function DragProbe() {
  return <div aria-label="probe" {...useParamDrag("gain")} />;
}

describe("useParamDrag and Slider", () => {
  it("closes a key gesture on blur and keeps aria-valuenow current", async () => {
    const { client, calls } = await setup(<DragProbe />);
    const probe = screen.getByRole("slider", { name: "probe" });
    fireEvent.keyDown(probe, { key: "ArrowUp" });
    fireEvent.keyDown(probe, { key: "ArrowUp" });
    fireEvent.blur(probe);
    expect(gestures(calls)).toEqual(["begin:gain", "end:gain"]);
    await act(() => client.setText("gain", "12"));
    expect(probe.getAttribute("aria-valuenow")).toBe("1");
    expect(probe.getAttribute("aria-valuetext")).toBe("12.0 dB");
    client.dispose();
  });

  it("Slider keys work like a Knob's: a held key is one gesture, PageUp and Home/End too", async () => {
    const { client, calls, state } = await setup(<Slider param={"gain"} />);
    const slider = screen.getByRole("slider", { name: "gain" });
    const start = state("gain").normalized;
    for (let i = 0; i < 3; i += 1) fireEvent.keyDown(slider, { key: "ArrowRight", repeat: i > 0 });
    fireEvent.keyUp(slider, { key: "ArrowRight" });
    expect(gestures(calls)).toEqual(["begin:gain", "end:gain"]);
    expect(state("gain").normalized).toBeCloseTo(start + 0.03, 5);
    fireEvent.keyDown(slider, { key: "PageUp" });
    fireEvent.keyUp(slider, { key: "PageUp" });
    expect(state("gain").normalized).toBeCloseTo(start + 0.13, 5);
    fireEvent.keyDown(slider, { key: "End" });
    fireEvent.keyUp(slider, { key: "End" });
    expect(state("gain").normalized).toBe(1);
    expect(slider.getAttribute("aria-valuemax")).toBe("1");
    expect(slider.getAttribute("aria-valuenow")).toBe("1");
    client.dispose();
  });
});

describe("keyboard operation", () => {
  it("Choice is one Tab stop and arrow keys select", async () => {
    const { client, state } = await setup(<Choice param={"mode"} />);
    const radios = screen.getAllByRole("radio");
    expect(radios.map((radio) => radio.tabIndex)).toEqual([0, -1, -1]);
    fireEvent.keyDown(radios[0]!, { key: "ArrowRight" });
    await wait();
    expect(state("mode").value).toBe(1);
    expect(screen.getAllByRole("radio").map((radio) => radio.tabIndex)).toEqual([-1, 0, -1]);
    fireEvent.keyDown(radios[1]!, { key: "ArrowLeft" });
    fireEvent.keyDown(radios[0]!, { key: "ArrowLeft" });
    await wait();
    expect(state("mode").value).toBe(2);
    client.dispose();
  });

  it("XYPad: Left/Right move x, Up/Down move y, one gesture per held key", async () => {
    const { client, calls, state } = await setup(<XYPad x={"x"} y={"y"} />);
    const pad = screen.getByRole("slider", { name: "x / y" });
    expect(pad.tabIndex).toBe(0);
    fireEvent.keyDown(pad, { key: "ArrowRight" });
    fireEvent.keyDown(pad, { key: "ArrowRight" });
    fireEvent.keyUp(pad, { key: "ArrowRight" });
    fireEvent.keyDown(pad, { key: "ArrowUp" });
    fireEvent.blur(pad);
    expect(state("x").normalized).toBeCloseTo(0.02, 5);
    expect(state("y").normalized).toBeCloseTo(0.01, 5);
    expect(gestures(calls)).toEqual(["begin:x", "end:x", "begin:y", "end:y"]);
    expect(pad.getAttribute("aria-valuetext")).toContain("y 0.01");
    client.dispose();
  });

  it("PianoKeyboard: the handlers it plays with aren't props a caller could replace", () => {
    // @ts-expect-error the keyboard's own onKeyDown moves the focus and plays the note
    const keyboard = <PianoKeyboard onKeyDown={() => undefined} />;
    expect(keyboard.type).toBe(PianoKeyboard);
  });

  it("PianoKeyboard: arrows move the focused note, Enter plays it while held", async () => {
    const { client, calls, container } = await setup(<PianoKeyboard first={60} last={72} />);
    const keyboard = screen.getByRole("group", { name: "Keyboard, C4 to C5" });
    expect(keyboard.getAttribute("tabindex")).toBe("0");
    fireEvent.keyDown(keyboard, { key: "ArrowRight" });
    fireEvent.keyDown(keyboard, { key: "Enter" });
    fireEvent.keyDown(keyboard, { key: "Enter", repeat: true });
    fireEvent.keyUp(keyboard, { key: "Enter" });
    fireEvent.keyDown(keyboard, { key: "ArrowUp" });
    fireEvent.keyDown(keyboard, { key: "Enter" });
    fireEvent.blur(keyboard);
    expect(calls).toEqual(["on:61", "off:61", "on:72", "off:72"]);
    expect(container.querySelector("[data-focus]")?.getAttribute("data-note")).toBe("72");
    client.dispose();
  });
});

describe("presets", () => {
  const factory = [{ key: "init" }];
  const user = [{ name: "Bright", path: "/p/Bright.novapreset" }];
  it("matches a user preset by the name the plugin records", () => {
    expect(presetSelection("Bright", factory, user, undefined)).toBe("user:/p/Bright.novapreset");
    expect(presetSelection("init", factory, user, undefined)).toBe("init");
    expect(presetSelection("gone", factory, user, undefined)).toBe("");
    expect(presetSelection(undefined, factory, user, undefined)).toBe("");
  });

  it("keeps a pick until the recorded preset changes to something else", () => {
    const pick = { value: "user:/p/Bright.novapreset", base: "init" };
    // The plugin's update hasn't arrived yet.
    expect(presetSelection("init", factory, user, pick)).toBe(pick.value);
    expect(presetSelection("Bright", factory, user, pick)).toBe(pick.value);
    // The host loaded another preset: the list follows it.
    expect(presetSelection("init2", [{ key: "init2" }], user, pick)).toBe("init2");
  });

  it("PresetBrowser shows a loaded user preset as selected", async () => {
    const { client } = await setup(<PresetBrowser />);
    fireEvent.change(screen.getByLabelText("Preset name"), { target: { value: "Bright" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await wait();
    const select = screen.getByLabelText<HTMLSelectElement>("Preset");
    expect(select.value).toBe("user:browser/Bright.novapreset");
    client.dispose();
  });

  it("PresetBrowser goes back to the recorded preset when a load fails", async () => {
    const { client } = await setup(<PresetBrowser />);
    for (const name of ["Bright", "Dark"]) {
      fireEvent.change(screen.getByLabelText("Preset name"), { target: { value: name } });
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await wait();
    }
    const select = screen.getByLabelText<HTMLSelectElement>("Preset");
    expect(select.value).toBe("user:browser/Dark.novapreset");
    const invoke = client.runtime.invoke.bind(client.runtime);
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) =>
      command === "nova.presets.user.load" ? Promise.reject(new Error("unreadable")) : invoke(command, args as never);
    const warnings = vi.spyOn(console, "warn").mockImplementation(() => {});
    fireEvent.change(select, { target: { value: "user:browser/Bright.novapreset" } });
    await wait();
    expect(select.value).toBe("user:browser/Dark.novapreset");
    expect(warnings).toHaveBeenCalledWith("[nova] loading the preset browser/Bright.novapreset failed: unreadable");
    warnings.mockRestore();
    client.dispose();
  });
});

function FrameProbe({ onFrame }: { onFrame: (sequence: number) => void }) {
  useSignalFrame("scope", (buffer) => onFrame(buffer.sequence));
  return null;
}

describe("useSignalFrame", () => {
  it("fires only for real frames (sequence 0 is the empty buffer)", async () => {
    const sequences: number[] = [];
    const { client } = await setup(<FrameProbe onFrame={(sequence) => sequences.push(sequence)} />);
    await wait();
    await wait();
    // The browser mode streams synthetic frames for the retained signal; none is the empty one.
    expect(sequences.length).toBeGreaterThan(0);
    expect(sequences.every((sequence) => sequence > 0)).toBe(true);
    client.dispose();
  });
});
