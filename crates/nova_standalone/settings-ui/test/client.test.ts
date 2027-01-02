import { describe, expect, it, vi } from "vitest";

import { createStandaloneClient } from "../src";
import { fixtureState } from "./fixtures";

describe("createStandaloneClient", () => {
  it("sends each command's arguments under `request` and returns the state", async () => {
    const state = fixtureState();
    const invoke = vi.fn(() => Promise.resolve(state)) as unknown as <T>(
      command: string,
      args?: Record<string, unknown>,
    ) => Promise<T>;
    const client = createStandaloneClient(invoke);

    expect(await client.getState()).toBe(state);
    await client.setAudio({ outputDevice: null, period: 128 });
    await client.setMidi({ inputs: ["a"], outputs: [] });
    await client.setTransport({ rewind: true });
    await client.setMuteInput({ mute: true });
    await client.requestMicrophone();
    await client.choosePort({ kind: "bus-config", id: 2 });

    expect(vi.mocked(invoke).mock.calls).toEqual([
      ["standalone_get_state"],
      ["standalone_set_audio", { request: { outputDevice: null, period: 128 } }],
      ["standalone_set_midi", { request: { inputs: ["a"], outputs: [] } }],
      ["standalone_set_transport", { request: { rewind: true } }],
      ["standalone_set_mute_input", { request: { mute: true } }],
      ["standalone_request_microphone"],
      ["standalone_choose_port", { request: { kind: "bus-config", id: 2 } }],
    ]);
  });
});
