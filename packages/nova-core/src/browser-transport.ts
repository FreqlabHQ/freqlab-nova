// Browser mode: the nova.* commands implemented in memory, for designing scenes in a
// browser without a DAW. Signals come from a recording (replay) or a synthetic generator,
// or, with an engine (the web build), from the plugin's own DSP running in the page.
import type { RuntimeChannel, FrontendTransport } from "@freqlab/nova-frontend-runtime";

import { createClient } from "./client";
import type { MidiMapPayload } from "./client/params";
import type { ConnectOptions, NovaClient } from "./client/types";
import { keyReachesPage, type KeyRouting } from "./keys";
import { clampPlain, formatValue, parseText, type ParamSpec } from "./params";
import { playRecording, type Recording } from "./recording";
import { SIGNAL_KIND_CODES, base64ToBuffer, encodeBatch, type EncodableFrame, type SignalKind } from "./signals";
import type { GeneratedBindings, KeyboardMode, ParamMenuItem, PushMessage } from "./types";
import type { BrowserEngine } from "./web";

/** What the browser transport plays: a recording, the plugin's DSP, or synthetic signals. */
export type BrowserModeOptions = {
  /** Replays this recording's signals (and parameter changes) instead of synthetic data. */
  recording?: Recording;
  /** Receives every batch; the client passes its registry here. */
  onBatch: (bytes: ArrayBuffer) => void;
  /** Called when a replay loops, so stale sequence checks can be reset. */
  onLoop?: () => void;
  /** The plugin's DSP running in the page (`createWebEngine`): parameters, notes and
   * messages go to it, and its signals, outputs and messages come back. */
  engine?: BrowserEngine;
  /** Route keys as a plugin in a host does (keyboard mode, claims, editor keys): a key the
   * host would get never reaches the page. `mountNovaEditor` turns it on for browser mode
   * (`?keys=page` turns it off); off by default. */
  hostKeys?: boolean;
};

type Channel = RuntimeChannel<PushMessage>;

/** Options for `connectBrowser`: what to connect to, and the client's own options. */
export type BrowserConnectOptions<B extends GeneratedBindings = GeneratedBindings> = Pick<
  BrowserModeOptions,
  "recording" | "engine" | "hostKeys"
> &
  Pick<ConnectOptions<B>, "signals" | "frameloop" | "hiddenParams">;

/**
 * Connects an editor page to the browser mode instead of a plugin: the plugin's DSP in the
 * page with `engine` (mode "web"), a replayed `recording` ("replay"), or parameters only
 * ("preview").
 */
export function connectBrowser<B extends GeneratedBindings>(
  bindings: B,
  options: BrowserConnectOptions<B> = {},
): NovaClient<B> {
  const { engine, hostKeys } = options;
  // An engine streams its own signals; a recording is only replayed without one.
  const recording = engine ? undefined : options.recording;
  return createClient(bindings, {
    mode: engine ? "web" : recording ? "replay" : "preview",
    native: false,
    alwaysOn: options.signals,
    frameloop: options.frameloop,
    hiddenParams: options.hiddenParams,
    open(signals) {
      const transport = createBrowserTransport(bindings, {
        recording,
        engine,
        hostKeys,
        onBatch: (bytes) => signals.receiveBatch(bytes),
        onLoop: () => signals.reset(),
      });
      return { transport, close: transport.stop };
    },
  });
}

