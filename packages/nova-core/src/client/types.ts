import type { FrontendRuntime, FrontendTransport } from "@freqlab/nova-frontend-runtime";
import type { StoreApi } from "zustand/vanilla";

import type { ParamSpec } from "../params";
import type { SignalBuffer, SignalRegistry } from "../signals";
import type {
  BusConfigState,
  CpuLoad,
  GeneratedBindings,
  HelloResponse,
  KeyboardMode,
  ParamIndication,
  ParamMenuItem,
  PresetDecl,
  ProcessorFault,
  SignalStats,
  TrackInfo,
} from "../types";

/** A parameter as the store holds it. */
export type ParamState = {
  /** The plain value. */
  value: number;
  /** The display text: the plugin's, with Nova's formatting shown until it arrives. */
  text: string;
  /** The control position, 0..1, with the taper applied (`normalize`). */
  normalized: number;
};

/** Where a parameter's control is drawn, in CSS pixels from the editor's top-left corner. */
export type ControlBox = {
  key: string;
  /** Left edge. */
  x: number;
  /** Top edge. */
  y: number;
  width: number;
  height: number;
};

/** Parameter keys of the bindings (plain `string` when the bindings aren't typed). */
export type ParamKey<B extends GeneratedBindings = GeneratedBindings> = keyof B["params"] & string;
/** Signal keys of the bindings. */
export type SignalKey<B extends GeneratedBindings = GeneratedBindings> = keyof B["signals"] & string;

/** What the client's store holds: everything an editor renders from the plugin. */
export type NovaState = {
  /** True once the first `nova.hello` has filled the store and the subscriptions are open. */
  ready: boolean;
  /** Why connecting failed; `undefined` while it hasn't. */
  error: string | undefined;
  /** The plugin's identity from `nova.hello`; `undefined` until it answers. */
  plugin: HelloResponse["plugin"] | undefined;
  /** What the plugin runs in (OS, plugin format, host, debug build); `undefined` until
   * `nova.hello` answers. */
  runtime: HelloResponse["runtime"] | undefined;
  /** Every parameter's value, text and position, by key; defaults until the plugin answers. */
  params: Record<string, ParamState>;
  /** Editor state saved with the session (`setEditorState`), such as the open view. */
  editorState: Record<string, unknown>;
  /** Plugin data: non-parameter state the DSP also sees (`Dsp::prepare_data`). */
  data: Record<string, unknown>;
  /** The host's track name and colour, when the host provides them. */
  track: TrackInfo | null;
  /** Controller mappings and automation the host shows, by parameter key. */
  indications: Record<string, ParamIndication>;
  /** The value each parameter the host is modulating sounds at (its value plus the host's
   * CLAP modulation), by key: draw a modulation ring. Unmodulated parameters are absent. */
  modulation: Record<string, number>;
  /** The processor stopped after an internal error and the plugin outputs silence until
   * the host restarts it (`reload`); `null` while it runs. `FaultBanner` in nova-react
   * shows it. */
  fault: ProcessorFault | null;
  /** plugin.toml's `[audio] bus_configs`: the set in use and every set's name
   * (`requestBusConfig`). */
  busConfig: BusConfigState;
  /** How the editor shares the keyboard with the host (`setKeyboardMode`). */
  keyboardMode: KeyboardMode;
  /** The host takes some clicks on a parameter's control for itself (Pro Tools'
   * Command+Control clicks, through AAX): `controlClick` hands them over. */
  controlClicks: boolean;
  /** The user handed the keyboard to the editor (`setEditorKeys`) until Escape or focus
   * leaves it: every key but Space reaches the page, whatever the mode. */
  editorKeys: boolean;
  /** The user's editor zoom (`setUserScale`), 1 when unset. */
  userScale: number;
  /** False while the host has the editor hidden. Scenes stop rendering then. */
  visible: boolean;
  /** How signal batches reach the page ("number-array", "base64" or "fetch"); `undefined`
   * until `nova.hello` answers. */
  encoding: string | undefined;
};

/**
 * What an editor page is connected to:
 * - `"plugin"`: the plugin, in a host (or a custom transport standing in for one);
 * - `"web"`: the plugin's real DSP running in the page (`nova web`, or a WAM's GUI);
 * - `"replay"`: the browser mode replaying a recording (`nova dev`, `nova replay`);
 * - `"preview"`: the browser mode with neither, parameters only.
 */
