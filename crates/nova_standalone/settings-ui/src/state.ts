// The settings page's contract with crates/nova_standalone/src/settings_page.rs. Every
// command answers with the whole `StandaloneState`.

export type AudioDevice = {
  id: string;
  name: string;
  channels: number;
  rates: number[];
  currentRate: number;
  minPeriod: number;
  maxPeriod: number;
};

export type AudioStream = {
  sampleRate: number;
  period: number;
  inputChannels: number;
  outputChannels: number;
  /** In frames at `sampleRate`; 0 when the API doesn't report it. */
  inputLatency: number;
  outputLatency: number;
  /** Input and output are separate devices, joined with drift correction. */
  joinedDevices: boolean;
  shareMode: "exclusive" | "shared" | null;
};

export type MidiPort = {
  id: string;
  name: string;
  open: boolean;
  /** Chosen on this page (or by a launch flag), whether or not it is open. */
  wanted: boolean;
};

export type MicrophoneStatus = "granted" | "denied" | "undetermined" | "not-needed";

export type StandaloneState = {
  pluginName: string;
  audio: {
    apis: { id: string; name: string }[];
    api: string;
    outputs: AudioDevice[];
    inputs: AudioDevice[];
    /** `null`: no device. */
    outputDevice: string | null;
    inputDevice: string | null;
    sampleRates: number[];
    sampleRate: number;
    /** Buffer sizes in frames. */
    periods: number[];
    period: number;
    supportsShareMode: boolean;
    sharedMode: boolean;
    takesInput: boolean;
    muteInput: boolean;
    running: boolean;
    error: string | null;
    stream: AudioStream | null;
    xruns: number;
  };
  midi: {
    available: boolean;
    inputs: MidiPort[];
    outputs: MidiPort[];
  };
  transport: {
    tempo: number;
    numerator: number;
    denominator: number;
    playing: boolean;
  };
  microphone: MicrophoneStatus;
};

/** `standalone_set_audio`: only the fields present change; `null` chooses no device. */
export type SetAudioRequest = {
  api?: string;
  inputDevice?: string | null;
  outputDevice?: string | null;
  sampleRate?: number;
  period?: number;
  sharedMode?: boolean;
};

/** `standalone_set_midi`: the port IDs to keep open; the others close. */
export type SetMidiRequest = {
  inputs: string[];
  outputs: string[];
};

export type SetTransportRequest = {
  tempo?: number;
  numerator?: number;
  denominator?: number;
  playing?: boolean;
  rewind?: boolean;
};

export type SetMuteInputRequest = {
  mute: boolean;
};
