// React hooks for Nova editors. Parameter and signal keys are typed from the plugin's
// generated bindings (they register themselves with `NovaRegister`), so a key that isn't
// in plugin.toml is a compile error.
//
// Re-render discipline: parameter hooks re-render only the component that reads the
// parameter, only when its value or text changes. Signal hooks never re-render: read
// `.data` in a frame callback (`useSignalFrame`, `useAnimationFrame`, R3F `useFrame`).
import {
  type BusConfigState,
  type ClientMode,
  controlPosition,
  type CpuLoad,
  type FileDrop,
  type FrameCallback,
  type NovaClient,
  type HelloResponse,
  matchesChord,
  type NovaState,
  type ParamIndication,
  type ParamSpec,
  type ParamState,
  type PresetDecl,
  type ProcessorFault,
  reportFailure,
  type RegisteredParamArrayKey,
  type RegisteredParamKey,
  type RegisteredSignalKey,
  type SignalBuffer,
  type TrackInfo,
  type UserPreset,
} from "@freqlab/nova-core";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import { useNova } from "./context";
import { useLatest } from "./latest";

/** A parameter's state with its spec, its position along a control's travel and the
 * actions that edit it: what `useParam` returns. */
export type ParamHandle = ParamState & {
  spec: ParamSpec;
  /** Where the value sits along a control's travel, 0..1: `normalized`, reversed for a
   * parameter with `inverted = true` in plugin.toml. Draw controls from this. */
  position: number;
  /** Sets the value from a travel position (the inverse of `position`). */
  setPosition: (position: number) => void;
  /** Start a gesture (pointer down). Every edit should be begin, set..., end. */
  begin: () => void;
  set: (value: number) => void;
  setNormalized: (normalized: number) => void;
  end: () => void;
  /** Parse typed text (one undo step). Rejects on invalid text. */
  setText: (text: string) => Promise<void>;
  reset: () => void;
};

/** What a parameter handle does, without its state: what `useParamRef` returns beside `current`. */
export type ParamActions = Omit<ParamHandle, keyof ParamState | "position">;

function paramActions(client: NovaClient, key: string): ParamActions {
  const spec = client.spec(key);
  return {
    spec,
    begin: () => client.begin(key),
    set: (value: number) => client.set(key, value),
    setNormalized: (normalized: number) => client.setNormalized(key, normalized),
    setPosition: (position: number) => client.setNormalized(key, controlPosition(spec, position)),
    end: () => client.end(key),
    setText: (text: string) => client.setText(key, text),
    reset: () => client.reset(key),
  };
}

function useParamActions(key: string): ParamActions {
  const client = useNova();
  return useMemo(() => paramActions(client, key), [client, key]);
}

/** The state of a declared parameter (the store has one for each from the start); an
 * undeclared key throws, as `client.spec` does. */
function paramState(state: NovaState, key: string): ParamState {
  const found = state.params[key];
  if (!found) throw new Error(`unknown parameter ${key}`);
  return found;
}

function paramHandle(state: ParamState, actions: ParamActions): ParamHandle {
  return { ...state, ...actions, position: controlPosition(actions.spec, state.normalized) };
}

/** @internal Untyped `useParam`, for components that iterate the bindings. */
export function useParamByKey(key: string): ParamHandle {
  const client = useNova();
  const state = useStore(client.store, (s: NovaState) => paramState(s, key));
  const actions = useParamActions(key);
  // Stable while the value is: usable as an effect or memo dependency.
  return useMemo(() => paramHandle(state, actions), [state, actions]);
}

/** A parameter's value, text and normalised position. Re-renders when it changes. */
export function useParam(key: RegisteredParamKey): ParamHandle {
  return useParamByKey(key);
}

/** A parameter's actions, and `current`, which reads the store when asked. */
function paramRef(
  client: NovaClient,
  key: string,
  actions: ParamActions,
): { readonly current: ParamState } & ParamActions {
  return {
    get current() {
      return paramState(client.store.getState(), key);
    },
    ...actions,
  };
}