export type ClientMode = "plugin" | "web" | "replay" | "preview";

/**
 * When the editor's frame callbacks run:
 * - `"demand"` (the default): while a callback asks for more frames (returns `true`), and
 *   at the next frame after something new arrives (a parameter change or other push from
 *   the plugin, a signal frame that differs from the last, input on the page, or
 *   `requestFrame`). An editor where nothing moves draws nothing.
 * - `"always"`: every display frame, for an editor that animates all the time.
 *
 * Either way, nothing runs while the host has the editor hidden.
 */
export type Frameloop = "demand" | "always";

/**
 * What a page hidden by the system (its window covered, minimised or on another Space)
 * gets of parameter changes:
 * - `"hold"` (the default): the plugin holds them and sends the latest value of each at
 *   once when the page shows. Messages, state loads and the rest keep arriving.
 * - `"live"`: every change as it happens, for a page that must follow values while
 *   hidden.
 */
export type HiddenParams = "hold" | "live";

/** A frame callback: `time` from `requestAnimationFrame`, `delta` in seconds since the
 * frame before (0 on the first frame after the loop slept). Return `true` while it still
 * moves (a meter falling, an easing), so the next frame runs it again. */
export type FrameCallback = (time: number, delta: number) => boolean | void;

/**
 * One editor page's connection to the plugin (or the browser mode).
 *
 * Failed calls follow one rule. A method that returns the plugin's answer (`setText`,
 * `openFile`, the preset and state calls) rejects with the plugin's error. A method whose
 * answer is yes or no (`sendSysex`, `sendBytes`, `showParamMenu`) resolves false. Every other
 * call is fire-and-forget (`set`, `begin`, `setData`, `sendMessage`, the client's own background
 * calls): it never throws or rejects for a failure on the plugin's side, and logs it with
 * the command's name instead (one warning, and nothing more until the command has
 * succeeded again).
 */
