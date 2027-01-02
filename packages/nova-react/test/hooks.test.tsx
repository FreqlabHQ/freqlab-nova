// @vitest-environment happy-dom
import {
  connectNova,
  fnv1a32,
  type GeneratedBindings,
  type ParamIndication,
  type ParamSpec,
  type ParamState,
  type PushMessage,
  type TrackInfo,
} from "@freqlab/nova-core";
import {
  type BrowserEngine,
  connectBrowser,
  createBrowserTransport,
  type WebEngineSink,
} from "@freqlab/nova-core/browser";
import type { RuntimeChannel } from "@freqlab/nova-frontend-runtime";
import { act, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { Profiler, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";

import {
  BUTTON_KEYS,
  Knob,
  NovaProvider,
  oneOf,
  ParamPanel,
  useABCompare,
  useAnimationFrame,
  useBusConfig,
  useBytes,
  useEvent,
  useFileDrop,
  useCpuLoad,
  useData,
  useEditorState,
  useKeyCapture,
  useParam,
  useParamArray,
  useParamIndication,
  useParamListener,
  usePresets,
  useSignal,
  useTrack,
  useUndo,
  useUserPresets,
} from "../src";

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
const mode = spec("mode", { kind: "choice", max: 1, choices: ["A", "B"] });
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
    mode,
    bypass: spec("bypass", { kind: "bool", bypass: true, name: "Bypass" }),
  },
  signals: {},
};

/** The store's state for a parameter the bindings declare. */
function paramState(client: ReturnType<typeof connectBrowser>, key: string) {
  const state = client.store.getState().params[key];
  if (!state) throw new Error(`no parameter "${key}" in the store`);
  return state;
}

function GainText() {
  const gain = useParam("gain");
  const peak = useSignal("output.peak");
  return (
    <span data-testid="gain">
      {gain.text}|{peak.key}
    </span>
  );
}