/** @internal Untyped `useParamRef`. */
export function useParamRefByKey(key: string): { readonly current: ParamState } & ParamActions {
  const client = useNova();
  const actions = useParamActions(key);
  // `current` reads the store when asked, so there is nothing to subscribe to.
  return useMemo(() => paramRef(client, key, actions), [client, key, actions]);
}

/**
 * The same data without re-rendering: `ref.current` always holds the latest value. Use it
 * in `useFrame` or other render loops.
 */
export function useParamRef(key: RegisteredParamKey): { readonly current: ParamState } & ParamActions {
  return useParamRefByKey(key);
}

/**
 * Every parameter of a `count = N` declaration in plugin.toml (`useParamArray("band_gain")`
 * gives `band_gain_1` .. `band_gain_N`), re-rendering when any of them changes. The id is
 * typed once the bindings register `paramArrays` with `NovaRegister`.
 */
export function useParamArray(id: RegisteredParamArrayKey): ParamHandle[] {
  const client = useNova();
  const keys = useMemo(() => client.bindings.paramArrays?.[id] ?? [], [client, id]);
  const states = useStore(
    client.store,
    useShallow((s: NovaState) => keys.map((key) => paramState(s, key))),
  );
  // Apart from the states, so each element's `set`, `begin` and `end` keep their identity
  // while values change (a memoised row re-renders only for its own parameter).
  const actions = useMemo(() => keys.map((key) => paramActions(client, key)), [client, keys]);
  return useMemo(
    () =>
      actions.flatMap((action, index) => {
        const state = states[index];
        return state ? [paramHandle(state, action)] : [];
      }),
    [actions, states],
  );
}

/** The plugin's bypass parameter: `[bypassed, setBypassed]` (one gesture per change). */
export function useBypass(): [boolean, (bypassed: boolean) => void] {
  const client = useNova();
  const key = useMemo(
    () => Object.values(client.bindings.params as Record<string, ParamSpec>).find((spec) => spec.bypass)?.key,
    [client],
  );
  const value = useStore(client.store, (s: NovaState) => (key ? (s.params[key]?.value ?? 0) : 0));
  const set = useCallback(
    (bypassed: boolean) => {
      if (!key) return;
      client.begin(key);
      client.set(key, bypassed ? 1 : 0);
      client.end(key);
    },
    [client, key],
  );
  return [value >= 0.5, set];
}

/** @internal Untyped `useSignal`. */
export function useSignalByKey(key: string): SignalBuffer {
  const client = useNova();
  const buffer = useMemo(() => client.signal(key), [client, key]);
  useEffect(() => client.retainSignal(key), [client, key]);
  return buffer;
}

/**
 * A stable reference to a signal's latest typed buffer, sequence number and arrival time.
 * It never changes identity and never re-renders; read `.data` every frame. The signal
 * streams while at least one component uses it.
 */
export function useSignal(key: RegisteredSignalKey): SignalBuffer {
  return useSignalByKey(key);
}

/**
 * Calls `callback(time, delta)` at animation frames while the editor is visible, for DOM
 * and canvas editors that draw without re-rendering React. One shared loop serves every
 * callback. It sleeps while nothing moves: return `true` while the callback still has
 * motion to show (a meter falling, an easing), and it runs again at the next frame;
 * anything new (a parameter change, a changed signal frame, a message, input,
 * `client.requestFrame()`) runs it too. `callback` may change between renders. `delta`
 * is in seconds (0 on the first frame after the loop slept). An editor that animates all
 * the time sets `frameloop: "always"` (`mountNovaEditor`).
 */
export function useAnimationFrame(callback: FrameCallback): void {
  const client = useNova();
  const latest = useLatest(callback);
  useEffect(() => client.onAnimationFrame((time, delta) => latest.current(time, delta)), [client, latest]);
}

