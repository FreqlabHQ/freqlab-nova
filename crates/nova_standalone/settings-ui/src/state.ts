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

/** A main-port layout, by channel count. */
export type MainLayout = { input: number; output: number; ambisonic: boolean };

/** Where a port's channels go: after the port before it's, nowhere, or from a device
 * channel (0-based). */
export type PortRoute = "auto" | "off" | { from: number };

/** What choosing a port menu's item does, sent back as it came (`standalone_choose_port`). */
export type PortChoice =
  | { kind: "bus-config"; id: number }
  | { kind: "main-layout"; layout: MainLayout }
  | { kind: "route"; isInput: boolean; port: number; route: PortRoute };

export type PortOption = { title: string; checked: boolean; choice: PortChoice };

/** One of the Audio menu's port menus, with the same items in the same order: one group, or
 * a group per port for routing (titled by the port). */
export type PortMenu = {
  id: "bus-config" | "channel-layout" | "input-routing" | "output-routing";
  title: string;
  groups: { title: string | null; options: PortOption[] }[];
};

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
    /** The plugin's latency in frames, as it reported it at activation. */
    pluginLatency: number;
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
  /** The port menus the plugin has (none for a plugin with one fixed layout). */
  ports: PortMenu[];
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