describe("nova-react", () => {
  it("renders parameters from the store and edits them through the panel", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    render(
      <NovaProvider client={client}>
        <GainText />
        <ParamPanel />
      </NovaProvider>,
    );
    expect(screen.getByTestId("gain").textContent).toBe("0.0 dB|output.peak");
    act(() => client.set("gain", -12));
    expect(screen.getByTestId("gain").textContent).toBe("-12.0 dB|output.peak");
    fireEvent.change(screen.getByLabelText("mode"), { target: { value: "1" } });
    expect(paramState(client, "mode").text).toBe("B");
    fireEvent.click(screen.getByLabelText("Bypass"));
    expect(paramState(client, "bypass").value).toBe(1);
    client.dispose();
  });

  it("leaves parameters marked hide_in_generic_ui out of the generic panel", async () => {
    const hiddenBindings = {
      ...bindings,
      params: { ...bindings.params, mode: { ...mode, hideInGenericUi: true } },
    };
    const client = connectBrowser(hiddenBindings, { signals: [] });
    await client.ready;
    const generic = render(
      <NovaProvider client={client}>
        <ParamPanel />
      </NovaProvider>,
    );
    expect(generic.container.querySelector('[aria-label="mode"]')).toBeNull();
    expect(generic.container.querySelector('[aria-label="Bypass"]')).not.toBeNull();
    generic.unmount();
    // Listed by key, it is shown.
    const listed = render(
      <NovaProvider client={client}>
        <ParamPanel keys={["mode"]} />
      </NovaProvider>,
    );
    expect(listed.container.querySelector('[aria-label="mode"]')).not.toBeNull();
    listed.unmount();
    client.dispose();
  });

  it("runs animation frames only while the editor is visible", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    let frames = 0;
    function Counter() {
      useAnimationFrame(() => {
        frames += 1;
      });
      return null;
    }
    render(
      <NovaProvider client={client}>
        <Counter />
      </NovaProvider>,
    );
    const wait = () => act(() => new Promise((resolve) => setTimeout(resolve, 120)));
    await wait();
    expect(frames).toBeGreaterThan(0);
    act(() => client.store.setState({ visible: false }));
    const hidden = frames;
    await wait();
    expect(frames).toBe(hidden);
    act(() => client.store.setState({ visible: true }));
    await wait();
    expect(frames).toBeGreaterThan(hidden);
    client.dispose();
  });

  it("knob gestures are begin, set and end, and typed text parses", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    render(
      <NovaProvider client={client}>
        <Knob param="gain" label="Gain" />
      </NovaProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Gain: 0.0 dB, type a value" }));
    const input = screen.getByLabelText("Gain value");
    fireEvent.change(input, { target: { value: "-6" } });
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter" });
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(paramState(client, "gain").text).toBe("-6.0 dB");
    client.dispose();
  });

  it("knob text entry keeps units, and leaving it unchanged sets nothing", async () => {
    const cutoff = spec("cutoff", { min: 20, max: 20000, unit: "Hz", taper: "log", default: 1800 });
    const client = connectBrowser({ ...bindings, params: { ...bindings.params, cutoff } }, { signals: [] });
    await client.ready;
    render(
      <NovaProvider client={client}>
        <Knob param={"cutoff"} />
      </NovaProvider>,
    );
    const shown = paramState(client, "cutoff").text;
    expect(shown).toContain("kHz");
    // The label defaults to the parameter's name.
    expect(screen.getByLabelText("cutoff")).toBeTruthy();
    // Clicking in and out changes nothing: the prefilled text keeps its unit ("1.80 kHz"
    // must not parse as 1.8 Hz).
    fireEvent.click(screen.getByRole("button", { name: `cutoff: ${shown}, type a value` }));
    const input = screen.getByLabelText<HTMLInputElement>("cutoff value");
    expect(input.value).toBe(shown);
    await act(async () => {
      fireEvent.blur(input);
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(paramState(client, "cutoff").value).toBeCloseTo(1800, 0);
    // Typed with a unit.
    fireEvent.click(screen.getByRole("button", { name: `cutoff: ${shown}, type a value` }));
    const again = screen.getByLabelText("cutoff value");
    fireEvent.change(again, { target: { value: "2.5 kHz" } });
    await act(async () => {
      fireEvent.keyDown(again, { key: "Enter" });
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(paramState(client, "cutoff").value).toBeCloseTo(2500, 0);
    client.dispose();
  });
});

describe("useKeyCapture", () => {
  const press = (init: KeyboardEventInit) => {
    const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
    document.dispatchEvent(event);
    return event;
  };

  it("claims its chords, takes their presses and gives them back on unmount", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const release = vi.fn();
    const claim = vi.spyOn(client, "claimKeys").mockReturnValue(release);
    const heard: string[] = [];
    // The chord lists the package exports are readonly: they are accepted as they are.
    const view = renderHook(() => useKeyCapture(BUTTON_KEYS, (event) => heard.push(event.code)), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    });
    expect(claim).toHaveBeenCalledWith(["Space", "Enter"]);
    expect(press({ key: " ", code: "Space" }).defaultPrevented).toBe(true);
    expect(press({ key: "a", code: "KeyA" }).defaultPrevented).toBe(false);
    expect(heard).toEqual(["Space"]);
    view.unmount();
    expect(release).toHaveBeenCalledTimes(1);
    press({ key: " ", code: "Space" });
    expect(heard).toEqual(["Space"]);
    client.dispose();
  });

  it("claims nothing and listens for nothing without chords, as undo buttons without keys do", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const claim = vi.spyOn(client, "claimKeys");
    const wrapper = ({ children }: { children: ReactNode }) => (
      <NovaProvider client={client} editorKeysChord={null}>
        {children}
      </NovaProvider>
    );
    const view = renderHook(() => useUndo(), { wrapper });
    await act(async () => undefined);
    expect(claim).not.toHaveBeenCalled();
    view.unmount();
    const keyed = renderHook(() => useUndo({ keys: true }), { wrapper });
    expect(claim.mock.calls).toEqual([[["Mod+Z", "Mod+Shift+Z"]]]);
    keyed.unmount();
    client.dispose();
  });
});