/**
 * Calls `callback(buffer, delta)` on animation frames where `key` has a new frame: the
 * hook for drawing a signal. A frame that repeats the last one's values doesn't wake a
 * sleeping loop (see `useAnimationFrame`).
 */
export function useSignalFrame(
  key: RegisteredSignalKey,
  callback: (buffer: SignalBuffer, delta: number) => void,
): void {
  const buffer = useSignalByKey(key);
  // Sequence 0 is "nothing received yet" (real frames start at 1), so a new signal isn't
  // drawn until its first frame arrives.
  const seen = useRef(0);
  const elapsed = useRef(0);
  useAnimationFrame((_, delta) => {
    elapsed.current += delta;
    if (buffer.sequence === seen.current || buffer.sequence === 0) return;
    seen.current = buffer.sequence;
    callback(buffer, elapsed.current);
    elapsed.current = 0;
  });
}

/** @internal Where a level sits along a meter, 0..1: linear, or -60..0 dBFS with `decibels`. */
export function meterAmount(level: number, decibels: boolean): number {
  const linear = Math.max(0, level);
  if (!decibels) return Math.min(1, linear);
  return Math.min(1, Math.max(0, (20 * Math.log10(linear || 1e-9) + 60) / 60));
}

/** @internal A meter's level and its held peak; see `useSignalEnvelope`. */
export type MeterLevel = {
  /** The level, following the signal with the attack and release times. */
  current: number;
  /** The highest level reached, held for the hold time and then falling at the release rate. */
  peak: number;
  /** Seconds the peak has been held. */
  held: number;
};

/** How a meter follows its signal (`useSignalEnvelope`), in seconds. */
export type MeterBallistics = {
  /** Seconds to rise most of the way to a louder level. Default 0.01. */
  attack?: number;
  /** Seconds to fall most of the way to a quieter level. Default 0.3. */
  release?: number;
  /** Seconds `peak` stays at the highest level before it falls. Default 0.5. */
  hold?: number;
};

/** `from` moved toward `to` for `delta` seconds, as a one-pole filter of time constant `time`. */
function toward(from: number, to: number, time: number, delta: number): number {
  return from + (to - from) * (time > 0 ? 1 - Math.exp(-delta / time) : 1);
}

/** How close (linear) a meter's level must come to where it is heading to land there:
 * -80 dBFS, below what any meter shows. */
const METER_REST = 1e-4;

/**
 * One frame of meter ballistics: moves `level.current` toward `target` (fast attack,
 * slower release, as one-pole time constants) and keeps `level.peak` at the highest level
 * for `hold` seconds before letting it fall. `delta` is the frame time in seconds. A
 * level within `METER_REST` of where it is heading lands there, so a meter comes to rest.
 * Returns whether it still moves: false once the level is on `target` and the peak on
 * the level.
 * @internal
 */
export function stepMeter(
  level: MeterLevel,
  target: number,
  delta: number,
  { attack = 0.01, release = 0.3, hold = 0.5 }: MeterBallistics = {},
): boolean {
  level.current = toward(level.current, target, target > level.current ? attack : release, delta);
  if (Math.abs(level.current - target) < METER_REST) level.current = target;
  if (level.current >= level.peak) {
    level.peak = level.current;
    level.held = 0;
    return level.current !== target;
  }
  level.held += delta;
  if (level.held > hold) {
    level.peak = Math.max(level.current, toward(level.peak, level.current, release, delta));
    if (level.peak - level.current < METER_REST) level.peak = level.current;
  }
  return true;
}

/**
 * A meter's ballistics on a signal: `current` follows the signal's largest value with a
 * fast attack and a slower release, and `peak` holds the highest level for `hold` before
 * it falls (times in seconds). Both are updated every frame without re-rendering: read
 * them in a frame callback. For peak, RMS and similar level signals.
 */
