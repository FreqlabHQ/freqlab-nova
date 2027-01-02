// A settings state for tests: a running stream on two devices, with MIDI ports.
import { vi } from "vitest";

import type { StandaloneClient, StandaloneState } from "../src";

export function fixtureState(overrides: (state: StandaloneState) => void = () => {}): StandaloneState {
  const state: StandaloneState = {
    pluginName: "Nova Gain",
    audio: {
      apis: [
        { id: "coreaudio", name: "Core Audio" },
        { id: "null", name: "No audio" },
      ],
      api: "coreaudio",
      outputs: [
        {
          id: "out-builtin",
          name: "Built-in Output",
          channels: 2,
          rates: [44100, 48000],
          currentRate: 48000,
          minPeriod: 16,
          maxPeriod: 4096,
        },
        {
          id: "out-usb",
          name: "USB Interface",
          channels: 8,
          rates: [48000, 96000],
          currentRate: 48000,
          minPeriod: 32,
          maxPeriod: 2048,
        },
      ],
      inputs: [
        {
          id: "in-mic",
          name: "Built-in Microphone",
          channels: 1,
          rates: [48000],
          currentRate: 48000,
          minPeriod: 16,
          maxPeriod: 4096,
        },
      ],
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
      error: null,
      stream: {
        sampleRate: 48000,
        period: 256,
        inputChannels: 1,
        outputChannels: 2,
        inputLatency: 480,
        outputLatency: 0,
        joinedDevices: true,
        shareMode: null,
      },
      xruns: 3,
      pluginLatency: 0,
    },
    midi: {
      available: true,
      inputs: [
        { id: "midi-in-keys", name: "Keys", open: true, wanted: true },
        { id: "midi-in-pads", name: "Pads", open: false, wanted: false },
      ],
      outputs: [{ id: "midi-out-synth", name: "Synth", open: false, wanted: true }],
    },
    transport: { tempo: 120, numerator: 4, denominator: 4, playing: true },
    microphone: "granted",
    ports: [],
  };
  overrides(state);
  return state;
}

/** A client whose every command answers with `state`. */
export function fakeClient(state: StandaloneState) {
  const answer = () => Promise.resolve(state);
  return {
    getState: vi.fn(answer),
    setAudio: vi.fn(answer),
    setMidi: vi.fn(answer),
    setTransport: vi.fn(answer),
    setMuteInput: vi.fn(answer),
    requestMicrophone: vi.fn(answer),
    choosePort: vi.fn(answer),
  } satisfies StandaloneClient;
}
