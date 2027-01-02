// @vitest-environment happy-dom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { Profiler, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  busChannelLabels,
  createRackClient,
  DiagnosticsPanel,
  LoadButton,
  MacroMapper,
  MatrixGrid,
  PluginBrowser,
  PluginList,
  EditorArea,
  RackApp,
  RackProvider,
  RackSettings,
  type RackClient,
  ScanStatus,
  statusLevel,
  useCatalog,
  withGain,
} from "../src";
import { createMockRackClient } from "../src/mock";
import { createRackSession } from "../src/store";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

/** The browser list's rows (the vendor menu has options too). */
const rows = (browser: HTMLElement) => within(within(browser).getByRole("listbox")).getAllByRole("option");

function renderRack(client: RackClient = createMockRackClient()) {
  return render(
    <RackProvider client={client} pollMs={20}>
      <RackApp />
    </RackProvider>,
  );
}

describe("createRackClient", () => {
  it("sends each call as its rack command with its arguments", async () => {
    const invoke = vi.fn((command: string) =>
      Promise.resolve(command === "rack.devBuilds" ? { bundles: ["/a.clap"] } : { ok: true }),
    );
    const client = createRackClient(invoke);
    await client.load("clap:x", "Installed");
    await client.setMatrix(true, null);
    await client.mapMacro(3, 7);
    await client.paramAction(7, 2);
    await client.reportBypassBox([300, 6, 24, 24]);
    expect(await client.devBuilds("/p")).toEqual(["/a.clap"]);
    expect(invoke.mock.calls).toEqual([
      ["rack.load", { identifier: "clap:x", source: "Installed" }],
      ["rack.matrix.set", { input: true, matrix: null }],
      ["rack.macros.map", { index: 3, paramId: 7 }],
      ["rack.params.action", { paramId: 7, action: 2 }],
      ["rack.controls", { bypass: [300, 6, 24, 24] }],
      ["rack.devBuilds", { project: "/p" }],
    ]);
  });
});

describe("panels that poll", () => {
  const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

  async function loadedMock() {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    return mock;
  }

  it("diagnostics render when a reading changes, and keep the log's rows when one is added", async () => {
    const mock = await loadedMock();
    const diagnostics = await mock.diagnostics();
    const client: RackClient = { ...mock, diagnostics: () => Promise.resolve(structuredClone(diagnostics)) };
    let commits = 0;
    render(
      <RackProvider client={client} pollMs={1000}>
        <Profiler id="diagnostics" onRender={() => (commits += 1)}>
          <DiagnosticsPanel everyMs={10} />
        </Profiler>
      </RackProvider>,
    );
    const log = await screen.findByRole("list", { name: "Log" });
    const first = within(log).getByText(/loaded Nova Gain/);
    // The rack's status has arrived too by now.
    await wait(50);
    const settled = commits;
    await wait(50);
    expect(commits).toBe(settled);

    diagnostics.log.push({ atMs: 12, level: "warning", message: "late block" });
    await wait(50);
    expect(commits).toBeGreaterThan(settled);
    const rows = within(log).getAllByRole("listitem");
    expect(rows.map((row) => row.textContent)).toEqual(["0.0 s late block", "0.0 s loaded Nova Gain"]);
    expect(rows[1]).toBe(first.closest("li"));
  });

  it("a slow plugin is asked once at a time", async () => {
    const mock = await loadedMock();
    const replies: (() => void)[] = [];
    const asked = vi.fn(async () => {
      await new Promise<void>((resolve) => replies.push(resolve));
      return mock.diagnostics();
    });
    render(
      <RackProvider client={{ ...mock, diagnostics: asked }} pollMs={1000}>
        <DiagnosticsPanel everyMs={10} />
      </RackProvider>,
    );
    await wait(60);
    expect(asked).toHaveBeenCalledTimes(1);
    replies[0]?.();
    await wait(30);
    expect(asked).toHaveBeenCalledTimes(2);
    replies.forEach((reply) => reply());
  });

  it("a macro the DAW moves moves its meter", async () => {
    const mock = await loadedMock();
    let moved = 0.25;
    const client: RackClient = {
      ...mock,
      macros: async () => {
        const data = await mock.macros();
        data.macros[0] = { ...data.macros[0]!, value: moved };
        return data;
      },
    };
    render(
      <RackProvider client={client} pollMs={1000}>
        <MacroMapper everyMs={10} />
      </RackProvider>,
    );
    const meter = await screen.findByRole<HTMLMeterElement>("meter", { name: "Macro 1 value" });
    expect(meter.value).toBe(0.25);
    moved = 0.75;
    await waitFor(() => expect(meter.value).toBe(0.75));
  });
});