export type NovaClient<B extends GeneratedBindings = GeneratedBindings> = {
  /** The generated bindings the client was made with. */
  readonly bindings: B;
  /** The store the client keeps the plugin's state in (see {@link NovaState}). */
  readonly store: StoreApi<NovaState>;
  /** Each signal's latest frame. */
  readonly signals: SignalRegistry;
  /** The frontend runtime the client calls the plugin through. */
  readonly runtime: FrontendRuntime;
  /** True inside a plugin WebView; false in the browser mode. */
  readonly isNative: boolean;
  /** What the editor is connected to (see {@link ClientMode}). */
  readonly mode: ClientMode;
  /** When frame callbacks run (`ConnectOptions.frameloop`; see {@link Frameloop}). */
  readonly frameloop: Frameloop;
  /** Resolves once the first `nova.hello` has filled the store. */
  readonly ready: Promise<void>;
  /** A parameter's spec from the bindings. Throws for an unknown key. */
  spec(key: ParamKey<B>): ParamSpec;
  /** Starts a gesture on a parameter (a drag): the host is told, sets until `end` go out at
   * most once a frame, and `end` records the gesture as one undo step. */
  begin(key: ParamKey<B>): void;
  /** Sets a plain value. Call between `begin` and `end` for drags. */
  set(key: ParamKey<B>, value: number): void;
  /** Sets a value by control position (0..1, taper applied), as `set` does. */
  setNormalized(key: ParamKey<B>, normalized: number): void;
  /** Ends the gesture `begin` started: the last value goes out first, and a value that moved
   * becomes one undo step. */
  end(key: ParamKey<B>): void;
  /** Parses typed text in Rust (one undo step). Rejects if the text isn't a valid value. */
  setText(key: ParamKey<B>, text: string): Promise<void>;
  /** Sets a parameter back to its default (one undo step). */
  reset(key: ParamKey<B>): void;
  /** Shows a parameter to the host under another name (`null` restores plugin.toml's):
   * mode-dependent controls. Hosts re-read parameter info; set it again after a load. */
  renameParam(key: ParamKey<B>, name: string | null): Promise<void>;
  /** Editor undo: every finished gesture (and typed value or reset), plugin data change
   * (`setData`) and `history.perform` action is one step, unless a transaction groups
   * them. Undoing a parameter step replays it as a new gesture, so hosts see it like any
   * edit. */
  readonly history: EditHistory;
  /** Tells the plugin where each parameter's control is, so a host can ask which
   * parameter is under a point (VST3 `IParameterFinder`). nova-react keeps it current. */
  reportControls(controls: readonly ControlBox[]): void;
  /** Waits for the next MIDI controller from the host to move `key` from then on (`on`
   * false stops waiting). Needs plugin.toml `[midi] learn`; resolves `null` without it.
   * Learned controllers are saved with the session. */
  learnMidi(key: ParamKey<B>, on?: boolean): Promise<MidiMap | null>;
  /** `key` no longer follows a MIDI controller. */
  forgetMidi(key: ParamKey<B>): Promise<MidiMap | null>;
  /** The controllers that move parameters, and the one waiting to learn. */
  midiMap(): Promise<MidiMap | null>;
  /** Hands a click on a parameter's control to the host (`controlClicks`); the host reads
   * the modifier keys itself. Resolves true when it took the click. */
  controlClick(key: ParamKey<B>, secondary: boolean): Promise<boolean>;
  /** Merged into the current editor state and saved with the session. It doesn't mark the
   * session changed, so a host won't ask to save for a view switch: keep what the user
   * would mind losing in plugin data (`setData`). */
  setEditorState(patch: Record<string, unknown>): void;
  /**
   * Plugin data: saved with the session and passed to the DSP's `prepare_data`. Merged into
   * the current data; a `null` value deletes its key. Values must be JSON.
   */
  setData(patch: Record<string, unknown>): void;
  /** Plays a note into the DSP (an on-screen keyboard). Velocity 0..1, default 0.8. */
  playNote(key: number, velocity?: number, channel?: number): void;
  /** Releases a note `playNote` started. Channel 0..15, default 0. */
  releaseNote(key: number, channel?: number): void;
  /** Sends MIDI channel messages (`[status, data1, data2]`: controllers, pitch bend,
   * pressure, program changes) to the DSP, as if from a MIDI input: they arrive in the
   * next block's `notes`. */
  sendMidi(messages: readonly (readonly [number, number, number])[]): void;
  /** Calls `listener` with each MIDI 1.0 message the DSP receives from the host (or, in
   * the web build, the browser's MIDI inputs): notes, controllers, bend, pressure,
   * program changes. For MIDI-learn and activity displays; the editor's own `sendMidi`
   * and `playNote` aren't echoed. Returns the unsubscribe function. */
  onMidi(listener: (message: [number, number, number]) => void): () => void;
  /** Sends one SysEx message (F0 … F7, at most 16 KiB) to the DSP: it arrives at the start
   * of the next block (`Block::sysex`). Native plugins only; the browser preview drops it.
   * Resolves false when it was refused (not SysEx, or the queue is full). */
  sendSysex(bytes: readonly number[] | Uint8Array): Promise<boolean>;
  /** Calls `listener` with each SysEx message (F0 … F7) the DSP receives from the host, as
   * `onMidi` does for channel messages. Returns the unsubscribe function. */
  onSysex(listener: (bytes: number[]) => void): () => void;
  /**
   * Sends a message to the DSP's `Dsp::message` (up to 8 numbers). `name` is hashed to the
   * tag `nova::prelude::message_tag(name)` gives in Rust.
   */
  sendMessage(name: string, values?: readonly number[]): void;
  /** Calls `listener` for each message the DSP sends with `send_to_editor` (and the
   * plugin's main-thread side with `MainContext::send_to_editor`). */
  onMessage(name: string, listener: (values: number[]) => void): () => void;
  /**
   * Sends a binary message (up to 64 KiB) to the DSP's `Dsp::message_bytes`, at the start
   * of its next block. `name` is hashed like `sendMessage`'s. Resolves false when it was refused
   * (too long, the queue is full, or the browser preview without a DSP).
   */
  sendBytes(name: string, bytes: BytesPayload): Promise<boolean>;
  /**
   * Sends a binary message to the DSP and resolves with its answer (what
   * `Dsp::message_bytes` wrote to its `Reply`; empty if nothing). Rejects when the plugin
   * refuses it, or after `timeoutMs` (default 2000) without an answer: the DSP only answers
   * while the host is processing.
   */
  request(name: string, bytes?: BytesPayload, options?: { timeoutMs?: number }): Promise<Uint8Array>;
  /** Calls `listener` for each binary message the DSP sends with `send_bytes_to_editor`.
   * The bytes are the listener's to keep. */
  onBytes(name: string, listener: (bytes: Uint8Array) => void): () => void;
  /**
   * Calls the plugin's main-thread side (`MainThread::call` in Rust) with `args` (any
   * JSON) and resolves with its answer: work that mustn't run on the audio thread, such
   * as activating a licence key or reading a file. Rejects with the plugin's error, when
   * the plugin has no main-thread side, and in the browser preview.
   */
  callMain<T = unknown>(name: string, args?: unknown): Promise<T>;
  /**
   * Calls `listener` with each drop of files from another app (a sample onto a pad): their
   * paths, and where the page's own `drop` event says they landed. Files can be dropped while
   * anyone listens, only those with the `extensions` given (any file without). The page's
   * usual drag events (dragenter, dragover, drop) show where a drag is; the paths count as
   * chosen by the user, as in `openFile`. Returns the unsubscribe function. The browser
   * preview never calls it.
   */
  onFileDrop(listener: (drop: FileDrop) => void, options?: FileDropOptions): () => void;
  /** Calls `listener` with each `name` event the plugin's main-thread side emits
   * (`MainContext::emit`): a result that took a while, such as a licence check. Returns
   * the unsubscribe function. */
  onEvent<T = unknown>(name: string, listener: (value: T) => void): () => void;
  /**
   * After the processor stopped (`fault`), asks the host to restart the plugin, which
   * builds a new processor: `fault` clears when it has. Resolves true when the plugin
   * asked; false while the processor runs, in the browser mode, or when the call failed.
   * A host may not honour the request: tell the user to switch the plugin off and on if
   * `fault` stays.
   */
  reload(): Promise<boolean>;
  /** The plugin's processing load and overruns (`useCpuLoad` polls this). The web build and
   * the preview don't measure: `{ load: 0, overruns: 0, active: false }`. */
  cpuLoad(): Promise<CpuLoad>;
  /**
   * Shows the native open dialog (or a folder picker with `directory: true`) and returns
   * the chosen paths, empty when cancelled. Keep a chosen path in plugin data (`setData`)
   * and load it in `Dsp::prepare_data`, so it recalls with the session.
   */
  openFile(options?: FileDialogOptions): Promise<string[]>;
  /** Shows the native save dialog; `undefined` when cancelled. */
  saveFile(options?: FileDialogOptions): Promise<string | undefined>;
  /** Opens an http(s) or mailto link in the default browser or mail app. */
  openUrl(url: string): Promise<void>;
  /** Shows a folder, or a file selected in its folder, in the system's file manager: a path
   * the user chose in `openFile` or `saveFile` (an exported file), or one in the plugin's own
   * folders (the user preset folder from `listUserPresets`, its data and log folders).
   * Rejects for any other path, one that doesn't exist, and in the browser preview. */
  revealPath(path: string): Promise<void>;
  /**
   * Drags the files at `paths` out of the editor to other apps (a rendered sample onto a DAW's
   * track). Call it while the mouse button is held: from a `pointermove` after the press
   * (the system's drag takes over from it), or a `dragstart` (prevent its default first). The paths are ones `revealPath` may show: files the
   * user chose or dropped, or the plugin's own (written into its data folder). Rejects for
   * others, without a held button, and in the browser preview.
   */
  dragFiles(paths: readonly string[]): Promise<void>;
  /**
   * Shows a parameter's menu at a point in the editor (CSS pixels, e.g. a contextmenu
   * event's clientX/Y): the host's own where it has one (automation, MIDI learn...), and
   * Nova's own otherwise (AU and LV2 hosts, the standalone), drawn in the page with the
   * same items in every format: Enter Value…, Reset to Default, MIDI learn and the
   * plugin's own items (`MainThread::context_menu`). Resolves true once a menu shows.
   * With `{ own: false }` Nova's menu isn't drawn: resolves false when the host has none,
   * for an editor that draws `paramMenu` itself.
   */
  showParamMenu(key: ParamKey<B>, x: number, y: number, options?: { own?: boolean }): Promise<boolean>;
  /** The items of Nova's own menu for a parameter, for an editor that draws it itself. */
  paramMenu(key: ParamKey<B>): Promise<ParamMenuItem[]>;
  /** Performs a numeric `action` of a `paramMenu` item; resolves false for one the menu
   * doesn't have. */
  performParamMenuAction(key: ParamKey<B>, action: number): Promise<boolean>;
  /**
   * Asks for plugin.toml's `[audio] bus_configs` entry `index`, as
   * `MainContext::request_bus_config` does: the plugin changes its own buses (the host
   * may restart it first). Resolves false for an index out of range. `busConfig` in the
   * store follows once the host has taken it.
   */
  requestBusConfig(index: number): Promise<boolean>;
  /** The factory presets from the generated bindings. */
  readonly presets: readonly PresetDecl[];
  /**
   * Loads a factory preset (all parameters and its data), as a host's preset browser
   * would. The store updates from the plugin's pushes, the current preset included.
   */
  loadPreset(key: string): Promise<void>;
  /** The user's saved presets (`.novapreset` files in the platform preset folder). */
  listUserPresets(): Promise<{ presets: UserPreset[]; folder: string | null }>;
  /** Saves the current state as a user preset: into the preset folder under `name`, or
   * at `path` (from `saveFile`). Resolves to the file written. */
  saveUserPreset(name: string, options?: { category?: string; path?: string }): Promise<string>;
  /** Loads a user preset file (values and plugin data; bypass and editor state stay). */
  loadUserPreset(path: string): Promise<string>;
  /** Deletes a user preset (only files in the preset folder). */
  deleteUserPreset(path: string): Promise<void>;
  /** The whole plugin state, for A/B comparison and copy/paste. */
  exportState(): Promise<unknown>;
  /** Loads exported state as a preset would. */
  importState(state: unknown): Promise<void>;
  /** Switches the keyboard mode, saved with the session; `textFocused` says whether a text
   * field has focus now. Resolves to the mode in force. */
  setKeyboardMode(mode: KeyboardMode, textFocused: boolean): Promise<KeyboardMode>;
  /** Tells the plugin whether a text field (or `data-nova-keys` element) has focus: while
   * one has, every key reaches the page. */
  setTextFocus(focused: boolean): void;
  /** Hands the keyboard to the editor (every key but Space reaches the page) or back to
   * the host's routing. Not saved: the editor starts in its keyboard mode each time. */
  setEditorKeys(on: boolean): Promise<void>;
  /** Claims key chords for the UI until the returned function is called. Claims from
   * several components are combined. */
  claimKeys(chords: readonly string[]): () => void;
  /** The buffer for a declared signal (warns in development for undeclared keys). Reading
   * it doesn't subscribe: use `retainSignal` (or the `useSignal` hook) for that. */
  signal(key: SignalKey<B>): SignalBuffer;
  /** Streams a signal until the returned function is called. Only retained signals (and
   * `ConnectOptions.signals`) are sent, so an editor pays only for what it shows. */
  retainSignal(key: SignalKey<B>): () => void;
  /** Replaces the always-on signal set (`ConnectOptions.signals`). */
  subscribeSignals(keys: readonly SignalKey<B>[]): Promise<void>;
  /** Runs `callback(time, seconds since the last frame)` at animation frames while the
   * editor is visible: while it returns `true`, and after anything new arrives (see
   * {@link Frameloop}). One requestAnimationFrame loop serves every callback. */
  onAnimationFrame(callback: FrameCallback): () => void;
  /** Runs the frame callbacks at the next display frame: for a change the client can't
   * see (a canvas resized, a local animation started). */
  requestFrame(): void;
  /** Calls `listener` whenever the frame loop is woken (see {@link Frameloop}), for a
   * render loop of its own: a React Three Fiber canvas calls `invalidate`. */
  onFrameRequest(listener: () => void): () => void;
  /** Asks the host to resize the editor (logical pixels). */
  requestResize(width: number, height: number): Promise<void>;
  /** Zooms the editor by `scale` on top of the system's (0.5–3):
   * the page is zoomed, the window resized to match, and the choice saved with the
   * session, so the editor reopens zoomed. Read it back as `store.getState().userScale`. */
  setUserScale(scale: number): Promise<void>;
  /** The plugin's signal stream counters, for diagnostics. */
  signalStats(): Promise<SignalStats>;
  /** Disconnects the editor: the plugin's pushes and signals stop reaching it, the frame
   * loop stops, pending requests reject and claimed keys go back to the host. Calling it
   * again does nothing. */
  dispose(): void;
};

