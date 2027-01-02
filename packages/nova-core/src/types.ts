// Shapes of the generated bindings (nova.generated.ts) and of the host's replies.
import type { ParamSpec } from "./params";
import type { SignalKind } from "./signals";

/** plugin.toml `[ui] option` for a web editor: "dom" (React DOM), "r3f-hybrid" (DOM with a
 * 3D canvas) or "r3f-full" (all 3D). */
export type UiOption = "dom" | "r3f-hybrid" | "r3f-full";
/** How an editor adapts to its window size (plugin.toml `[ui] layout`). */
export type UiLayout = "reflow" | "scale";

/** plugin.toml `[plugin] kind`. */
export type PluginKind = "effect" | "instrument" | "note-effect";

/** The plugin's identity and editor settings from plugin.toml (generated into
 * nova.generated.ts). */
export type PluginInfo = {
  /** plugin.toml `[plugin] id`: the reverse-DNS ID (`com.you.delay`). */
  readonly id: string;
  /** plugin.toml `[plugin] name`, as hosts show it. */
  readonly name: string;
  /** plugin.toml `[plugin] vendor`, as hosts show it. */
  readonly vendor: string;
  /** plugin.toml `[plugin] kind`. */
  readonly kind: PluginKind;
  /** plugin.toml `[state] version`: bumped when saved state changes meaning (default 1). */
  readonly stateVersion: number;
  /** plugin.toml `[ui]`: the editor's option, layout, keyboard mode, size and allowed origins. */
  readonly ui: {
    readonly option: UiOption;
    /** plugin.toml `[ui] layout`: "reflow" (the layout adapts to the window) or "scale"
     * (a fixed design at `size`, scaled uniformly; see nova-react's `Skin`). Generated
     * bindings always have it; "reflow" when left out. */
    readonly layout?: UiLayout;
    /** plugin.toml `[ui] keyboard`: the keyboard mode until the user picks another. */
    readonly keyboard?: KeyboardMode;
    /** The default editor size in CSS pixels; a "scale" design's own size. */
    readonly size: readonly [number, number];
    /** The editor's size limits in CSS pixels (`size` when left out). */
    readonly minSize?: readonly [number, number];
    readonly maxSize?: readonly [number, number];
    readonly allowedOrigins: readonly string[];
  };
};

/** One `[[signal]]` from plugin.toml (generated into nova.generated.ts). */
export type SignalDecl = {
  /** plugin.toml `key`: what `client.signal` and `useSignal` take. */
  readonly key: string;
  /** The FNV-1a hash of `key` ({@link fnv1a32}): the ID its frames carry. */
  readonly id: number;
  /** What each frame holds: a peak or RMS level, a waveform, an FFT spectrum or notes. */
  readonly kind: SignalKind;
  /** `"input"` (the audio before the DSP) or `"output"` (after it). */
  readonly source: string;
  /** Points for a waveform (default 256), bins for an FFT (default 512), 1 for the other kinds. */
  readonly size: number;
};

/** A factory preset from `presets/<key>.json` (generated into nova.generated.ts). */
export type PresetDecl = {
  /** The file name without `.json`: the key `client.loadPreset` takes. */
  readonly key: string;
  /** The name hosts and the editor show. */
  readonly name: string;
  /** The preset's category; empty for none. */
  readonly category: string;
  /** The preset's comment; empty for none. */
  readonly description: string;
  /** Plain values; parameters not listed take their defaults. */
  readonly params: Readonly<Record<string, number>>;
  /** Plugin data the preset loads (its file's `data`). */
  readonly data: Readonly<Record<string, unknown>>;
};

/** What a plugin's nova.generated.ts exports. */
export type GeneratedBindings = {
  readonly plugin: PluginInfo;
  /** Every parameter, by key, in plugin.toml order (the automatic `bypass` last). */
  readonly params: Readonly<Record<string, ParamSpec>>;
  /** Every declared signal, by key. */
  readonly signals: Readonly<Record<string, SignalDecl>>;
  /** Factory presets (empty or absent without a presets/ folder). */
  readonly presets?: readonly PresetDecl[];
  /** `count = N` declarations: the parameter keys each one became, in order. */
  readonly paramArrays?: Readonly<Record<string, readonly string[]>>;
};