describe("useABCompare", () => {
  it("keeps two settings and switches between them, and copies one over the other", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const ab = renderHook(() => useABCompare(), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    }).result;
    const gain = () => paramState(client, "gain").value;
    act(() => client.set("gain", -6));
    // B starts as a copy of A; change it.
    await act(() => ab.current.select("B"));
    expect(ab.current.slot).toBe("B");
    expect(gain()).toBe(-6);
    act(() => client.set("gain", -20));
    // Back to A: A's value. Then B again: B's.
    await act(() => ab.current.select("A"));
    expect(gain()).toBe(-6);
    await act(() => ab.current.select("B"));
    expect(gain()).toBe(-20);
    // Copy B to A, then A holds B's value.
    await act(() => ab.current.copy());
    await act(() => ab.current.select("A"));
    expect(gain()).toBe(-20);
    client.dispose();
  });

  it("ignores a second press while a switch is under way, so neither slot is overwritten", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const ab = renderHook(() => useABCompare(), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    }).result;
    const gain = () => paramState(client, "gain").value;
    act(() => client.set("gain", -6));
    await act(() => ab.current.select("B"));
    act(() => client.set("gain", -20));
    // The plugin has loaded A's state, but its answer is still on the way.
    const importState = client.importState.bind(client);
    let answer: () => void = () => undefined;
    client.importState = async (state) => {
      await importState(state);
      await new Promise<void>((resolve) => (answer = resolve));
    };
    await act(async () => {
      const first = ab.current.select("A");
      await vi.waitFor(() => expect(gain()).toBe(-6));
      const second = ab.current.select("A");
      answer();
      await Promise.all([first, second]);
    });
    client.importState = importState;
    expect(ab.current.slot).toBe("A");
    // B is still what it was: the second press didn't save A's sound into it.
    await act(() => ab.current.select("B"));
    expect(gain()).toBe(-20);
    client.dispose();
  });

  it("an inverted knob turns the other way: up moves toward the minimum", async () => {
    const depth = spec("depth", { inverted: true, default: 0.25 });
    const client = connectBrowser({ ...bindings, params: { ...bindings.params, depth } }, { signals: [] });
    await client.ready;
    const handle = renderHook(() => useParam("depth"), {
      wrapper: ({ children }) => (
        <NovaProvider client={client}>
          <Knob param={"depth"} label="Depth" />
          {children}
        </NovaProvider>
      ),
    }).result;
    // The control's travel is reversed: 0.25 of the range sits three quarters along it.
    expect(handle.current.position).toBeCloseTo(0.75, 9);
    const dial = screen.getByRole("slider", { name: "Depth" });
    fireEvent.keyDown(dial, { key: "ArrowUp" });
    fireEvent.keyUp(dial, { key: "ArrowUp" });
    expect(paramState(client, "depth").value).toBeCloseTo(0.24, 9);
    // A drag up of the whole range ends at the minimum.
    fireEvent.pointerDown(dial, { button: 0, clientX: 0, clientY: 200, pointerId: 1 });
    fireEvent.pointerMove(dial, { clientX: 0, clientY: 0, pointerId: 1 });
    fireEvent.pointerUp(dial, { clientX: 0, clientY: 0, pointerId: 1 });
    expect(paramState(client, "depth").value).toBe(0);
    act(() => handle.current.setPosition(0.1));
    expect(paramState(client, "depth").value).toBeCloseTo(0.9, 9);
    client.dispose();
  });

  it("param listeners hear each change with the previous state, without re-rendering", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const heard: [string, string | undefined][] = [];
    const rendered = vi.fn();
    function Listener({ immediate }: { immediate: boolean }) {
      rendered();
      useParamListener(
        "gain",
        (state: ParamState, previous: ParamState | undefined) => heard.push([state.text, previous?.text]),
        { immediate },
      );
      return null;
    }
    const view = render(
      <NovaProvider client={client}>
        <Listener immediate />
      </NovaProvider>,
    );
    expect(heard).toEqual([["0.0 dB", undefined]]);
    act(() => client.set("gain", -6));
    act(() => client.set("mode", 1));
    act(() => client.set("gain", -12));
    expect(heard).toEqual([
      ["0.0 dB", undefined],
      ["-6.0 dB", "0.0 dB"],
      ["-12.0 dB", "-6.0 dB"],
    ]);
    expect(rendered).toHaveBeenCalledTimes(1);
    view.unmount();
    act(() => client.set("gain", 0));
    expect(heard).toHaveLength(3);
    heard.length = 0;
    render(
      <NovaProvider client={client}>
        <Listener immediate={false} />
      </NovaProvider>,
    );
    expect(heard).toEqual([]);
    client.dispose();
  });
});