/** A transport for createFrontendRuntime that answers the nova.* commands itself. */
export function createBrowserTransport(
  bindings: GeneratedBindings,
  options: BrowserModeOptions,
): FrontendTransport & { stop: () => void } {
  const specs = Object.values<ParamSpec>(bindings.params);
  const values = new Map<number, number>(specs.map((spec) => [spec.id, spec.default]));
  const byId = new Map<number, ParamSpec>(specs.map((spec) => [spec.id, spec]));
  const byKey = new Map<string, ParamSpec>(specs.map((spec) => [spec.key, spec]));
  let paramsChannel: Channel | undefined;
  let editorState: Record<string, unknown> = {};
  let data: Record<string, unknown> = {};
  let keyboardMode: KeyboardMode = bindings.plugin.ui.keyboard ?? "host";
  const keys: KeyRouting = { mode: keyboardMode, textFocused: false, editorKeys: false, claimed: [] };
  const removeHostKeys = options.hostKeys && typeof window !== "undefined" ? emulateHostKeys(keys) : undefined;
  let stopSignals: (() => void) | undefined;
  let sequence = 0;

  const payload = (spec: ParamSpec) => {
    const value = values.get(spec.id) ?? spec.default;
    return { id: spec.id, key: spec.key, value, text: formatValue(spec, value) };
  };
  // As the plugin does for a hidden page (`nova.params.hold`): the parameters changed
  // meanwhile, each sent once, at its latest value, when it shows.
  let held: Set<number> | undefined;
  const pushParams = (changed: [number, number, string][]) => {
    if (held) for (const [id] of changed) held.add(id);
    else if (changed.length) paramsChannel?.onmessage?.({ type: "params", values: changed });
  };
  const pushed = (spec: ParamSpec): [number, number, string] => {
    const applied = payload(spec);
    return [spec.id, applied.value, applied.text];
  };
  const pushParam = (spec: ParamSpec) => pushParams([pushed(spec)]);
  const engine = options.engine;
  const setValue = (spec: ParamSpec, plain: number) => {
    const value = clampPlain(spec, plain);
    values.set(spec.id, value);
    if (!spec.readonly) engine?.setParam(spec.id, value);
    return payload(spec);
  };
  // Whether the editor asked for the MIDI the DSP receives (`client.onMidi`).
  let midiListening = false;
  engine?.connect({
    batch: options.onBatch,
    output: (id, plain) => {
      const spec = byId.get(id);
      if (!spec) return;
      values.set(id, clampPlain(spec, plain));
      pushParam(spec);
    },
    message: (tag, messageValues) => {
      paramsChannel?.onmessage?.({ type: "messages", messages: [[tag, messageValues]] });
    },
    bytes: (tag, id, bytes) => {
      paramsChannel?.onmessage?.({ type: "bytes", messages: [[tag, id, bytes]] });
    },
    midi: (data) => {
      if (midiListening) paramsChannel?.onmessage?.({ type: "midi", messages: [data] });
    },
    data: (next) => {
      // From the engine's side: shown, not sent back.
      data = { ...next };
      paramsChannel?.onmessage?.({ type: "data", data });
    },
  });
  const specFor = (args: Record<string, unknown>) => {
    const spec = byId.get(Number(args.id));
    if (!spec) throw new Error(`unknown parameter id ${String(args.id)}`);
    return spec;
  };

  let replaying = false;
  const startSignals = (keys: string[]) => {
    // The engine streams every declared signal itself.
    if (engine) return;
    // A recording carries every signal; keep it playing when the subscription changes
    // (views mounting) instead of starting it over.
    if (options.recording && replaying) return;
    stopSignals?.();
    if (options.recording) {
      replaying = true;
      const player = playRecording(options.recording, {
        onBatch: options.onBatch,
        onParam: (key, value) => {
          const spec = byKey.get(key);
          if (!spec) return;
          setValue(spec, value);
          pushParam(spec);
        },
        onLoop: options.onLoop,
      });
      stopSignals = () => {
        replaying = false;
        player.stop();
      };
      return;
    }
    const decls = Object.values(bindings.signals).filter((decl) => keys.includes(decl.key));
    const timer = setInterval(() => {
      sequence += 1;
      const frames = decls.map((decl) => syntheticFrame(decl.kind, decl.id, decl.size, sequence));
      if (frames.length) options.onBatch(encodeBatch(frames));
    }, 16);
    stopSignals = () => clearInterval(timer);
  };

  type BrowserState = { params: Readonly<Record<string, number>>; data: Readonly<Record<string, unknown>> };
  const userPresets = new Map<string, { name: string; category: string; path: string; state: BrowserState }>();
  const snapshot = (): BrowserState => ({
    params: Object.fromEntries(specs.map((spec) => [spec.key, values.get(spec.id) ?? spec.default])),
    data: { ...data },
  });
  // As the plugin loads a preset or a state: every parameter from it or at its default
  // (bypass untouched), and its data. The client hears of both through the pushes.
  const restore = (state: BrowserState) => {
    const changed: [number, number, string][] = [];
    for (const spec of specs) {
      if (spec.bypass) continue;
      const applied = setValue(spec, state.params?.[spec.key] ?? spec.default);
      changed.push([spec.id, applied.value, applied.text]);
    }
    data = { ...(state.data ?? {}) };
    engine?.data(data);
    // A whole state goes out with its values, held or not.
    for (const [id] of changed) held?.delete(id);
    paramsChannel?.onmessage?.({ type: "params", values: changed });
    paramsChannel?.onmessage?.({ type: "data", data });
  };

  // As the plugin does: the preset loaded or saved last (a factory preset's key, a user
  // preset's name) is the current preset, in the editor state under `nova`.
  const setCurrentPreset = (name: string) => {
    const nova = (editorState.nova as Record<string, unknown> | undefined) ?? {};
    editorState = { ...editorState, nova: { ...nova, preset: name } };
    paramsChannel?.onmessage?.({ type: "editor-state", state: editorState });
  };

  // MIDI learn in memory: a parameter can wait for a controller, but none ever arrives, so
  // nothing is assigned.
  let learning: number | null = null;
  const midiMap = (): MidiMapPayload => ({ learn: true, learning, assignments: [] });

  // Nova's own parameter menu, as the plugin builds it with `[midi] learn` on (no host in
  // a browser has a menu of its own), with the plugin's action IDs.
  const LEARN = 0x8000_0001;
  const CANCEL_LEARN = 0x8000_0002;
  const paramMenu = (spec: ParamSpec): ParamMenuItem[] => {
    const entry = (label: string, action: "enterValue" | "reset" | number, enabled = true, checked = false) =>
      ({ type: "entry", label, action, enabled, checked }) as const;
    const waiting = learning === spec.id;
    return [
      entry("Enter Value…", "enterValue"),
      entry("Reset to Default", "reset", (values.get(spec.id) ?? spec.default) !== spec.default),
      { type: "separator" },
      waiting ? entry("Cancel MIDI Learn", CANCEL_LEARN, true, true) : entry("MIDI Learn", LEARN),
    ];
  };

  const commands: Record<string, (args: Record<string, unknown>) => unknown> = {
    "nova.hello": () => ({
      plugin: {
        id: bindings.plugin.id,
        name: bindings.plugin.name,
        vendor: bindings.plugin.vendor,
        version: "browser",
        kind: bindings.plugin.kind,
      },
      params: specs.map(payload),
      editorState,
      data,
      keyboardMode,
      encoding: "browser",
      runtime: {
        os: "browser",
        pluginFormat: engine ? "web" : "browser",
        hostName: engine ? "web" : "browser",
        debug: !engine,
      },
    }),
    "nova.params.get": () => ({ params: specs.map(payload) }),
    "nova.param.begin": () => ({ ok: true }),
    "nova.param.end": () => ({ ok: true }),
    "nova.param.set": (args) => setValue(specFor(args), Number(args.value)),
    "nova.param.setText": (args) => {
      const spec = specFor(args);
      const value = parseText(spec, String(args.text));
      if (value === undefined) throw new Error(`can't read ${String(args.text)} as ${spec.name}`);
      return setValue(spec, value);
    },
    "nova.param.reset": (args) => {
      const spec = specFor(args);
      return setValue(spec, spec.default);
    },
    "nova.param.format": (args) => ({ text: formatValue(specFor(args), Number(args.value)) }),
    "nova.params.subscribe": (args) => {
      paramsChannel = args.channel as Channel;
      return { ok: true };
    },
    "nova.params.hold": (args) => {
      const release = held;
      held = args.hold ? (held ?? new Set()) : undefined;
      if (release && !held) pushParams(specs.filter((spec) => release.has(spec.id)).map(pushed));
      return { ok: true };
    },
    "nova.signals.subscribe": (args) => {
      const keys = (args.signals as string[]) ?? [];
      startSignals(keys);
      return {
        encoding: "browser",
        signals: Object.values(bindings.signals).filter((decl) => keys.includes(decl.key)),
      };
    },
    "nova.signals.unsubscribe": () => {
      stopSignals?.();
      return { ok: true };
    },
    "nova.signals.stats": () => ({
      encoding: "browser",
      stats: { produced: sequence, superseded: 0, sent: sequence, budgetDeferred: 0, meanAnalysisMicros: 0 },
      sendErrors: 0,
    }),
    // A browser has no native dialogs or file paths: dialogs return nothing.
    "nova.dialog.open": () => ({ paths: [] }),
    "nova.dialog.save": () => ({ path: null }),
    // Nor a host: no host parameter menu (Nova's own instead), control clicks, layout or
    // renaming.
    "nova.param.contextMenu": (args) => ({ shown: false, items: paramMenu(specFor(args)) }),
    "nova.param.menu": (args) => ({ items: paramMenu(specFor(args)) }),
    "nova.param.menuAction": (args) => {
      const { id } = specFor(args);
      if (args.action === LEARN) learning = id;
      else if (args.action === CANCEL_LEARN && learning === id) learning = null;
      else return { ok: false };
      return { ok: true };
    },
    // No buses to choose: the one set there is.
    "nova.busConfig.request": (args) => ({ ok: args.index === 0 }),
    "nova.param.controlClick": () => ({ handled: false }),
    "nova.param.layout": () => ({ ok: true }),
    "nova.param.rename": () => ({ ok: true }),
    // Nor the plugin's main-thread side.
    "nova.main.call": () => {
      throw new Error("no main-thread side in the browser preview: run the plugin in a host");
    },
    "nova.midi.learn": (args) => {
      const { id } = specFor(args);
      if (args.on !== false) learning = id;
      else if (learning === id) learning = null;
      return midiMap();
    },
    "nova.midi.forget": (args) => {
      if (learning === specFor(args).id) learning = null;
      return midiMap();
    },
    "nova.midi.map": midiMap,
    // Files can be dropped, but the preview can't read their paths: no drop is delivered.
    "nova.fileDrop.accept": () => ({ ok: true }),
    "nova.dragFiles": () => {
      throw new Error("no dragging files out in the browser preview: run the plugin in a host");
    },
    "nova.revealPath": () => {
      throw new Error("no file manager in the browser preview: run the plugin in a host");
    },
    "nova.openUrl": (args) => {
      const url = String(args.url);
      if (!/^(https?:|mailto:)/i.test(url)) throw new Error("only http(s) and mailto links can be opened");
      window.open(url, "_blank", "noopener");
      return { ok: true };
    },
    "nova.midi.listen": (args) => {
      midiListening = Boolean(args.on);
      return { ok: true };
    },
    // No SysEx path into the web build's DSP: accepted and dropped.
    "nova.midi.sysex": () => ({ ok: true }),
    // MIDI, notes and messages go to the web build's DSP; the plain preview has none, and
    // accepts and drops them.
    "nova.midi.send": (args) => {
      for (const data of (args.messages as number[][]) ?? []) engine?.midi([...data]);
      return { ok: true };
    },
    "nova.notes.send": (args) => {
      engine?.notes((args.notes as Parameters<BrowserEngine["notes"]>[0]) ?? []);
      return { ok: true };
    },
    "nova.message.send": (args) => {
      engine?.message(Number(args.tag), (args.values as number[]) ?? []);
      return { ok: true };
    },
    // Binary messages and requests go to the web build's DSP; the plain preview has none,
    // so a request fails at once instead of timing out.
    "nova.message.sendBytes": (args) => {
      if (!engine?.bytes) throw new Error("no DSP in the browser preview: binary messages need the web build");
      const bytes = new Uint8Array(base64ToBuffer(typeof args.bytes === "string" ? args.bytes : ""));
      engine.bytes(Number(args.tag), Number(args.id ?? 0), bytes);
      return { ok: true };
    },
    // Neither the preview nor the web build measures the processing load.
    "nova.cpuLoad.get": () => ({ load: 0, overruns: 0, active: false }),
    // The browser mode never latches a processor fault, so there is nothing to restart.
    "nova.fault.reload": () => ({ ok: false }),
    // User presets live in memory.
    "nova.presets.user.list": () => ({
      presets: [...userPresets.values()].map(({ name, category, path }) => ({ name, category, path })),
      folder: "browser",
    }),
    "nova.presets.user.save": (args) => {
      const name = String(args.name);
      const path = (args.path as string | null) ?? `browser/${name}.novapreset`;
      userPresets.set(path, {
        name,
        category: typeof args.category === "string" ? args.category : "",
        path,
        state: snapshot(),
      });
      setCurrentPreset(name);
      return { path };
    },
    "nova.presets.user.load": (args) => {
      const preset = userPresets.get(String(args.path));
      if (!preset) throw new Error(`no preset ${String(args.path)}`);
      restore(preset.state);
      setCurrentPreset(preset.name);
      return { name: preset.name };
    },
    "nova.presets.user.delete": (args) => {
      userPresets.delete(String(args.path));
      return { ok: true };
    },
    "nova.state.export": () => ({ state: snapshot() }),
    "nova.state.import": (args) => {
      restore(args.state as BrowserState);
      return { ok: true };
    },
    "nova.presets.load": (args) => {
      const preset = bindings.presets?.find((candidate) => candidate.key === args.key);
      if (!preset) throw new Error(`no preset ${String(args.key)}`);
      restore(preset);
      setCurrentPreset(preset.key);
      return { ok: true };
    },
    "nova.data.set": (args) => {
      const next = { ...data };
      for (const [key, value] of Object.entries((args.patch as Record<string, unknown>) ?? {})) {
        if (value === null) delete next[key];
        else next[key] = value;
      }
      data = next;
      engine?.data(data);
      return { ok: true };
    },
    "nova.editorState.set": (args) => {
      // As the plugin does: the `nova` key is Nova's own, whatever the page sends.
      const { nova } = editorState;
      editorState = { ...((args.state as Record<string, unknown>) ?? {}) };
      if (nova === undefined) delete editorState.nova;
      else editorState.nova = nova;
      return { ok: true };
    },
    "nova.keyboard.mode": (args) => {
      keyboardMode = args.mode as KeyboardMode;
      keys.mode = keyboardMode;
      keys.textFocused = Boolean(args.textFocused);
      return { mode: keyboardMode };
    },
    "nova.keyboard.textFocus": (args) => {
      keys.textFocused = Boolean(args.focused);
      return { mode: keyboardMode };
    },
    "nova.keyboard.capture": (args) => {
      keys.claimed = Array.isArray(args.chords) ? args.chords.map(String) : [];
      return { ok: true };
    },
    "nova.keyboard.editorKeys": (args) => {
      keys.editorKeys = Boolean(args.on);
      return { on: keys.editorKeys };
    },
    // The page zoom is the client's; there is no session to save the scale in.
    "nova.window.setUserScale": () => ({ ok: true }),
    get_plugin_metadata: () => ({
      pluginId: bindings.plugin.id,
      pluginName: bindings.plugin.name,
      companyName: bindings.plugin.vendor,
      version: "browser",
    }),
    get_frontend_runtime_context: () => ({ os: "browser", pluginFormat: "browser" }),
    // Host plumbing (log, focus, cursor, resize) is a no-op in the browser.
    write_to_log: () => ({ ok: true }),
    focus_host_window: () => ({ ok: true }),
    apply_native_cursor: () => ({ ok: true }),
    begin_gui_resize_drag: () => ({ ok: true }),
    end_gui_resize_drag: () => ({ ok: true }),
    request_gui_resize: () => ({ ok: true }),
  };

  return {
    invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
      // A throwing handler rejects, as the plugin's reply would.
      return new Promise<T>((resolve) => {
        const handler = Object.prototype.hasOwnProperty.call(commands, command) ? commands[command] : undefined;
        // An unknown command fails here as it does in a plugin, so a typo or a command the
        // browser mode lacks shows up while designing instead of silently "working".
        if (!handler) throw new Error(`unknown command ${command}`);
        resolve(handler(args ?? {}) as T);
      });
    },
    createChannel<T>(onMessage?: (message: T) => void) {
      return { onmessage: onMessage } as RuntimeChannel<T>;
    },
    stop: () => {
      stopSignals?.();
      engine?.disconnect?.();
      removeHostKeys?.();
    },
  };
}