/** How the editor shares the keyboard with the host:
 * - `"host"` (default): every key goes to the host natively (transport, computer-keyboard
 *   MIDI, its shortcuts) unless the page claims it: a focused text field or `data-nova-keys`
 *   element, `claimKeys` / `useKeyCapture`, or a keyboard-focused control's own keys. The
 *   user can hand the editor the keyboard for a while (`setEditorKeys`).
 * - `"editor"`: the page keeps every key while it has focus, except an unclaimed Space,
 *   which still reaches the host's transport.
 * - `"js"`: the page gets every key; focus goes back to the host after each gesture. */
export type KeyboardMode = "host" | "editor" | "js";

/** One parameter's value as the plugin reports it (`nova.hello`, and its answers to a set,
 * typed text or a reset). */
export type ParamPayload = {
  /** The parameter's host ID (`ParamSpec.id`). */
  id: number;
  key: string;
  /** The plain value. */
  value: number;
  /** The value's display text. */
  text: string;
};

/** The plugin's answer to `nova.hello`: everything the editor shows, read when it connects. */
export type HelloResponse = {
  /** The plugin's identity and version. */
  plugin: {
    id: string;
    name: string;
    vendor: string;
    version: string;
    kind: PluginKind;
    /** plugin.toml `[ui]`: the editor's option, default size and whether the user may
     * resize it. The browser modes leave it out. */
    ui?: { option: UiOption; size: [number, number]; resizable: boolean };
  };
  /** Every parameter's value and text. */
  params: ParamPayload[];
  /** Editor state saved with the session (`setEditorState`). */
  editorState: Record<string, unknown>;
  /** Plugin data: non-parameter state saved with the session (see `setData`). */
  data?: Record<string, unknown>;
  /** The host's track, when the host provides it. */
  track?: TrackInfo | null;
  /** Controller mappings and automation the host shows, by parameter key. */
  indications?: Record<string, ParamIndication>;
  /** Modulated values of the parameters the host is modulating, by key. */
  modulation?: Record<string, number>;
  /** The processor's fault (see `NovaState.fault`); absent in the browser mode. */
  fault?: ProcessorFault | null;
  /** The bus set in use (see `NovaState.busConfig`); absent in the browser mode. */
  busConfig?: BusConfigState;
  /** The keyboard mode in force (the saved one, else plugin.toml's). */
  keyboardMode: KeyboardMode;
  /** The host takes some clicks on a parameter's control (see `NovaState.controlClicks`). */
  controlClicks?: boolean;
  /** The user's editor zoom saved with the session. */
  userScale?: number;
  /** How signal batches reach the page: "number-array", "base64" or "fetch". */
  encoding: string;
  /** `pluginFormat`: what the plugin runs in, `PluginFormat::as_str` in Rust: "clap", "vst3",
   * "au", "aax", "lv2", "standalone", "web" (or "browser" for the preview without a DSP). */
  runtime: { os: string; pluginFormat: string; hostName: string; debug: boolean };
};

/** The processing load the plugin measures around every block (`client.cpuLoad`). */
export type CpuLoad = {
  /** Smoothed time spent processing over the real time each block represents, 0..1. */
  load: number;
  /** Blocks that took longer than the audio they produced, since activation. */
  overruns: number;
  /** False while the plugin isn't active (nothing is measured), and in the browser. */
  active: boolean;
};

/** Everything the plugin pushes to the editor over the channel `nova.params.subscribe` opens. */
export type PushMessage =
  | { type: "params"; values: [number, number, string][] }
  | { type: "editor-state"; state: Record<string, unknown> }
  | { type: "data"; data: Record<string, unknown> }
  | { type: "messages"; messages: [number, number[]][] }
  | { type: "midi"; messages: [number, number, number][] }
  | { type: "sysex"; messages: number[][] }
  /** Binary messages from the DSP: `[tag, id, bytes]`, `id` the request a message answers
   * (0 for the DSP's own `send_bytes_to_editor`); bytes as base64 (native) or raw. */
  | { type: "bytes"; messages: [number, number, string | Uint8Array | number[]][] }
  /** Events from the plugin's main-thread side (`MainContext::emit`): `[name, value]`. */
  | { type: "events"; events: [string, unknown][] }
  /** The paths of files dropped from another app, those the plugin takes (`nova.fileDrop.accept`). */
  | { type: "fileDrop"; paths: string[] }
  | { type: "track"; track: TrackInfo | null }
  | { type: "indications"; indications: Record<string, ParamIndication> }
  | { type: "modulation"; modulation: Record<string, number> }
  | { type: "fault"; fault: ProcessorFault | null }
  | { type: "busConfig"; busConfig: BusConfigState };