export function useSignalEnvelope(
  key: RegisteredSignalKey,
  ballistics: MeterBallistics = {},
): { readonly current: number; readonly peak: number } {
  const buffer = useSignalByKey(key);
  // One level for the hook's life, moved by the frame callback, never by a render.
  const [level] = useState(newMeterLevel);
  // Asks for frames until the level and the peak have come to rest on the signal.
  useAnimationFrame((_, delta) => {
    let target = 0;
    for (const value of buffer.data) target = Math.max(target, Math.abs(value));
    return stepMeter(level, target, delta, ballistics);
  });
  return level;
}

const newMeterLevel = (): MeterLevel => ({ current: 0, peak: 0, held: 0 });

/**
 * Checks a value read back from a saved session: returns it as `T`, or `undefined` for
 * one this version can't use (the hook then gives its fallback). Pass a function that
 * keeps its identity between renders, and return the value itself when it is usable.
 */
export type SavedValueParser<T> = (saved: unknown) => T | undefined;

/**
 * A `SavedValueParser` that takes only one of `values`, such as the editor's views: make
 * `const asView = oneOf(["main", "params"])` once, outside the component, and pass it to
 * `useEditorState("view", "main", asView)`.
 */
export function oneOf<const T extends string | number | boolean>(values: readonly T[]): SavedValueParser<T> {
  const allowed: readonly unknown[] = values;
  return (saved) => (allowed.includes(saved) ? (saved as T) : undefined);
}

/** `saved` as the hook's value: checked by `parse` when there is one, else trusted. */
function useSavedValue<T>(saved: unknown, fallback: T, parse: SavedValueParser<T> | undefined): T {
  const value = useMemo(() => (parse && saved !== undefined ? parse(saved) : (saved as T | undefined)), [saved, parse]);
  return value ?? fallback;
}

/**
 * One key of the editor's own state, saved with the session, such as the open view. It
 * doesn't mark the session changed: keep what the user would mind losing in plugin data
 * (`useData`). A session saved by another version of the plugin holds whatever that
 * version wrote: give `parse` to check it.
 */
export function useEditorState<T>(key: string, fallback: T, parse?: SavedValueParser<T>): [T, (value: T) => void] {
  const client = useNova();
  const saved = useStore(client.store, (s: NovaState) => s.editorState[key]);
  const set = useCallback((next: T) => client.setEditorState({ [key]: next }), [client, key]);
  return [useSavedValue(saved, fallback, parse), set];
}

/**
 * One key of the plugin data (non-parameter state saved with the session and seen by the
 * DSP). `set(null)` deletes the key. `parse` checks a saved value, as for `useEditorState`.
 */
export function useData<T>(key: string, fallback: T, parse?: SavedValueParser<T>): [T, (value: T | null) => void] {
  const client = useNova();
  const saved = useStore(client.store, (s: NovaState) => s.data[key]);
  const set = useCallback((next: T | null) => client.setData({ [key]: next }), [client, key]);
  return [useSavedValue(saved, fallback, parse), set];
}

/**
 * The factory presets, the one loaded last (by the editor or the host; saved with the
 * session), and a loader. `current` is a factory preset's key, or a user preset's name
 * when a user preset was loaded or saved last. Editing a parameter afterwards doesn't
 * clear `current`: show it as "modified" if needed.
 */
export function usePresets(): {
  presets: readonly PresetDecl[];
  current: string | undefined;
  load: (key: string) => Promise<void>;
} {
  const client = useNova();
  const current = useStore(
    client.store,
    (s: NovaState) => (s.editorState.nova as { preset?: string } | undefined)?.preset,
  );
  // One object while the current preset stays the same, so it can be an effect dependency.
  return useMemo(
    () => ({ presets: client.presets, current, load: (key: string) => client.loadPreset(key) }),
    [client, current],
  );
}

/**
 * Calls `handler` for each message the DSP sends with `Block::send_to_editor` under
 * `name` (tag `message_tag(name)` in Rust). The latest `handler` is used.
 */
export function useMessage(name: string, handler: (values: number[]) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  useEffect(() => client.onMessage(name, (values) => latest.current(values)), [client, name, latest]);
}

