// The standalone app's settings page as it ships: the built, self-contained
// crates/nova_standalone/ui/settings.html (`pnpm --filter nova-standalone-settings build`),
// opened from disk with `window.invoke` (the wxp bridge) answered by a fake app.
import { expect, type Page, test } from "@playwright/test";

import { expectNoErrors, watchConsole } from "./helpers";

const PAGE = new URL("../../../crates/nova_standalone/ui/settings.html", import.meta.url).href;

const device = (id: string, name: string, channels: number) => ({
  id,
  name,
  channels,
  rates: [44100, 48000],
  currentRate: 48000,
  minPeriod: 16,
  maxPeriod: 4096,
});

const STATE = {
  pluginName: "Nova Gain",
  audio: {
    apis: [{ id: "coreaudio", name: "Core Audio" }],
    api: "coreaudio",
    outputs: [device("out-builtin", "Built-in Output", 2), device("out-usb", "USB Interface", 8)],
    inputs: [device("in-mic", "Built-in Microphone", 1)],
    outputDevice: "out-builtin",
    inputDevice: "in-mic",
    sampleRates: [44100, 48000],
    sampleRate: 48000,
    periods: [64, 128, 256, 512],
    period: 256,
    supportsShareMode: false,
    sharedMode: true,
    takesInput: true,
    muteInput: false,
    running: true,
    error: null as string | null,
    stream: {
      sampleRate: 48000,
      period: 256,
      inputChannels: 1,
      outputChannels: 2,
      inputLatency: 480,
      outputLatency: 512,
      joinedDevices: false,
      shareMode: null,
    } as object | null,
    xruns: 0,
    pluginLatency: 0,
  },
  midi: {
    available: true,
    inputs: [
      { id: "midi-in-keys", name: "Keys", open: true, wanted: true },
      { id: "midi-in-pads", name: "Pads", open: false, wanted: false },
    ],
    outputs: [{ id: "midi-out-synth", name: "Synth", open: false, wanted: false }],
  },
  transport: { tempo: 120, numerator: 4, denominator: 4, playing: true },
  microphone: "granted",
  // A plugin with one fixed layout has no port menus.
  ports: [] as unknown[],
};

type State = typeof STATE;
type Call = { command: string; args?: { request?: Record<string, unknown> } };

/** Opens the page with a fake app behind `window.invoke`: it records every call and
 * answers with the state, changed as the Rust side would change it. */
async function open(page: Page, state: State = STATE): Promise<void> {
  await page.addInitScript((initial: State) => {
    const state = structuredClone(initial);
    const calls: Call[] = [];
    Object.assign(window, { novaCalls: calls });
    Object.assign(window, {
      invoke: async (command: string, args?: { request?: Record<string, unknown> }) => {
        calls.push({ command, args: structuredClone(args) });
        const request = args?.request ?? {};
        if (command === "standalone_set_audio") Object.assign(state.audio, request);
        if (command === "standalone_set_transport") {
          const { rewind: _rewind, ...change } = request;
          Object.assign(state.transport, change);
        }
        if (command === "standalone_set_midi") {
          const { inputs, outputs } = request as unknown as { inputs: string[]; outputs: string[] };
          for (const port of state.midi.inputs) port.wanted = inputs.includes(port.id);
          for (const port of state.midi.outputs) port.wanted = outputs.includes(port.id);
        }
        return structuredClone(state);
      },
    });
  }, state);
  await page.goto(PAGE);
  await expect(page.getByRole("heading", { name: "Audio", exact: true })).toBeVisible();
}

/** The calls made with `command`, as their `request` arguments. */
async function requests(page: Page, command: string): Promise<unknown[]> {
  const calls = await page.evaluate(() => (window as unknown as { novaCalls: Call[] }).novaCalls);
  return calls.filter((call) => call.command === command).map((call) => call.args?.request);
}

test.describe("Standalone settings page", () => {
  test("renders the devices and the running stream", async ({ page }) => {
    const errors = watchConsole(page);
    await open(page);
    await expect(page.getByRole("heading", { level: 1 })).toContainText("Nova Gain");
    await expect(page.getByLabel("Output device")).toHaveValue("out-builtin");
    await expect(page.getByLabel("Output device").locator("option")).toHaveText([
      "None",
      "Built-in Output (2 ch)",
      "USB Interface (8 ch)",
    ]);
    await expect(page.getByLabel("Input device")).toHaveValue("in-mic");
    await expect(page.getByRole("status")).toHaveText("Running");
    await expect(page.getByText("48,000 Hz, 256 frames, 1 in / 2 out")).toBeVisible();
    await expect(page.getByTestId("buffer-latency")).toHaveText("5.3 ms");
    expectNoErrors(errors);
  });

  test("choosing an output device and a buffer size sends standalone_set_audio", async ({ page }) => {
    await open(page);
    await page.getByLabel("Output device").selectOption("out-usb");
    await page.getByLabel("Buffer size").selectOption("128");
    await expect(page.getByTestId("buffer-latency")).toHaveText("2.7 ms");
    expect(await requests(page, "standalone_set_audio")).toEqual([{ outputDevice: "out-usb" }, { period: 128 }]);
  });

  test("ticking a MIDI input sends standalone_set_midi", async ({ page }) => {
    await open(page);
    await page.getByRole("checkbox", { name: "Pads" }).check();
    await expect(page.getByRole("checkbox", { name: "Pads" })).toBeChecked();
    expect(await requests(page, "standalone_set_midi")).toEqual([
      { inputs: ["midi-in-keys", "midi-in-pads"], outputs: [] },
    ]);
  });

  test("the transport controls send standalone_set_transport", async ({ page }) => {
    await open(page);
    await page.getByLabel("Tempo (BPM)").fill("98.5");
    await page.getByLabel("Tempo (BPM)").press("Enter");
    await page.getByLabel("Beats per bar").fill("0");
    await page.getByLabel("Beats per bar").press("Tab");
    await expect(page.getByRole("alert")).toContainText("whole number from 1 to 64");
    await page.getByLabel("Beats per bar").fill("7");
    await page.getByLabel("Beats per bar").press("Enter");
    await page.getByLabel("Note value").selectOption("8");
    await page.getByRole("button", { name: "Stop" }).click();
    await expect(page.getByRole("button", { name: "Play" })).toBeVisible();
    await page.getByRole("button", { name: "Rewind" }).click();
    expect(await requests(page, "standalone_set_transport")).toEqual([
      { tempo: 98.5 },
      { numerator: 7 },
      { denominator: 8 },
      { playing: false },
      { rewind: true },
    ]);
  });

  test("shows the error text when the stream isn't running", async ({ page }) => {
    const stopped = structuredClone(STATE);
    stopped.audio.running = false;
    stopped.audio.stream = null;
    stopped.audio.error = "Built-in Output: the device is in use by another app";
    await open(page, stopped);
    await expect(page.getByRole("status")).toHaveText("Built-in Output: the device is in use by another app");
    await expect(page.getByText(/^Latency:/)).toHaveCount(0);
  });

  test("polls the state while it is open", async ({ page }) => {
    await open(page);
    await expect
      .poll(async () => (await requests(page, "standalone_get_state")).length, { timeout: 5_000 })
      .toBeGreaterThanOrEqual(3);
  });
});