/** A client whose test can push messages as the plugin would. */
async function connectWithPushes(bindings: GeneratedBindings) {
  const browser = createBrowserTransport(bindings, { onBatch: () => undefined });
  let channel: RuntimeChannel<PushMessage> | undefined;
  const client = connectNova(bindings, {
    signals: [],
    transport: {
      ...browser,
      invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === "nova.params.subscribe") channel = args?.channel as RuntimeChannel<PushMessage>;
        return browser.invoke<T>(command, args);
      },
    },
  });
  await client.ready;
  return { client, push: (message: PushMessage) => channel?.onmessage?.(message) };
}

describe("useBusConfig", () => {
  it("shows the bus set the plugin pushes and asks for another", async () => {
    const { client, push } = await connectWithPushes(bindings);
    const sent: unknown[] = [];
    const invoke = client.runtime.invoke.bind(client.runtime);
    (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
      if (command === "nova.busConfig.request") sent.push(args);
      return invoke(command, args as never);
    };
    const { result } = renderHook(() => useBusConfig(), {
      wrapper: ({ children }: { children: ReactNode }) => <NovaProvider client={client}>{children}</NovaProvider>,
    });
    expect(result.current.index).toBe(0);
    expect(result.current.names).toEqual([]);
    act(() => push({ type: "busConfig", busConfig: { index: 1, names: ["Stereo", "With side-chain"] } }));
    expect(result.current.index).toBe(1);
    expect(result.current.names).toEqual(["Stereo", "With side-chain"]);
    expect(await result.current.request(0)).toBe(true);
    expect(sent).toEqual([{ index: 0 }]);
    client.dispose();
  });
});