/**
 * Calls `handler` with each binary message the DSP sends with `Block::send_bytes_to_editor`
 * under `name` (a scope buffer, a table): the bytes are the handler's to keep. The latest
 * `handler` is used. Ask the DSP for something with `useNova().request(name, bytes)`.
 */
export function useBytes(name: string, handler: (bytes: Uint8Array) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  useEffect(() => client.onBytes(name, (bytes) => latest.current(bytes)), [client, name, latest]);
}

/**
 * Calls `handler` with each `name` event the plugin's main-thread side emits
 * (`MainContext::emit` in Rust): a result a `useNova().callMain(name, args)` call couldn't
 * give at once, such as a licence check. The latest `handler` is used.
 */
export function useEvent<T = unknown>(name: string, handler: (value: T) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  useEffect(() => client.onEvent<T>(name, (value) => latest.current(value)), [client, name, latest]);
}

/**
 * Calls `handler` with each drop of files from another app while the component is mounted
 * (`useNova().onFileDrop`): their paths, where they landed and the element under them. Only
 * files with the `extensions` given (any file without). The latest `handler` is used.
 */
export function useFileDrop(handler: (drop: FileDrop) => void, extensions?: readonly string[]): void {
  const client = useNova();
  const latest = useLatest(handler);
  // By value: callers write the list inline.
  const key = extensions?.join("\n");
  useEffect(
    () => client.onFileDrop((drop) => latest.current(drop), { extensions: key?.split("\n").filter(Boolean) }),
    [client, latest, key],
  );
}

const NO_LOAD: CpuLoad = { load: 0, overruns: 0, active: false };

/**
 * The plugin's processing load (0..1 of real time, smoothed) and overrun count, polled
 * every `intervalMs` (default 500) while the component is mounted and the editor visible.
 * Re-renders only when a value changes. The web build and the preview report
 * `{ load: 0, overruns: 0, active: false }`.
 */
export function useCpuLoad(intervalMs = 500): CpuLoad {
  const client = useNova();
  const visible = useStore(client.store, (state) => state.visible);
  const [load, setLoad] = useState<CpuLoad>(NO_LOAD);
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    // A failed poll keeps the last reading and the next interval tries again; a run of
    // failures is reported once.
    let failing = false;
    const poll = () => {
      client.cpuLoad().then(
        (next) => {
          failing = false;
          if (cancelled) return;
          setLoad((current) =>
            current.load === next.load && current.overruns === next.overruns && current.active === next.active
              ? current
              : next,
          );
        },
        (error: unknown) => {
          if (!failing) reportFailure("nova.cpuLoad.get", error);
          failing = true;
        },
      );
    };
    poll();
    const timer = setInterval(poll, Math.max(50, intervalMs));
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [client, intervalMs, visible]);
  return load;
}

/** Calls `handler` with each MIDI 1.0 message (`[status, data1, data2]`) the DSP gets
 * from the host, while the component is mounted: MIDI-learn, activity lights. */
export function useMidiInput(handler: (message: [number, number, number]) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  useEffect(() => client.onMidi((message) => latest.current(message)), [client, latest]);
}

/** Calls `handler` with each SysEx message (F0 … F7) the DSP gets from the host, while
 * the component is mounted: device dumps, identity replies. */
export function useSysexInput(handler: (bytes: number[]) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  useEffect(() => client.onSysex((bytes) => latest.current(bytes)), [client, latest]);
}

/**
 * The processor's fault: `fault` is null while it runs, and set once it stopped after an
 * internal error (the plugin is muted until the host restarts it). `reload` asks for that
 * restart; `fault` clears when the new processor runs. `FaultBanner` is built on this.
 */
export function useFault(): { fault: ProcessorFault | null; reload: () => Promise<boolean> } {
  const client = useNova();
  const fault = useStore(client.store, (s: NovaState) => s.fault);
  return useMemo(() => ({ fault, reload: () => client.reload() }), [fault, client]);
}