describe("the browser", () => {
  it("searches, filters, favourites and loads", async () => {
    const client = createMockRackClient();
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: /No plugin/ }));
    const browser = await screen.findByRole("dialog", { name: "Plugins" });
    // An effect rack's browser opens on effects.
    const effects = within(browser).getByRole("button", { name: "Effects" });
    expect(effects.getAttribute("aria-pressed")).toBe("true");
    await within(browser).findByText("AUDelay");
    expect(within(browser).queryByText("Surge XT")).toBeNull();
    fireEvent.click(effects);
    await within(browser).findByText("Surge XT");
    fireEvent.input(within(browser).getByRole("searchbox", { name: "Search plugins" }), {
      target: { value: "gain vst3" },
    });
    await waitFor(() => expect(rows(browser)).toHaveLength(1));
    fireEvent.input(within(browser).getByRole("searchbox", { name: "Search plugins" }), { target: { value: "" } });
    fireEvent.click(within(browser).getByRole("button", { name: "Instruments" }));
    await waitFor(() =>
      expect(rows(browser).map((o) => o.dataset.identifier)).toEqual([
        "clap:com.freqlab.nova-synth",
        "clap:com.surge.xt",
        "au:aumu:Syn3:Demo",
      ]),
    );
    fireEvent.click(within(browser).getByRole("button", { name: "Favourite Surge XT" }));
    await waitFor(() => expect(rows(browser)[0]?.dataset.identifier).toBe("clap:com.surge.xt"));
    fireEvent.click(rows(browser)[0]!);
    expect(within(browser).getByLabelText("Plugin details").textContent).toContain("Surge Synth Team");
    fireEvent.click(within(browser).getByRole("button", { name: "Load" }));
    // Loading closes the drawer and names the plugin in the strip.
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await screen.findByRole("button", { name: /Surge XT/ });
    expect((await client.status()).plugin?.name).toBe("Surge XT");
  });

  it("works from the keyboard: one Tab stop, arrows pick, Enter loads", async () => {
    const client = createMockRackClient({ kind: "instrument" });
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: /No plugin/ }));
    const browser = await screen.findByRole("dialog", { name: "Plugins" });
    await within(browser).findByText("Surge XT");
    const tabStops = () => rows(browser).filter((row) => row.tabIndex === 0);
    expect(tabStops()).toEqual([rows(browser)[0]]);
    // A row is an option and nothing else: its favourite star is a button beside the list.
    expect(within(within(browser).getByRole("listbox")).queryAllByRole("button")).toEqual([]);

    rows(browser)[0]!.focus();
    fireEvent.keyDown(rows(browser)[0]!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(rows(browser)[1]);
    expect(rows(browser)[1]?.getAttribute("aria-selected")).toBe("true");
    expect(tabStops()).toEqual([rows(browser)[1]]);
    fireEvent.keyDown(rows(browser)[1]!, { key: "End" });
    const last = rows(browser)[rows(browser).length - 1]!;
    expect(document.activeElement).toBe(last);
    fireEvent.keyDown(last, { key: "Home" });
    expect(document.activeElement).toBe(rows(browser)[0]);
    const name = rows(browser)[0]!.querySelector(".nhk-name")?.textContent ?? "";
    expect(within(browser).getByLabelText("Plugin details").textContent).toContain(name);

    fireEvent.keyDown(rows(browser)[0]!, { key: "Enter" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect((await client.status()).plugin?.name).toBe(name);
  });

  it("Space picks the focused row without loading it", async () => {
    const client = createMockRackClient({ kind: "instrument" });
    const load = vi.spyOn(client, "load");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: /No plugin/ }));
    const browser = await screen.findByRole("dialog", { name: "Plugins" });
    await within(browser).findByText("Surge XT");
    fireEvent.keyDown(rows(browser)[2]!, { key: " " });
    expect(rows(browser)[2]?.getAttribute("aria-selected")).toBe("true");
    expect(load).not.toHaveBeenCalled();
  });

  it("asks for the catalog once for the list and the scan status, and once the search settles", async () => {
    const client = createMockRackClient();
    // The scan the browser starts, which ends with the catalog asked for again, has its
    // own test.
    vi.spyOn(client, "rescan").mockResolvedValue();
    const catalog = vi.spyOn(client, "catalog");
    render(
      <RackProvider client={client} pollMs={1000}>
        <PluginBrowser />
      </RackProvider>,
    );
    await screen.findByText("Surge XT");
    await screen.findByText(/\d+ plugins/);
    expect(catalog).toHaveBeenCalledTimes(1);

    const search = screen.getByRole("searchbox", { name: "Search plugins" });
    for (const text of ["g", "ga", "gain"]) fireEvent.input(search, { target: { value: text } });
    await waitFor(() => expect(screen.getAllByRole("option", { name: /Gain/ }).length).toBeGreaterThan(0));
    await waitFor(() => expect(screen.queryByText("Surge XT")).toBeNull());
    expect(catalog.mock.calls.map(([query]) => query.text)).toEqual([undefined, "gain"]);
  });

  it("scans for plugins installed since the last scan when it opens", async () => {
    const client = createMockRackClient();
    const rescan = vi.spyOn(client, "rescan");
    render(
      <RackProvider client={client} pollMs={1000}>
        <PluginBrowser />
      </RackProvider>,
    );
    await screen.findByText("Surge XT");
    expect(rescan).toHaveBeenCalledWith(false);
  });

  it("opens on instruments in an instrument rack", async () => {
    renderRack(createMockRackClient({ kind: "instrument" }));
    fireEvent.click(await screen.findByRole("button", { name: /No plugin/ }));
    const browser = await screen.findByRole("dialog", { name: "Plugins" });
    expect(within(browser).getByRole("button", { name: "Instruments" }).getAttribute("aria-pressed")).toBe("true");
    await within(browser).findByText("Surge XT");
    expect(within(browser).queryByText("AUDelay")).toBeNull();
  });

  it("shows a running scan's progress, stops it, and skips a file slow to scan", async () => {
    const mock = createMockRackClient();
    let scan = {
      running: true,
      done: 12,
      total: 400,
      current: null,
      scanning: [
        { path: "/Library/Audio/Plug-Ins/VST3/Slow Synth.vst3", seconds: 14.6 },
        { path: "/Library/Audio/Plug-Ins/CLAP/Quick.clap", seconds: 0.4 },
      ],
      stopped: false,
      waiting: false,
      error: null,
    };
    const client: RackClient = { ...mock, status: async () => ({ ...(await mock.status()), scan }) };
    const stop = vi.spyOn(client, "stopScan");
    const skip = vi.spyOn(client, "skipScan");
    render(
      <RackProvider client={client} pollMs={20}>
        <ScanStatus />
      </RackProvider>,
    );
    await screen.findByText("Scanning 12 of 400");
    const bar = screen.getByRole<HTMLProgressElement>("progressbar", { name: "Scan progress" });
    expect([bar.value, bar.max]).toEqual([12, 400]);
    // Rescanning waits for this scan; a slow file says how long it has taken, and a quick
    // one isn't listed.
    expect(screen.queryByRole("button", { name: "Rescan" })).toBeNull();
    expect(screen.getByText("14 s")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Skip Quick.clap" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Skip Slow Synth.vst3" }));
    await waitFor(() => expect(skip).toHaveBeenCalledWith("/Library/Audio/Plug-Ins/VST3/Slow Synth.vst3"));
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(stop).toHaveBeenCalled());

    scan = { ...scan, stopped: true };
    await screen.findByText("Stopping…");
    expect(screen.queryByRole("list", { name: "Slow to scan" })).toBeNull();
    scan = { ...scan, running: false, scanning: [] };
    await screen.findByText(/^Scan stopped: \d+ plugins\. Rescan to finish\.$/);
    expect(screen.getByRole("button", { name: "Rescan" })).toBeTruthy();
  });

  it("lists each file that couldn't be scanned on a row, with the whole error under it and Retry", async () => {
    const client = createMockRackClient();
    const rescan = vi.spyOn(client, "rescan");
    render(
      <RackProvider client={client} pollMs={20}>
        <ScanStatus />
      </RackProvider>,
    );
    await screen.findByText("1 plugin couldn't be scanned");
    expect(screen.getByText("Crashy")).toBeTruthy();
    expect(screen.getByText("CLAP")).toBeTruthy();
    expect(screen.getByText("Crashed while being scanned · left out until retried")).toBeTruthy();
    expect(screen.getByText("the plugin crashed the scanner (signal 11)")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry Crashy" }));
    await waitFor(() => expect(rescan).toHaveBeenCalledWith(false, ["/Library/Audio/Plug-Ins/CLAP/Crashy.clap"]));
  });

  it("says so while another instance's scan is waited for", async () => {
    const mock = createMockRackClient();
    const scan = {
      running: true,
      done: 0,
      total: 0,
      current: null,
      scanning: [],
      stopped: false,
      waiting: true,
      error: null,
    };
    const client: RackClient = { ...mock, status: async () => ({ ...(await mock.status()), scan }) };
    render(
      <RackProvider client={client} pollMs={20}>
        <ScanStatus />
      </RackProvider>,
    );
    await screen.findByText("Waiting for another instance's scan…");
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();
  });

  it("shows a running scan's finds once a second, and its result when it ends", async () => {
    vi.useFakeTimers();
    const mock = createMockRackClient();
    let scan = {
      running: true,
      done: 0,
      total: 400,
      current: null,
      scanning: [],
      stopped: false,
      waiting: false,
      error: null,
    };
    const client: RackClient = {
      ...mock,
      status: async () => {
        if (scan.running) scan = { ...scan, done: scan.done + 1 };
        return { ...(await mock.status()), scan };
      },
    };
    const catalog = vi.spyOn(client, "catalog");
    function Count() {
      return <span>{useCatalog({})?.entries.length ?? "none"} found</span>;
    }
    render(
      <RackProvider client={client} pollMs={50}>
        <Count />
      </RackProvider>,
    );
    await act(() => vi.advanceTimersByTimeAsync(2500));
    // On mount, when the scan was first seen running, and two ticks of the one-second timer.
    expect(catalog).toHaveBeenCalledTimes(4);
    scan = { ...scan, running: false };
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(catalog).toHaveBeenCalledTimes(5);
    await act(() => vi.advanceTimersByTimeAsync(3000));
    expect(catalog).toHaveBeenCalledTimes(5);
  });

  it("draws only the rows in view of a long list, and brings the row a key moves to into it", async () => {
    const template = (await createMockRackClient().catalog({})).entries[0]!;
    const entries = Array.from({ length: 1000 }, (_, index) => ({
      ...template,
      identifier: `clap:com.example.p${index}`,
      name: `Plugin ${index}`,
    }));
    function List() {
      const [selected, setSelected] = useState<string | null>(null);
      return (
        <PluginList
          entries={entries}
          selected={selected}
          onSelect={(entry) => setSelected(`${entry.source}|${entry.identifier}|${entry.path}`)}
        />
      );
    }
    render(
      <RackProvider client={createMockRackClient()} pollMs={1000}>
        <List />
      </RackProvider>,
    );
    const options = () => screen.getAllByRole("option");
    expect(options().length).toBeLessThan(40);
    expect(screen.getAllByRole("button", { name: /Favourite/ })).toHaveLength(options().length);
    expect(options()[0]?.getAttribute("aria-setsize")).toBe("1000");
    expect(options()[0]?.getAttribute("aria-posinset")).toBe("1");
    expect(options().filter((row) => row.tabIndex === 0)).toEqual([options()[0]]);

    options()[0]!.focus();
    fireEvent.keyDown(options()[0]!, { key: "End" });
    const last = screen.getByRole("option", { name: /Plugin 999/ });
    expect(document.activeElement).toBe(last);
    expect(last.getAttribute("aria-selected")).toBe("true");
    expect(last.getAttribute("aria-posinset")).toBe("1000");
    expect(screen.queryByRole("option", { name: /Plugin 0 / })).toBeNull();
  });

  it("is made of parts a product can arrange itself", async () => {
    const client = createMockRackClient();
    function Storefront() {
      const catalog = useCatalog({ kinds: ["effect"], formats: ["CLAP"] });
      const entry = catalog?.entries[0] ?? null;
      return (
        <div>
          <PluginList
            entries={catalog?.entries ?? []}
            selected={null}
            onSelect={() => undefined}
            renderBadge={() => <span>Try free</span>}
          />
          <LoadButton entry={entry} label="Try it" />
        </div>
      );
    }
    render(
      <RackProvider client={client} pollMs={20}>
        <Storefront />
      </RackProvider>,
    );
    await waitFor(() => expect(screen.getAllByText("Try free").length).toBe(2));
    fireEvent.click(screen.getByRole("button", { name: "Try it" }));
    await waitFor(async () => expect((await client.status()).plugin?.format).toBe("CLAP"));
  });
});