describe("re-render discipline", () => {
  it("a change to one parameter re-renders only that parameter's control", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const commits: Record<string, number> = {};
    const count = (id: string) => {
      commits[id] = (commits[id] ?? 0) + 1;
    };
    render(
      <NovaProvider client={client}>
        <Profiler id="gain" onRender={count}>
          <Knob param="gain" />
        </Profiler>
        <Profiler id="mode" onRender={count}>
          <Knob param="mode" />
        </Profiler>
      </NovaProvider>,
    );
    const mounted = { ...commits };
    act(() => client.set("gain", -6));
    act(() => client.set("gain", -12));
    expect(commits.gain).toBe(mounted.gain! + 2);
    expect(commits.mode).toBe(mounted.mode);
    // The same value again changes nothing, so nothing renders.
    act(() => client.set("gain", -12));
    expect(commits.gain).toBe(mounted.gain! + 2);
    client.dispose();
  });

  it("session state, indications and the track re-render only the hooks whose value changed", async () => {
    const { client, push } = await connectWithPushes(bindings);
    const renders: Record<string, number> = {};
    const layouts: unknown[] = [];
    const bandLists: unknown[] = [];
    const count = (id: string) => (renders[id] = (renders[id] ?? 0) + 1);
    function Layout() {
      layouts.push(useEditorState("layout", { columns: 2 })[0]);
      count("layout");
      return null;
    }
    function Tab() {
      useEditorState("tab", "main");
      count("tab");
      return null;
    }
    function Bands() {
      bandLists.push(useData<number[]>("bands", [])[0]);
      count("bands");
      return null;
    }
    function Indication({ param }: { param: string }) {
      useParamIndication(param);
      count(`indication.${param}`);
      return null;
    }
    function Track() {
      useTrack();
      count("track");
      return null;
    }
    render(
      <NovaProvider client={client}>
        <Layout />
        <Tab />
        <Bands />
        <Indication param="gain" />
        <Indication param="mode" />
        <Track />
      </NovaProvider>,
    );
    const mapped: ParamIndication = {
      mapped: true,
      mappingColor: null,
      label: "Knob 1",
      description: null,
      automation: "none",
      automationColor: null,
    };
    const track: TrackInfo = { name: "Bass", color: [255, 0, 0, 255], isReturn: false, isBus: false, isMaster: false };
    act(() => {
      client.setEditorState({ layout: { columns: 3 } });
      client.setData({ bands: [1, 2] });
      push({ type: "indications", indications: { gain: mapped, mode: mapped } });
      push({ type: "track", track });
    });
    const settled = { ...renders };
    const layout = layouts.at(-1);
    const bands = bandLists.at(-1);

    // The plugin echoes the editor's own writes, and pushes whole values again when
    // something else in them changes.
    act(() => push({ type: "editor-state", state: { layout: { columns: 3 } } }));
    act(() => push({ type: "data", data: { bands: [1, 2] } }));
    act(() => push({ type: "indications", indications: { gain: { ...mapped }, mode: { ...mapped } } }));
    act(() => push({ type: "track", track: { ...track } }));
    expect(renders).toEqual(settled);

    act(() => push({ type: "editor-state", state: { layout: { columns: 3 }, tab: "mod" } }));
    act(() => push({ type: "data", data: { bands: [1, 2], other: { on: true } } }));
    act(() => push({ type: "indications", indications: { gain: mapped, mode: { ...mapped, automation: "playing" } } }));
    expect(renders).toEqual({ ...settled, tab: settled.tab! + 1, "indication.mode": settled["indication.mode"]! + 1 });
    expect(layouts.at(-1)).toBe(layout);
    expect(bandLists.at(-1)).toBe(bands);
    client.dispose();
  });

  it("a saved value its parser refuses gives the fallback", async () => {
    const { client, push } = await connectWithPushes(bindings);
    const asView = oneOf(["list", "grid"]);
    const { result } = renderHook(() => useEditorState("view", "list", asView), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    });
    act(() => push({ type: "editor-state", state: { view: "grid" } }));
    expect(result.current[0]).toBe("grid");
    // As a session saved by a version that had a third view.
    act(() => push({ type: "editor-state", state: { view: { kind: "tree" } } }));
    expect(result.current[0]).toBe("list");
    act(() => push({ type: "editor-state", state: { view: "tree" } }));
    expect(result.current[0]).toBe("list");
    client.dispose();
  });

  it("the preset hooks return the same object until something they hold changes", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const { result, rerender } = renderHook(() => ({ factory: usePresets(), user: useUserPresets() }), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    });
    await act(async () => {
      await result.current.user.refresh();
    });
    const before = result.current;
    rerender();
    expect(result.current.factory).toBe(before.factory);
    expect(result.current.user).toBe(before.user);
    client.dispose();
  });
});

describe("at the size of a real editor", () => {
  const many = Object.fromEntries(Array.from({ length: 100 }, (_, index) => [`p${index}`, spec(`p${index}`, {})]));
  const bigBindings: GeneratedBindings = { ...bindings, params: many };

  it("100 knobs hold one store subscription each, and a change commits one of them", async () => {
    const { client, push } = await connectWithPushes(bigBindings);
    const subscribe = vi.spyOn(client.store, "subscribe");
    let commits = 0;
    render(
      <NovaProvider client={client}>
        {Object.keys(many).map((key) => (
          <Profiler key={key} id={key} onRender={() => (commits += 1)}>
            <Knob param={key} />
          </Profiler>
        ))}
      </NovaProvider>,
    );
    expect(subscribe).toHaveBeenCalledTimes(100);
    commits = 0;
    act(() => client.set("p42", 0.5));
    expect(commits).toBe(1);
    // The host pushes every parameter, one of them changed: still one commit.
    commits = 0;
    act(() =>
      push({
        type: "params",
        values: Object.values(many).map((param) =>
          param.key === "p7"
            ? [param.id, 0.25, "0.25"]
            : [param.id, paramState(client, param.key).value, paramState(client, param.key).text],
        ),
      }),
    );
    expect(paramState(client, "p7").value).toBe(0.25);
    expect(commits).toBe(1);
    client.dispose();
  });

  it("useParamArray keeps each element's actions while values change", async () => {
    const bands = ["p0", "p1", "p2"];
    const client = connectBrowser({ ...bigBindings, paramArrays: { band: bands } }, { signals: [] });
    await client.ready;
    const { result } = renderHook(() => useParamArray("band"), {
      wrapper: ({ children }) => <NovaProvider client={client}>{children}</NovaProvider>,
    });
    const before = result.current;
    act(() => client.set("p1", 0.5));
    expect(result.current[1]?.value).toBe(0.5);
    expect(result.current.map((band) => band.set)).toEqual(before.map((band) => band.set));
    expect(result.current.map((band) => band.setPosition)).toEqual(before.map((band) => band.setPosition));
    client.dispose();
  });
});