/**
 * plugin.toml's `[audio] bus_configs`: the set in use, every set's name, and `request` to ask
 * for another (the plugin changes its own buses, as `MainContext::request_bus_config` does;
 * the host may restart it first). `index` follows once the host has taken it.
 */
export function useBusConfig(): BusConfigState & { request: (index: number) => Promise<boolean> } {
  const client = useNova();
  const busConfig = useStore(client.store, (s: NovaState) => s.busConfig);
  return useMemo(
    () => ({ ...busConfig, request: (index: number) => client.requestBusConfig(index) }),
    [busConfig, client],
  );
}

/** The host's track (name, colour), or null when the host doesn't say. */
export function useTrack(): TrackInfo | null {
  const client = useNova();
  return useStore(client.store, (s: NovaState) => s.track);
}

/**
 * What the host shows for a parameter (a mapped controller, its automation state), or
 * null: draw a ring in `mappingColor` around a mapped knob, say. CLAP hosts that support
 * param-indication only (Bitwig).
 */
export function useParamIndication(key: RegisteredParamKey): ParamIndication | null {
  const client = useNova();
  return useStore(client.store, (s: NovaState) => s.indications[key] ?? null);
}

/**
 * The value a parameter sounds at while the host modulates it (CLAP modulation), or null
 * when it isn't modulated: draw a modulation arc from the knob's value to it.
 */
export function useParamModulation(key: RegisteredParamKey): number | null {
  const client = useNova();
  return useStore(client.store, (s: NovaState) => s.modulation[key] ?? null);
}

/** False while the host has the editor hidden. */
export function useEditorVisible(): boolean {
  const client = useNova();
  return useStore(client.store, (s: NovaState) => s.visible);
}

/**
 * Whether the editor has connected to its plugin: `ready` once parameters and state have
 * arrived, `error` with the reason if the connection failed. `usePluginInfo` gives both
 * together with what the plugin and its host are.
 */
export function useNovaReady(): { ready: boolean; error: string | undefined } {
  const client = useNova();
  return useStore(
    client.store,
    useShallow((s: NovaState) => ({ ready: s.ready, error: s.error })),
  );
}

/** What `usePluginInfo` returns. */
export type PluginInfoState = {
  /** From the plugin (name, vendor, version, kind); undefined until connected. */
  plugin: HelloResponse["plugin"] | undefined;
  /** Host, OS and format the editor runs in. */
  runtime: HelloResponse["runtime"] | undefined;
  /** True inside a plugin; false in the browser mode. */
  isNative: boolean;
  /** What the editor is connected to: the plugin, the web build's DSP, a replay or nothing. */
  mode: ClientMode;
  /** Whether parameters and state have arrived from the plugin. */
  ready: boolean;
  /** Why the connection failed; undefined unless it did. */
  error: string | undefined;
};

/** What the editor runs in, without reaching into the store. */
export function usePluginInfo(): PluginInfoState {
  const client = useNova();
  const state = useStore(
    client.store,
    useShallow((s: NovaState) => ({ plugin: s.plugin, runtime: s.runtime, ready: s.ready, error: s.error })),
  );
  return useMemo(() => ({ ...state, isNative: client.isNative, mode: client.mode }), [state, client]);
}

/** What the editor runs on when it isn't in a plugin, as a top bar says it. */
const MODE_LABELS: Record<Exclude<ClientMode, "plugin">, string> = {
  web: "web · live DSP",
  replay: "browser mode · demo replay",
  preview: "browser mode",
};

/**
 * A short label for the top bar: the plugin's version ("v1.2.0") inside a plugin, and what
 * stands in for the plugin elsewhere ("browser mode", "browser mode · demo replay",
 * "web · live DSP").
 */
export function useVersionLabel(): string {
  const { plugin, mode } = usePluginInfo();
  return mode === "plugin" ? `v${plugin?.version ?? ""}` : MODE_LABELS[mode];
}