/**
 * Drops the key presses a host would have taken before the page sees them (window,
 * capture phase: ahead of every page listener), and lets their key-ups follow. Records
 * them in `window.__novaHostKeys` for tests and logs them at debug level.
 */
function emulateHostKeys(routing: KeyRouting): () => void {
  const toPage = new Set<string>();
  const sent: string[] = [];
  (window as { __novaHostKeys?: string[] }).__novaHostKeys = sent;
  const onKeyDown = (event: KeyboardEvent) => {
    if (keyReachesPage(routing, event)) {
      toPage.add(event.code);
      return;
    }
    toPage.delete(event.code);
    event.stopImmediatePropagation();
    event.preventDefault();
    sent.push(event.key);
    console.debug(`browser mode: ${event.key} goes to the host`);
  };
  // A key-up goes where its key-down went, so a routing change mid-press never strands one.
  const onKeyUp = (event: KeyboardEvent) => {
    if (toPage.delete(event.code)) return;
    if (keyReachesPage(routing, event)) return;
    event.stopImmediatePropagation();
    event.preventDefault();
  };
  window.addEventListener("keydown", onKeyDown, true);
  window.addEventListener("keyup", onKeyUp, true);
  return () => {
    window.removeEventListener("keydown", onKeyDown, true);
    window.removeEventListener("keyup", onKeyUp, true);
  };
}