/** A user preset file, as `listUserPresets` finds it. */
export type UserPreset = {
  /** The name saved in the file, else the file name without its extension. */
  name: string;
  /** The category it was saved with; empty for none. */
  category: string;
  /** The file's path: what `loadUserPreset` and `deleteUserPreset` take. */
  path: string;
};

/** A binary message's payload: bytes, a buffer, or numbers 0..255. */
export type BytesPayload = Uint8Array | ArrayBuffer | readonly number[];

/** Something the editor can do and undo that isn't a parameter or data edit: a
 * selection, a view change, an edit in the plugin's own model. */
export type UndoableAction = {
  /** Shown by `undoName`/`redoName` ("Undo Move Point"). */
  name?: string;
  /** Does it the first time (`perform`) and again on redo. */
  redo(): void;
  /** Reverses what `redo` did. */
  undo(): void;
};

/** The editor's undo history: parameter gestures, typed values and
 * resets, plugin data changes (`setData`) and the editor's own actions (`perform`). Each
 * edit is one step unless a transaction groups several. */
export type EditHistory = {
  /** Undoes the latest step; false when there is none. */
  undo: () => boolean;
  /** Redoes the step undone last; false when there is none. */
  redo: () => boolean;
  canUndo: () => boolean;
  canRedo: () => boolean;
  /** Forgets every step, and ends an open transaction. */
  clear: () => void;
  /** Called when the stacks change (for buttons). */
  subscribe: (listener: () => void) => () => void;
  /** Starts a transaction: everything until `endTransaction` (or the next
   * `beginTransaction`) undoes and redoes as one step named `name`. An empty
   * transaction adds no step. */
  beginTransaction: (name?: string) => void;
  endTransaction: () => void;
  /** Does `action` now and records it as a step. */
  perform: (action: UndoableAction) => void;
  /** The name of the step `undo` would take, when it has one (for menus). */
  undoName: () => string | undefined;
  /** The name of the step `redo` would take, when it has one. */
  redoName: () => string | undefined;
};