/**
 * The editor's size in CSS pixels, and a way to ask the host for another (the host may
 * refuse or adjust it to the plugin.toml limits and aspect ratio).
 */
export function useEditorSize(): [{ width: number; height: number }, (width: number, height: number) => Promise<void>] {
  const client = useNova();
  const width = useSyncExternalStore(subscribeToResize, readWidth, noSize);
  const height = useSyncExternalStore(subscribeToResize, readHeight, noSize);
  const size = useMemo(() => ({ width, height }), [width, height]);
  const request = useCallback((width: number, height: number) => client.requestResize(width, height), [client]);
  return [size, request];
}

function subscribeToResize(onChange: () => void): () => void {
  window.addEventListener("resize", onChange);
  return () => window.removeEventListener("resize", onChange);
}
const readWidth = () => window.innerWidth;
const readHeight = () => window.innerHeight;
const noSize = () => 0;

/**
 * Claims key chords for the UI, such as `["Space", "Mod+Z"]`. Matching key presses call
 * `handler` and don't go to the host. Claims from several components are combined. In
 * host mode (the default) the native layer keeps claimed chords in the page and sends
 * every other key to the host; in editor mode, claiming Space keeps it in the page.
 * Keys arrive once the editor has keyboard focus (after a click on it); in js mode focus
 * returns to the host after each gesture, so only an element that keeps focus gets them.
 * To keep every key while an element has focus (a custom text or code editor), mark it
 * `data-nova-keys` instead.
 */
export function useKeyCapture(chords: readonly string[], handler: (event: KeyboardEvent) => void): void {
  const client = useNova();
  const latest = useLatest(handler);
  const signature = chords.join("|");
  useEffect(() => {
    // No chords: nothing to claim from the host, and no key to listen for.
    if (!signature) return;
    const list = signature.split("|");
    const release = client.claimKeys(list);
    const onKeyDown = (event: KeyboardEvent) => {
      if (list.some((chord) => matchesChord(event, chord))) {
        // preventDefault also tells the frontend runtime's routing not to send the key back
        // to the host.
        event.preventDefault();
        latest.current(event);
      }
    };
    // Capture phase, so this runs before the frontend runtime's document listener that
    // returns a stray Space to the host.
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      release();
    };
  }, [client, signature, latest]);
}

/** What `useUserPresets` returns. */
export type UserPresetsState = {
  /** Saved presets, by name. Empty until the first list arrives. */
  presets: UserPreset[];
  /** The folder they're in (`null` when the platform has none). */
  folder: string | null;
  /** Saves the current sound under `name` (into the folder) and refreshes the list. */
  save: (name: string, options?: { category?: string; path?: string }) => Promise<string>;
  /** Loads the preset at `path` (values and plugin data; bypass and editor state stay). */
  load: (path: string) => Promise<void>;
  /** Deletes the preset at `path` (only files in the folder) and refreshes the list. */
  remove: (path: string) => Promise<void>;
  /** Reads the list again; rejects when the folder can't be read. */
  refresh: () => Promise<void>;
};

/**
 * The user's own presets, for an in-editor preset browser: list, save, load, delete.
 * Files are `.novapreset` in the platform preset folder, which CLAP hosts index too.
 */
export function useUserPresets(): UserPresetsState {
  const client = useNova();
  const [list, setList] = useState<{ presets: UserPreset[]; folder: string | null }>({ presets: [], folder: null });
  const actions = useMemo(() => {
    const refresh = async () => setList(await client.listUserPresets());
    return {
      refresh,
      save: async (name: string, options?: { category?: string; path?: string }) => {
        const path = await client.saveUserPreset(name, options);
        await refresh();
        return path;
      },
      load: async (path: string) => {
        await client.loadUserPreset(path);
      },
      remove: async (path: string) => {
        await client.deleteUserPreset(path);
        await refresh();
      },
    };
  }, [client]);
  useEffect(() => {
    // The list stays empty when the folder can't be read; `refresh()` rejects for callers
    // that want to show the error.
    actions.refresh().catch((error: unknown) => reportFailure("listing the user presets", error));
  }, [actions]);
  return useMemo(() => ({ ...list, ...actions }), [list, actions]);
}