/**
 * plugin.toml's `[audio] bus_configs`: the set of extra buses in use, and every set's name
 * (none when the plugin declares none). `client.requestBusConfig` asks for another.
 */
export type BusConfigState = {
  /** The set in use, an index into `names`. */
  index: number;
  names: string[];
};

/**
 * One item of Nova's own parameter menu, shown where the host has none (AU and LV2 hosts,
 * the standalone): the same items, in the same order, in every format. An entry's
 * `action` is `"enterValue"` (the editor asks for text), `"reset"` (back to the default)
 * or a number for `client.performParamMenuAction` (MIDI learn, the plugin's own items).
 */
export type ParamMenuItem =
  | { type: "entry"; label: string; action: "enterValue" | "reset" | number; enabled: boolean; checked: boolean }
  | { type: "separator" }
  | { type: "submenu"; label: string; items: ParamMenuItem[] };

/**
 * The plugin's processor stopped after an internal error (a panic): the plugin outputs
 * silence until the host restarts it (`client.reload`).
 */
export type ProcessorFault = {
  /** The panic's text in debug builds; `null` in release builds (the plugin's log has it
   * either way). */
  message: string | null;
};

/**
 * What the host shows for a parameter (CLAP param-indication; Bitwig, for one): a
 * controller mapped to it and its automation state, each with the host's colour (RGBA,
 * 0..255). Parameters the host hasn't marked have no entry.
 */
export type ParamIndication = {
  /** A controller is mapped to the parameter. */
  mapped: boolean;
  /** The mapping's colour (RGBA, 0..255), `null` when the host gives none. */
  mappingColor: [number, number, number, number] | null;
  /** The mapping's short label (the controller's name, say). */
  label: string | null;
  /** The mapping's longer description, `null` when the host gives none. */
  description: string | null;
  /** The host's automation for the parameter: none, present (not playing), playing,
   * recording, or overriding (another value has taken over from it). */
  automation: "none" | "present" | "playing" | "recording" | "overriding";
  /** The automation's colour (RGBA, 0..255), `null` when the host gives none. */
  automationColor: [number, number, number, number] | null;
};

/** The host's track (CLAP track-info; VST3 and AU through clap-wrapper), when it says. */
export type TrackInfo = {
  /** The track's name, `null` when the host gives none. */
  name: string | null;
  /** RGBA, 0..255. */
  color: [number, number, number, number] | null;
  isReturn: boolean;
  isBus: boolean;
  isMaster: boolean;
};

/** Counters from the plugin's signal stream, for diagnostics (`client.signalStats`). */
export type SignalStats = {
  /** How batches reach the page: "number-array", "base64" or "fetch". */
  encoding: string;
  /** The analysis worker's counters: frames produced, replaced before sending (superseded)
   * and sent, ticks a changed frame waited because the batch was over budget, and the mean
   * analysis time per frame in microseconds. */
  stats: {
    produced: number;
    superseded: number;
    sent: number;
    budgetDeferred: number;
    meanAnalysisMicros: number;
  };
  /** Batches the plugin failed to send to the page. */
  sendErrors: number;
};

/**
 * Filled in by each plugin's generated bindings (`nova.generated.ts`), so the hooks take
 * that plugin's parameter and signal keys and a typo is a compile error:
 *
 * ```ts
 * declare module "@freqlab/nova-core" {
 *   interface NovaRegister { params: typeof params; signals: typeof signals }
 * }
 * ```
 *
 * A `paramArrays: typeof paramArrays` entry types `useParamArray`'s ids the same way.
 */
export interface NovaRegister {}

/** This plugin's parameter keys (any string until bindings are registered). */
export type RegisteredParamKey = NovaRegister extends { params: infer P } ? keyof P & string : string;
/** This plugin's signal keys. */
export type RegisteredSignalKey = NovaRegister extends { signals: infer S } ? keyof S & string : string;
/** This plugin's parameter array ids (`count = N` declarations; any string until the
 * bindings register `paramArrays`). */
export type RegisteredParamArrayKey = NovaRegister extends { paramArrays: infer A } ? keyof A & string : string;
