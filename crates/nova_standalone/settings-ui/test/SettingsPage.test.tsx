// @vitest-environment happy-dom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SettingsPage, type StandaloneState } from "../src";
import { fakeClient, fixtureState } from "./fixtures";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

/** Renders the page and waits for the first state. Polling is slow unless a test asks. */
async function setup(state: StandaloneState = fixtureState(), pollInterval = 60_000) {
  const client = fakeClient(state);
  render(<SettingsPage client={client} pollInterval={pollInterval} />);
  await screen.findByRole("heading", { name: "Audio" });
  return client;
}

const section = (name: string) => screen.getByRole("region", { name });
const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));
const changeVisibility = () =>
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });

describe("SettingsPage", () => {
  it("shows the plugin, the devices and the running stream", async () => {
    await setup();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toContain("Nova Gain");
    const audio = section("Audio");
    expect(within(audio).getByLabelText<HTMLSelectElement>("Output device").value).toBe("out-builtin");
    expect(within(audio).getByRole("option", { name: "USB Interface (8 ch)" })).toBeTruthy();
    expect(within(audio).getByLabelText<HTMLSelectElement>("Input device").value).toBe("in-mic");
    expect(within(audio).getByLabelText<HTMLSelectElement>("Sample rate").value).toBe("48000");
    expect(within(audio).getByRole("status").textContent).toBe("Running");
    expect(audio.textContent).toContain("48,000 Hz, 256 frames, 1 in / 2 out");
    expect(audio.textContent).toContain("Latency: input 480 frames (10 ms), output unknown");
    expect(audio.textContent).toContain("Joined devices (drift-corrected)");
    expect(audio.textContent).toContain("Dropouts (xruns): 3");
  });

  it("shows the plugin's latency with the stream", async () => {
    await setup(
      fixtureState((state) => {
        state.audio.pluginLatency = 96;
      }),
    );
    expect(section("Audio").textContent).toContain("Plugin latency: 96 frames (2.0 ms)");
  });

  it("has no ports section for a plugin with one fixed layout", async () => {
    await setup();
    expect(screen.queryByRole("region", { name: "Ports" })).toBeNull();
  });

  it("offers the port menus' items in their order and sends the chosen one", async () => {
    const stereo = { input: 2, output: 2, ambisonic: false };
    const client = await setup(
      fixtureState((state) => {
        state.ports = [
          {
            id: "channel-layout",
            title: "Channel Layout",
            groups: [
              {
                title: null,
                options: [
                  {
                    title: "Mono",
                    checked: false,
                    choice: { kind: "main-layout", layout: { input: 1, output: 1, ambisonic: false } },
                  },
                  { title: "Stereo", checked: true, choice: { kind: "main-layout", layout: stereo } },
                ],
              },
            ],
          },
          {
            id: "input-routing",
            title: "Input Routing",
            groups: [
              {
                title: "Sidechain",
                options: [
                  {
                    title: "Automatic (3–4)",
                    checked: true,
                    choice: { kind: "route", isInput: true, port: 1, route: "auto" },
                  },
                  { title: "Off", checked: false, choice: { kind: "route", isInput: true, port: 1, route: "off" } },
                  {
                    title: "1–2",
                    checked: false,
                    choice: { kind: "route", isInput: true, port: 1, route: { from: 0 } },
                  },
                ],
              },
            ],
          },
        ];
      }),
    );
    const ports = section("Ports");
    const layout = within(ports).getByLabelText<HTMLSelectElement>("Channel Layout");
    expect(layout.value).toBe("1");
    expect(
      within(layout)
        .getAllByRole("option")
        .map((option) => option.textContent),
    ).toEqual(["Mono", "Stereo"]);
    const routing = within(ports).getByRole("group", { name: "Input Routing" });
    const sidechain = within(routing).getByLabelText<HTMLSelectElement>("Sidechain");
    expect(
      within(sidechain)
        .getAllByRole("option")
        .map((option) => option.textContent),
    ).toEqual(["Automatic (3–4)", "Off", "1–2"]);
    fireEvent.change(sidechain, { target: { value: "2" } });
    await wait(0);
    expect(client.choosePort).toHaveBeenCalledWith({ kind: "route", isInput: true, port: 1, route: { from: 0 } });
  });

  it("shows a placeholder where no item of a port menu is ticked", async () => {
    const client = await setup(
      fixtureState((state) => {
        state.ports = [
          {
            id: "bus-config",
            title: "Bus Configuration",
            groups: [
              {
                title: null,
                options: [
                  { title: "Stereo", checked: false, choice: { kind: "bus-config", id: 1 } },
                  { title: "Stereo + Sidechain", checked: false, choice: { kind: "bus-config", id: 2 } },
                ],
              },
            ],
          },
        ];
      }),
    );
    const select = screen.getByLabelText<HTMLSelectElement>("Bus Configuration");
    expect(select.value).toBe("");
    fireEvent.change(select, { target: { value: "" } });
    fireEvent.change(select, { target: { value: "1" } });
    await wait(0);
    expect(client.choosePort).toHaveBeenCalledTimes(1);
    expect(client.choosePort).toHaveBeenCalledWith({ kind: "bus-config", id: 2 });
  });

  it("shows the buffer's latency beside the buffer size", async () => {
    await setup(
      fixtureState((state) => {
        state.audio.period = 512;
        state.audio.sampleRate = 44100;
      }),
    );
    expect(screen.getByLabelText<HTMLSelectElement>("Buffer size").value).toBe("512");
    expect(screen.getByTestId("buffer-latency").textContent).toBe("12 ms");
  });

  it("hides the input controls when the plugin takes no input", async () => {
    await setup(
      fixtureState((state) => {
        state.audio.takesInput = false;
        state.audio.inputDevice = null;
      }),
    );
    expect(screen.queryByLabelText("Input device")).toBeNull();
    expect(screen.queryByLabelText("Mute input")).toBeNull();
    expect(screen.queryByText(/can feed back/)).toBeNull();
  });

  it("shows the mute toggle with its feedback warning when the plugin takes input", async () => {
    const client = await setup();
    const mute = screen.getByLabelText("Mute input");
    expect(screen.getByText(/can feed back/).id).toBe(mute.getAttribute("aria-describedby"));
    fireEvent.click(mute);
    expect(client.setMuteInput).toHaveBeenCalledWith({ mute: true });
  });

  it("offers exclusive mode only where the API supports a share mode", async () => {
    await setup();
    expect(screen.queryByLabelText("Exclusive mode")).toBeNull();
    cleanup();
    const client = await setup(
      fixtureState((state) => {
        state.audio.supportsShareMode = true;
        state.audio.sharedMode = true;
      }),
    );
    const exclusive = screen.getByLabelText<HTMLInputElement>("Exclusive mode");
    expect(exclusive.checked).toBe(false);
    fireEvent.click(exclusive);
    expect(client.setAudio).toHaveBeenCalledWith({ sharedMode: false });
  });

  it("sends each audio choice as it is made", async () => {
    const client = await setup();
    fireEvent.change(screen.getByLabelText("Audio system"), { target: { value: "null" } });
    fireEvent.change(screen.getByLabelText("Output device"), { target: { value: "out-usb" } });
    fireEvent.change(screen.getByLabelText("Input device"), { target: { value: "" } });
    fireEvent.change(screen.getByLabelText("Sample rate"), { target: { value: "44100" } });
    fireEvent.change(screen.getByLabelText("Buffer size"), { target: { value: "128" } });
    expect(client.setAudio.mock.calls).toEqual([
      [{ api: "null" }],
      [{ outputDevice: "out-usb" }],
      [{ inputDevice: null }],
      [{ sampleRate: 44100 }],
      [{ period: 128 }],
    ]);
  });

  it("shows the error when the stream isn't running", async () => {
    await setup(
      fixtureState((state) => {
        state.audio.running = false;
        state.audio.stream = null;
        state.audio.error = "The output device is in use by another app.";
      }),
    );
    expect(screen.getByRole("status").textContent).toBe("The output device is in use by another app.");
    expect(section("Audio").textContent).not.toContain("Latency");
  });

  it("keeps a remembered device that has gone in the list", async () => {
    await setup(
      fixtureState((state) => {
        state.audio.outputDevice = "out-unplugged";
      }),
    );
    const output = screen.getByLabelText<HTMLSelectElement>("Output device");
    expect(output.value).toBe("out-unplugged");
    expect(output.selectedOptions[0]?.textContent).toBe("out-unplugged (not connected)");
  });

  it("sends the MIDI ports to keep open when one is ticked or unticked", async () => {
    const client = await setup();
    const midi = section("MIDI");
    expect(within(midi).getByRole("group", { name: "Outputs" }).textContent).toContain("Synth (not connected)");
    fireEvent.click(within(midi).getByLabelText("Pads"));
    fireEvent.click(within(midi).getByLabelText(/^Synth/));
    expect(client.setMidi.mock.calls).toEqual([
      [{ inputs: ["midi-in-keys", "midi-in-pads"], outputs: ["midi-out-synth"] }],
      [{ inputs: ["midi-in-keys"], outputs: [] }],
    ]);
  });

  it("says when MIDI is unavailable", async () => {
    await setup(
      fixtureState((state) => {
        state.midi = { available: false, inputs: [], outputs: [] };
      }),
    );
    expect(section("MIDI").textContent).toContain("MIDI is unavailable on this system.");
    expect(within(section("MIDI")).queryAllByRole("checkbox")).toHaveLength(0);
  });

  it("sends tempo and time signature changes once they are committed", async () => {
    const client = await setup();
    const tempo = screen.getByLabelText("Tempo (BPM)");
    fireEvent.change(tempo, { target: { value: "98.5" } });
    expect(client.setTransport).not.toHaveBeenCalled();
    fireEvent.keyDown(tempo, { key: "Enter" });
    fireEvent.change(screen.getByLabelText("Beats per bar"), { target: { value: "7" } });
    fireEvent.blur(screen.getByLabelText("Beats per bar"));
    fireEvent.change(screen.getByLabelText("Note value"), { target: { value: "8" } });
    expect(client.setTransport.mock.calls).toEqual([[{ tempo: 98.5 }], [{ numerator: 7 }], [{ denominator: 8 }]]);
  });

  it("keeps an invalid tempo or beat count in the field with its error, unsent", async () => {
    const client = await setup();
    const tempo = screen.getByLabelText<HTMLInputElement>("Tempo (BPM)");
    fireEvent.change(tempo, { target: { value: "1000" } });
    fireEvent.blur(tempo);
    expect(tempo.value).toBe("1000");
    expect(tempo.getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("alert").textContent).toBe("Tempo must be from 1 to 999 BPM.");
    fireEvent.keyDown(tempo, { key: "Escape" });
    expect(tempo.value).toBe("120");
    expect(tempo.getAttribute("aria-invalid")).toBe("false");

    const beats = screen.getByLabelText<HTMLInputElement>("Beats per bar");
    fireEvent.change(beats, { target: { value: "2.5" } });
    fireEvent.keyDown(beats, { key: "Enter" });
    expect(screen.getByRole("alert").textContent).toContain("whole number from 1 to 64");
    expect(client.setTransport).not.toHaveBeenCalled();
  });

  it("offers only powers of two up to 64 as note values", async () => {
    await setup();
    const values = within(screen.getByLabelText("Note value"))
      .getAllByRole("option")
      .map((option) => option.textContent);
    expect(values).toEqual(["1", "2", "4", "8", "16", "32", "64"]);
  });

  it("plays, stops and rewinds", async () => {
    const client = await setup();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    fireEvent.click(screen.getByRole("button", { name: "Rewind" }));
    expect(client.setTransport.mock.calls).toEqual([[{ playing: false }], [{ rewind: true }]]);
    cleanup();
    const stopped = await setup(
      fixtureState((state) => {
        state.transport.playing = false;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    expect(stopped.setTransport).toHaveBeenCalledWith({ playing: true });
  });

  it("asks for microphone access only while it is undetermined, and hides when not needed", async () => {
    await setup();
    expect(section("Microphone").textContent).toContain("Microphone access is allowed.");
    expect(screen.queryByRole("button", { name: "Request access" })).toBeNull();
    cleanup();

    const client = await setup(
      fixtureState((state) => {
        state.microphone = "undetermined";
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Request access" }));
    expect(client.requestMicrophone).toHaveBeenCalledTimes(1);
    cleanup();

    await setup(
      fixtureState((state) => {
        state.microphone = "not-needed";
      }),
    );
    expect(screen.queryByRole("region", { name: "Microphone" })).toBeNull();
  });

  it("shows the state a command answers with", async () => {
    const client = await setup();
    client.setAudio.mockResolvedValueOnce(
      fixtureState((state) => {
        state.audio.period = 128;
      }),
    );
    fireEvent.change(screen.getByLabelText("Buffer size"), { target: { value: "128" } });
    await wait(0);
    expect(screen.getByTestId("buffer-latency").textContent).toBe("2.7 ms");
  });

  it("shows a failed command and keeps the last state", async () => {
    const client = await setup();
    client.setAudio.mockRejectedValueOnce(new Error("the app is busy; try again"));
    fireEvent.change(screen.getByLabelText("Buffer size"), { target: { value: "128" } });
    await wait(0);
    expect(screen.getByRole("alert").textContent).toBe("the app is busy; try again");
    expect(screen.getByLabelText<HTMLSelectElement>("Buffer size").value).toBe("256");
  });

  it("drops a poll answered after a newer change", async () => {
    let hidden = false;
    vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
    const client = await setup();
    let answerPoll: (state: StandaloneState) => void = () => {};
    client.getState.mockImplementationOnce(() => new Promise((resolve) => (answerPoll = resolve)));
    client.setAudio.mockResolvedValueOnce(
      fixtureState((state) => {
        state.audio.period = 128;
      }),
    );
    // Hiding and showing the page polls again; that poll is still out when the change lands.
    hidden = true;
    changeVisibility();
    hidden = false;
    changeVisibility();
    fireEvent.change(screen.getByLabelText("Buffer size"), { target: { value: "128" } });
    await wait(0);
    answerPoll(fixtureState());
    await wait(0);
    expect(screen.getByTestId("buffer-latency").textContent).toBe("2.7 ms");
  });

  it("polls every interval while visible and stops while hidden", async () => {
    let hidden = false;
    vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
    const client = await setup(fixtureState(), 20);
    await wait(70);
    const whileVisible = client.getState.mock.calls.length;
    expect(whileVisible).toBeGreaterThanOrEqual(3);

    hidden = true;
    changeVisibility();
    await wait(70);
    expect(client.getState.mock.calls.length).toBe(whileVisible);

    hidden = false;
    changeVisibility();
    expect(client.getState.mock.calls.length).toBe(whileVisible + 1);
  });
});