/** One of `useABCompare`'s two slots. */
export type AbSlot = "A" | "B";

/** The two A/B states, the slot the plugin's sound belongs to, and whether a switch is
 * under way. Plain fields, not render state: a press during a switch's round trip must
 * see them as they are, not as last rendered. */
function createAbSlots(): {
  select: (client: NovaClient, next: AbSlot) => Promise<boolean>;
  copy: (client: NovaClient) => Promise<void>;
} {
  const states: { A?: unknown; B?: unknown } = {};
  let active: AbSlot = "A";
  let switching = false;
  return {
    /** Switches to `next`, answering whether it did. */
    async select(client, next) {
      // One switch at a time: a second one would save the sound being loaded over the
      // slot being left.
      if (next === active || switching) return false;
      switching = true;
      try {
        const current = await client.exportState();
        states[active] = current;
        const target = states[next] ?? current;
        states[next] = target;
        await client.importState(target);
        active = next;
        return true;
      } finally {
        switching = false;
      }
    },
    async copy(client) {
      states[active === "A" ? "B" : "A"] = await client.exportState();
    },
  };
}

/**
 * A/B comparison: two slots holding whole plugin states. `select("B")` keeps the
 * current sound in A and loads B (the current sound too, the first time); `copy()` puts
 * the current sound in the other slot. Lives with the editor, not the session.
 */
export function useABCompare(): {
  slot: AbSlot;
  select: (slot: AbSlot) => Promise<void>;
  copy: () => Promise<void>;
} {
  const client = useNova();
  const [slot, setSlot] = useState<AbSlot>("A");
  const [slots] = useState(createAbSlots);
  const select = useCallback(
    async (next: AbSlot) => {
      if (await slots.select(client, next)) setSlot(next);
    },
    [client, slots],
  );
  const copy = useCallback(() => slots.copy(client), [client, slots]);
  return { slot, select, copy };
}

const UNDO_CHORDS: readonly string[] = ["Mod+Z", "Mod+Shift+Z"];
const NO_CHORDS: readonly string[] = [];

/**
 * Editor undo and redo (`client.history`): each drag, typed value, reset, plugin data
 * change or performed action is one step.
 * Pass `keys: true` to also claim Mod+Z and Mod+Shift+Z while the editor has focus.
 */
export function useUndo({ keys = false }: { keys?: boolean } = {}): {
  canUndo: boolean;
  canRedo: boolean;
  undo: () => boolean;
  redo: () => boolean;
} {
  const history = useNova().history;
  const canUndo = useSyncExternalStore(history.subscribe, history.canUndo);
  const canRedo = useSyncExternalStore(history.subscribe, history.canRedo);
  useKeyCapture(keys ? UNDO_CHORDS : NO_CHORDS, (event) => {
    if (event.shiftKey) history.redo();
    else history.undo();
  });
  return { canUndo, canRedo, undo: history.undo, redo: history.redo };
}

/**
 * Calls `listener(state, previous)` when a parameter changes, without re-rendering: the
 * hook for driving tweens (GSAP, motion) or imperative updates from parameter changes.
 * Runs once on mount with the current value (`previous` undefined) unless
 * `{ immediate: false }`.
 */
export function useParamListener(
  key: RegisteredParamKey,
  listener: (state: ParamState, previous: ParamState | undefined) => void,
  { immediate = true }: { immediate?: boolean } = {},
): void {
  const client = useNova();
  const latest = useLatest(listener);
  useEffect(() => {
    let previous = client.store.getState().params[key];
    if (immediate && previous) latest.current(previous, undefined);
    return client.store.subscribe((state) => {
      const next = state.params[key];
      if (next && next !== previous) {
        const before = previous;
        previous = next;
        latest.current(next, before);
      }
    });
  }, [client, key, immediate, latest]);
}