describe("the rack", () => {
  it("shows a crash with a one-click reload", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    await client.kill();
    renderRack(client);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("crashed");
    fireEvent.click(within(alert).getByRole("button", { name: "Reload" }));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  });

  it("a drawer takes the keyboard's focus and gives it back when it closes", async () => {
    renderRack();
    const opener = await screen.findByRole("button", { name: "Routing" });
    opener.focus();
    fireEvent.click(opener);
    const drawer = await screen.findByRole("dialog", { name: "Routing" });
    expect(document.activeElement).toBe(drawer);
    fireEvent.click(within(drawer).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(opener);
  });

  it("shows why data couldn't be loaded instead of waiting for ever", async () => {
    const mock = createMockRackClient();
    const client: RackClient = { ...mock, matrix: () => Promise.reject(new Error("the rack is busy")) };
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Routing" }));
    await within(screen.getByRole("group", { name: /Rack/ })).findByText("the rack is busy");
  });

  it("offers the crash test only where a product asks for it", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const view = renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    await screen.findByRole("button", { name: "Unload" });
    expect(screen.queryByRole("button", { name: "Crash it (test)" })).toBeNull();
    view.unmount();
    render(
      <RackProvider client={client} pollMs={20}>
        <RackApp drawers={{ settings: <RackSettings crashTest /> }} />
      </RackProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Crash it (test)" }));
    expect((await screen.findByRole("alert")).textContent).toContain("crashed");
  });

  it("chooses where an editor shows, in process too, and the area says where it is", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const setEditorWindow = vi.spyOn(client, "setEditorWindow");
    renderRack(client);
    await screen.findByText(/kept over the rack as it moves/);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const choice = await screen.findByRole<HTMLSelectElement>("combobox", { name: "Plugin window" });
    expect(choice.value).toBe("attached");
    fireEvent.change(choice, { target: { value: "separate" } });
    await waitFor(() => expect(setEditorWindow).toHaveBeenCalledWith("separate"));
    await waitFor(() => expect(choice.value).toBe("separate"));
    await screen.findByText(/left where you put it/);
    // Floating is a choice of view: an in-process plugin's editor can float too.
    await client.setIsolation("in-process");
    await waitFor(() => expect(choice.disabled).toBe(false));
  });

  it("shows a picked plugin loading at once, says how long it takes, and cancels it", async () => {
    const mock = createMockRackClient();
    let loading: { name: string; seconds: number; background: boolean } | null = null;
    const client: RackClient = {
      ...mock,
      status: async () => ({ ...(await mock.status()), loading }),
      load: async () => {
        loading = { name: "Big Synth", seconds: 3, background: true };
      },
      cancelLoad: vi.fn(async () => {
        loading = null;
      }),
    };
    const picked = createRackSession(client);
    await picked.refresh();
    const shown = picked.pick({ identifier: "clap:big", name: "Big Synth" });
    // Before the plugin answers, from the pick alone.
    expect(picked.store.getState().status?.loading).toEqual({ name: "Big Synth", seconds: 0, background: true });
    await shown;
    render(
      <RackProvider client={client} pollMs={20}>
        <EditorArea />
      </RackProvider>,
    );
    await screen.findByText("Loading Big Synth…");
    expect(screen.getByRole("status").textContent).toContain("3 s");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(client.cancelLoad).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryByText("Loading Big Synth…")).toBeNull());
  });

  it("shows where plugins run and windows show as the product decided, without offering them", async () => {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    const client: RackClient = {
      ...mock,
      status: async () => ({ ...(await mock.status()), isolationChoice: false, editorWindowChoice: false }),
    };
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const inProcess = await screen.findByRole<HTMLInputElement>("checkbox", { name: /Run in process/ });
    expect(inProcess.disabled).toBe(true);
    expect(inProcess.title).toBe("This product decides where this plugin runs");
    expect(screen.getByRole<HTMLSelectElement>("combobox", { name: "Plugin window" }).disabled).toBe(true);
  });

  it("lists a plugin's presets by category, loads one, and saves and deletes the user's", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const loadPreset = vi.spyOn(client, "loadPreset");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Presets" }));
    const pads = await screen.findByRole("region", { name: "pad" });
    fireEvent.click(within(pads).getByRole("button", { name: "Warm Pad" }));
    await waitFor(() => expect(loadPreset).toHaveBeenCalledWith({ kind: "program", index: 1 }));
    // The strip names the preset loaded last.
    await screen.findByRole("button", { name: "Warm Pad", pressed: true });

    fireEvent.change(screen.getByRole("textbox", { name: "Preset name" }), { target: { value: "Mine" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const yours = await screen.findByRole("region", { name: "Your presets" });
    expect(within(yours).getByRole("button", { name: "Mine" })).toBeTruthy();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search presets" }), { target: { value: "bass" } });
    await waitFor(() => expect(screen.queryByRole("button", { name: "Warm Pad" })).toBeNull());
    expect(screen.getByRole("button", { name: "Sub Bass" })).toBeTruthy();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search presets" }), { target: { value: "" } });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Mine" }));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Your presets" })).toBeNull());
  });

  it("saves a preset in the plugin where it keeps them, and deletes only those the user saved", async () => {
    const client = createMockRackClient({ pluginPresets: true });
    await client.load("clap:com.freqlab.nova-gain");
    const savePluginPreset = vi.spyOn(client, "savePluginPreset");
    const deletePluginPreset = vi.spyOn(client, "deletePluginPreset");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Presets" }));
    await screen.findByRole("region", { name: "pad" });
    // Factory presets can't be deleted.
    expect(screen.queryByRole("button", { name: /from the plugin$/ })).toBeNull();
    fireEvent.change(screen.getByRole("textbox", { name: "Preset name" }), { target: { value: " Lead " } });
    fireEvent.click(screen.getByRole("button", { name: "Save in plugin" }));
    await waitFor(() => expect(savePluginPreset).toHaveBeenCalledWith("Lead"));
    // Listed with the plugin's own, not the rack's.
    const other = await screen.findByRole("region", { name: "Other" });
    expect(within(other).getByRole("button", { name: "Lead" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Your presets" })).toBeNull();
    fireEvent.change(screen.getByRole("textbox", { name: "Preset name" }), { target: { value: "Lead" } });
    expect(screen.getByRole("button", { name: "Replace in plugin" })).toBeTruthy();
    fireEvent.click(within(other).getByRole("button", { name: "Delete Lead from the plugin" }));
    await waitFor(() => expect(deletePluginPreset).toHaveBeenCalledWith({ kind: "au-user", number: -1 }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Lead" })).toBeNull());
  });

  it("offers no saving in the plugin where it keeps no presets", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Presets" }));
    await screen.findByRole("region", { name: "pad" });
    expect(screen.queryByRole("button", { name: /in plugin$/ })).toBeNull();
    await expect(client.savePluginPreset("Lead")).rejects.toThrow("keeps no presets");
  });

  it("re-renders the editor area only when what it shows changes", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    let commits = 0;
    render(
      <RackProvider client={client} pollMs={10}>
        <Profiler id="area" onRender={() => (commits += 1)}>
          <EditorArea />
        </Profiler>
      </RackProvider>,
    );
    await screen.findByRole("button", { name: "Show the editor" });
    const settled = commits;
    // Polls that find nothing new, then a change the area doesn't show.
    await act(() => new Promise((resolve) => setTimeout(resolve, 60)));
    await act(async () => {
      await client.setBypass(true);
      await new Promise((resolve) => setTimeout(resolve, 40));
    });
    expect(commits).toBe(settled);
    await act(async () => {
      await client.kill();
      await new Promise((resolve) => setTimeout(resolve, 40));
    });
    expect(commits).toBe(settled + 1);
  });

  it("tells the plugin when a drawer covers the editor", async () => {
    const client = createMockRackClient();
    const setDrawer = vi.spyOn(client, "setDrawer");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Diagnostics" }));
    await waitFor(() => expect(setDrawer).toHaveBeenLastCalledWith(true));
    await act(async () => {
      fireEvent.keyDown(window, { key: "Escape" });
    });
    await waitFor(() => expect(setDrawer).toHaveBeenLastCalledWith(false));
  });

  it("reports where the bypass button is, and that it's gone when the strip goes", async () => {
    const client = createMockRackClient();
    const report = vi.spyOn(client, "reportBypassBox");
    const view = renderRack(client);
    await screen.findByRole("button", { name: "Bypass" });
    await waitFor(() => expect(report).toHaveBeenCalled());
    const box = report.mock.calls[0]?.[0];
    expect(box).toHaveLength(4);
    view.unmount();
    expect(report).toHaveBeenLastCalledWith(null);
  });

  it("maps macros and edits routing", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Macros" }));
    const select = await screen.findByRole("combobox", { name: "Macro 5 target" });
    fireEvent.change(select, { target: { value: "2" } });
    await waitFor(async () => expect((await client.macros()).macros[4]?.paramName).toBe("Tone"));
    fireEvent.click(screen.getByRole("button", { name: "Routing" }));
    const cell = await screen.findByRole("button", { name: "Sidechain 1 L to Plug-in in L" });
    expect(cell.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(cell);
    await waitFor(async () => expect((await client.matrix()).inputCustom).toBe(true));
    await screen.findByRole("button", { name: "Reset" });
  });

  it("offers the rack's own actions for each parameter, as a plugin's menu has them", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Macros" }));
    const params = await screen.findByRole("region", { name: "Parameters" });
    const pick = async (...path: string[]) => {
      fireEvent.click(within(params).getByRole("button", { name: "Actions for Tone" }));
      for (const name of path) fireEvent.click(await within(params).findByRole("menuitem", { name }));
    };
    await pick("Map to Macro", "Macro 3");
    await waitFor(async () => expect((await client.macros()).macros[2]?.paramName).toBe("Tone"));
    await within(params).findByText("Macro 3");
    expect(within(params).queryByRole("menu"), "closed once chosen").toBeNull();
    // Learning uses the macro it has.
    await pick("Learn MIDI");
    await waitFor(async () => expect((await client.status()).learning).toBe(2));
    await pick("Remove Mapping");
    await waitFor(async () => expect((await client.macros()).macros[2]?.paramId).toBeNull());
    // Escape closes the menu without a choice.
    fireEvent.click(within(params).getByRole("button", { name: "Actions for Tone" }));
    const first = await within(params).findByRole("menuitem", { name: "Map to Macro" });
    fireEvent.keyDown(first, { key: "Escape" });
    await waitFor(() => expect(within(params).queryByRole("menu")).toBeNull());
  });

  it("labels a 7.1.4 rack's routing by speaker", async () => {
    const sevenOneFour = [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17];
    const client = createMockRackClient({
      main: { channels: 12, kind: "surround", positions: sevenOneFour },
    });
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Routing" }));
    const input = await screen.findByRole("table", { name: "Input routing" });
    // 12 main channels and 4 stereo sidechains, each a row.
    expect(within(input).getAllByRole("rowheader")).toHaveLength(20);
    expect(within(input).getByRole("rowheader", { name: "Input Trr" })).toBeTruthy();
    expect(within(input).getByRole("rowheader", { name: "Sidechain 4 R" })).toBeTruthy();
  });

  it("routes an instrument's 32 stereo outputs", async () => {
    const client = createMockRackClient({ kind: "instrument" });
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Routing" }));
    const output = await screen.findByRole("table", { name: "Output routing" });
    expect(within(output).getAllByRole("columnheader")).toHaveLength(1 + 64);
    expect(within(output).getByRole("columnheader", { name: "Aux 31 R" })).toBeTruthy();
  });

  it("shows a MIDI effect rack's notes instead of routing", async () => {
    const mock = createMockRackClient({ kind: "note-effect" });
    let notes = false;
    const client: RackClient = {
      ...mock,
      status: async () => ({ ...(await mock.status()), notes }),
    };
    renderRack(client);
    await screen.findByRole("img", { name: "Notes: quiet" });
    expect(screen.queryByRole("button", { name: "Routing" })).toBeNull();
    notes = true;
    await screen.findByRole("img", { name: "Notes: playing" });
  });

  it("says when the plugin took another layout than the rack's", async () => {
    const mock = createMockRackClient();
    const client: RackClient = { ...mock, status: async () => ({ ...(await mock.status()), adapted: true }) };
    renderRack(client);
    expect((await screen.findByText("Adapted")).getAttribute("title")).toContain("routing converts");
  });

  it("asks before moving a mapping a new build left in doubt", async () => {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    // As the rack reports a rebuild whose "Drive" (macro 3) may now be "Tone".
    let flagged = true;
    const client: RackClient = {
      ...mock,
      macros: async () => {
        const data = await mock.macros();
        if (flagged)
          data.macros[2] = {
            ...data.macros[2]!,
            name: "Macro 3",
            present: false,
            flag: { kind: "ambiguous", why: "shape-changed", candidates: [{ paramId: 2, name: "Tone" }] },
          };
        return data;
      },
      acceptMacro: async (index) => {
        flagged = false;
        await mock.mapMacro(index, 2);
      },
    };
    const accept = vi.spyOn(client, "acceptMacro");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Macros" }));
    const check = await screen.findByRole("region", { name: "Mappings to check" });
    expect(check.textContent).toContain("drives nothing until you choose");
    expect(check.textContent).toContain("Suggested: Tone");
    fireEvent.click(within(check).getByRole("button", { name: "Accept macro 3" }));
    await waitFor(() => expect(accept).toHaveBeenCalledWith(2));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Mappings to check" })).toBeNull());
    expect((await client.macros()).macros[2]?.paramName).toBe("Tone");
  });

  it("offers Follow or Stay while the source has moved on", async () => {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    let standby = true;
    const client: RackClient = {
      ...mock,
      status: async () => {
        const status = await mock.status();
        return standby
          ? {
              ...status,
              state: "standby",
              standby: { kind: "moved-on" },
              offer: { source: "Studio", identity: "drums", identifier: "clap:com.freqlab.nova-synth", version: "3" },
            }
          : status;
      },
      follow: async () => {
        standby = false;
        await mock.load("clap:com.freqlab.nova-synth");
      },
    };
    const follow = vi.spyOn(client, "follow");
    renderRack(client);
    const strip = await screen.findByRole("group", { name: /Rack/ });
    await within(strip).findByText("Standby: the source moved to drums");
    expect(within(strip).getByRole("img", { name: "Status: warn" })).toBeTruthy();
    fireEvent.click(within(strip).getByRole("button", { name: "Follow" }));
    await waitFor(() => expect(follow).toHaveBeenCalled());
    await within(strip).findByRole("button", { name: /Nova Synth/ });
    expect(within(strip).queryByRole("button", { name: "Stay" })).toBeNull();
  });

  it("says what a new build changed and rolls back in one click", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    await client.setWatch(true);
    await client.reload();
    const rollback = vi.spyOn(client, "rollback");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Changes" }));
    const changes = await screen.findByRole("region", { name: "What changed" });
    expect(changes.textContent).toContain("build 1 → build 2");
    expect(changes.textContent).toContain("Renamed: Mode → Character");
    expect(changes.textContent).toContain("Latency: 0 samples → 64 samples");
    expect(changes.textContent).toContain("took the previous build's state");
    fireEvent.click(within(changes).getByRole("button", { name: "Roll back to build 1" }));
    await waitFor(() => expect(rollback).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryByRole("button", { name: "Changes" })).toBeNull());
  });

  it("says why the hosted editor didn't open, and tries again", async () => {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    const client: RackClient = {
      ...mock,
      status: async () => {
        const status = await mock.status();
        return {
          ...status,
          plugin: status.plugin && { ...status.plugin, hasEditor: true, editor: "closed" },
          editor: status.editor && { ...status.editor, error: "the host window has no view to embed in" },
        };
      },
    };
    const open = vi.spyOn(client, "openEditor");
    renderRack(client);
    await screen.findByRole("heading", { name: "Nova Gain's editor didn't open" });
    expect(screen.getByText("the host window has no view to embed in")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(open).toHaveBeenCalled());
  });

  it("says a plugin's editor is in a window it made itself", async () => {
    const mock = createMockRackClient();
    await mock.load("clap:com.freqlab.nova-gain");
    const client: RackClient = {
      ...mock,
      status: async () => {
        const status = await mock.status();
        return { ...status, plugin: status.plugin && { ...status.plugin, hasEditor: true, editor: "own" } };
      },
    };
    renderRack(client);
    await screen.findByRole("heading", { name: "Nova Gain's editor is in its own window" });
    expect(screen.getByText(/in a window it makes itself/)).toBeTruthy();
  });

  it("names channels and judges the status light", () => {
    const stereo = { channels: 2, kind: "stereo", positions: null } as const;
    const mono = { channels: 1, kind: "mono", positions: null } as const;
    expect(busChannelLabels([{ ...stereo, name: "Input" }, mono], ["", "Side"])).toEqual([
      "Input L",
      "Input R",
      "Side M",
    ]);
    // Speakers by position: 6.0's back centre, not 5.1's LFE.
    const sixZero = { channels: 6, kind: "surround", positions: [0, 1, 2, 4, 5, 8] } as const;
    expect(busChannelLabels([sixZero], ["Out"])).toEqual(["Out L", "Out R", "Out C", "Out Ls", "Out Rs", "Out Cs"]);
    expect(busChannelLabels([{ channels: 4, kind: "ambisonic", positions: null }])).toEqual([
      "Bus 1 ACN0",
      "Bus 1 ACN1",
      "Bus 1 ACN2",
      "Bus 1 ACN3",
    ]);
    expect(busChannelLabels([{ channels: 3, kind: "channels", positions: null }])).toEqual([
      "Bus 1 1",
      "Bus 1 2",
      "Bus 1 3",
    ]);
    const matrix = withGain({ inputs: 2, outputs: 2, gains: [1, 0, 0, 1] }, 1, 0, 0.5);
    expect(matrix.gains).toEqual([1, 0.5, 0, 1]);
    expect(statusLevel(null)).toBe("empty");
  });

  it("toggles matrix cells", () => {
    const onChange = vi.fn();
    render(
      <MatrixGrid
        matrix={{ inputs: 1, outputs: 2, gains: [1, 0] }}
        rows={["M"]}
        columns={["L", "R"]}
        label="m"
        onChange={onChange}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "M to R" }));
    expect(onChange).toHaveBeenCalledWith({ inputs: 1, outputs: 2, gains: [1, 1] });
  });
});