describe("useEvent", () => {
  it("hears the main-thread side's events by name until the component unmounts", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const listeners = new Map<string, (value: unknown) => void>();
    client.onEvent = (name, listener) => {
      listeners.set(name, listener as (value: unknown) => void);
      return () => listeners.delete(name);
    };
    const heard: unknown[] = [];
    function Status() {
      useEvent<{ licensed: boolean }>("licence", (state) => heard.push(state.licensed));
      return null;
    }
    const view = render(
      <NovaProvider client={client}>
        <Status />
      </NovaProvider>,
    );
    act(() => listeners.get("licence")?.({ licensed: true }));
    expect(heard).toEqual([true]);
    view.unmount();
    expect(listeners.has("licence")).toBe(false);
    client.dispose();
  });
});

describe("useFileDrop", () => {
  it("takes dropped files with its extensions while mounted", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    let listener: ((drop: { paths: string[] }) => void) | undefined;
    const taken: (readonly string[] | undefined)[] = [];
    let stopped = 0;
    client.onFileDrop = (next, options) => {
      listener = next as typeof listener;
      taken.push(options?.extensions);
      return () => stopped++;
    };
    const heard: string[][] = [];
    function Pad() {
      useFileDrop((drop) => heard.push(drop.paths), ["wav", "aif"]);
      return null;
    }
    const view = render(
      <NovaProvider client={client}>
        <Pad />
      </NovaProvider>,
    );
    expect(taken).toEqual([["wav", "aif"]]);
    act(() => listener?.({ paths: ["/samples/Kick.wav"] }));
    expect(heard).toEqual([["/samples/Kick.wav"]]);
    view.unmount();
    expect(stopped).toBe(1);
    client.dispose();
  });
});

describe("useCpuLoad and useBytes", () => {
  it("polls the plugin's load and re-renders on a change; hears the DSP's bytes", async () => {
    let load = { load: 0.25, overruns: 1, active: true };
    let sink: WebEngineSink | undefined;
    const engine: BrowserEngine = {
      connect: (next) => {
        sink = next;
      },
      setParam: () => undefined,
      notes: () => undefined,
      midi: () => undefined,
      data: () => undefined,
      message: () => undefined,
    };
    const client = connectBrowser(bindings, { signals: [], engine });
    await client.ready;
    client.cpuLoad = async () => load;
    const rendered = vi.fn();
    const heard: number[][] = [];
    function Meter() {
      const cpu = useCpuLoad(50);
      rendered();
      useBytes("scope", (bytes) => heard.push([...bytes]));
      return (
        <span data-testid="cpu">
          {cpu.load}|{cpu.overruns}
        </span>
      );
    }
    render(
      <NovaProvider client={client}>
        <Meter />
      </NovaProvider>,
    );
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(screen.getByTestId("cpu").textContent).toBe("0.25|1");
    // The same values polled again and again: no more re-renders (React may render once
    // more before it bails out on an unchanged state).
    await act(() => new Promise((resolve) => setTimeout(resolve, 120)));
    const settled = rendered.mock.calls.length;
    await act(() => new Promise((resolve) => setTimeout(resolve, 200)));
    expect(rendered).toHaveBeenCalledTimes(settled);
    load = { load: 0.5, overruns: 2, active: true };
    await act(() => new Promise((resolve) => setTimeout(resolve, 120)));
    expect(screen.getByTestId("cpu").textContent).toBe("0.5|2");
    // A binary message from the DSP reaches the hook by name.
    act(() => {
      sink?.bytes?.(fnv1a32("scope"), 0, new Uint8Array([1, 2]));
      sink?.bytes?.(fnv1a32("other"), 0, new Uint8Array([3]));
    });
    expect(heard).toEqual([[1, 2]]);
    client.dispose();
  });
});