/** What `openFile` and `saveFile` show. */
/** Files dropped on the editor from another app (`onFileDrop`). */
export type FileDrop = {
  /** The files' paths, those with an extension the listener takes. */
  paths: string[];
  /** Where they were dropped, in CSS pixels from the viewport's top-left corner. */
  x: number;
  y: number;
  /** The element they were dropped on. */
  target: Element | null;
};

/** Which dropped files `onFileDrop` takes. */
export type FileDropOptions = {
  /** File extensions without the dot (`["wav", "aif"]`, any case); any file when left out. */
  extensions?: readonly string[];
};

export type FileDialogOptions = {
  title?: string;
  /** File types to offer: `[{ name: "Audio", extensions: ["wav", "aif"] }]`. */
  filters?: { name: string; extensions: string[] }[];
  /** Open dialog: let the user pick several. */
  multiple?: boolean;
  /** Open dialog: pick folders instead of files. */
  directory?: boolean;
  /** Save dialog: the suggested file name. */
  fileName?: string;
  /** The folder the dialog starts in. */
  startDir?: string;
};

/** Options for `connectNova`. */
export type ConnectOptions<B extends GeneratedBindings = GeneratedBindings> = {
  /** Signals to stream whether or not a component retains them (diagnostics, tests).
   * Components retain what they read (`useSignal`); nothing else is sent. */
  signals?: readonly SignalKey<B>[];
  /** A transport in place of the plugin's own (tests, tools). */
  transport?: FrontendTransport;
  /** When frame callbacks run: `"demand"` (default) or `"always"` (see {@link Frameloop}). */
  frameloop?: Frameloop;
  /** Parameter changes while the page is hidden: `"hold"` (default) or `"live"` (see
   * {@link HiddenParams}). */
  hiddenParams?: HiddenParams;
};

/** MIDI controllers mapped to parameters (`[[midi_map]]` and learned ones). */
export type MidiMap = {
  /** Users may teach controllers (`[midi] learn`). */
  learn: boolean;
  /** The parameter waiting for a controller. */
  learning: string | null;
  /** The mapped controllers, each with the parameter it moves. */
  assignments: {
    key: string;
    /** 0..15, or `null` for every channel. */
    channel: number | null;
    /** `"cc74"`, `"pitch-bend"`, `"channel-pressure"`, or a MIDI 2.0 controller,
     * `"registered-0-5"` or `"assignable-1-20"` (bank, then index). */
    controller: string;
  }[];
};