/** Plausible-looking data for each signal kind, so scenes move without audio. */
export function syntheticFrame(kind: SignalKind, id: number, size: number, sequence: number): EncodableFrame {
  const t = sequence / 60;
  const level = 0.35 + 0.25 * Math.sin(t * 2.1) + 0.1 * Math.sin(t * 7.3);
  let data: number[];
  switch (kind) {
    case "peak":
      data = [Math.min(1, level * 1.4)];
      break;
    case "rms":
      data = [level];
      break;
    case "waveform":
      data = Array.from({ length: size * 2 }, (_, i) => {
        const x = Math.floor(i / 2) / size;
        const v = level * Math.sin(x * Math.PI * 12 + t * 8);
        return i % 2 === 0 ? v - 0.05 : v + 0.05;
      });
      break;
    case "notes":
      data = [60 + (Math.floor(t) % 12), 0.8, 0, -1];
      break;
    case "fft":
      data = Array.from({ length: size }, (_, i) => {
        const x = i / size;
        const tilt = 0.75 - 0.45 * x;
        const peak = Math.exp(-((x - 0.42 - 0.1 * Math.sin(t)) ** 2) / 0.002);
        const wobble = 0.08 * Math.sin(i * 0.31 + t * 6);
        return Math.max(0, Math.min(1, (tilt + wobble + 0.3 * peak) * (0.6 + level * 0.6)));
      });
  }
  return {
    id,
    kind: SIGNAL_KIND_CODES[kind],
    sequence,
    sampleRate: 48000,
    samplePosition: sequence * 800,
    data,
  };
}
