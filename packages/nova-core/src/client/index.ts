// The Nova client: one per editor page. Talks to the plugin (or the browser mode), keeps
// parameters and editor state in a Zustand vanilla store, and receives signals into typed
// buffers. Audio frames never enter the store.
//
// The browser mode is not imported here, so an editor inside a plugin never loads it.
import { createFrontendRuntime, type FrontendTransport } from "@freqlab/nova-frontend-runtime";
import { createStore } from "zustand/vanilla";

import { reconcile } from "../reconcile";
import { SignalRegistry } from "../signals";
import type { GeneratedBindings, HelloResponse, PushMessage } from "../types";
import { createPluginCalls } from "./calls";
import { createFrameLoop } from "./frames";
import { createHistory } from "./history";
import { createHostServices } from "./host";
import { createKeyboard } from "./keyboard";
import { createFileDrops } from "./file-drop";
import { createMessaging } from "./messages";
import { initialData, listenToPlugin } from "./page-hooks";
import { createParamMenus } from "./param-menu";
import { createParamSync, defaultParamStates } from "./params";
import { createPresets } from "./presets";
import { createSessionState } from "./session";
import { createPageVisibility, createParamHold } from "./page-visibility";
import { createSignalSubscription } from "./signal-subscription";
import type { ClientMode, ConnectOptions, Frameloop, HiddenParams, NovaClient, NovaState } from "./types";
import { applyZoom, createEditorView } from "./view";

export { MAX_PAYLOAD_BYTES } from "../payload";
export type {
  BytesPayload,
  ClientMode,
  ConnectOptions,
  ControlBox,
  EditHistory,
  FileDialogOptions,
  FileDrop,
  FileDropOptions,
  FrameCallback,
  Frameloop,
  HiddenParams,
  MidiMap,
  NovaClient,
  NovaState,
  ParamKey,
  ParamState,
  SignalKey,
  UndoableAction,
  UserPreset,
} from "./types";

/** Whether the page runs inside a plugin's WebView: the plugin's `window.invoke` is there. */
export function isNativeHost(): boolean {
  return typeof window !== "undefined" && typeof (window as { invoke?: unknown }).invoke === "function";
}

/** What a client is connected to. */
export type ClientLink = {
  mode: ClientMode;
  /** Inside a plugin's WebView. */
  native: boolean;
  /** The transport, made once the client's signal registry exists (the browser mode feeds
   * it directly); `close` runs when the client is disposed. Without one, the plugin's. */
  open?: (signals: SignalRegistry) => { transport: FrontendTransport; close?: () => void };
  /** `ConnectOptions.signals`. */
  alwaysOn?: readonly string[];
  /** `ConnectOptions.frameloop`. */
  frameloop?: Frameloop;
  /** `ConnectOptions.hiddenParams`. */
  hiddenParams?: HiddenParams;
};

/**
 * Connects an editor page to its plugin. Inside a plugin's WebView it uses the plugin's
 * transport; elsewhere it needs `options.transport`. For the browser mode (a preview, a
 * replay or the web build's DSP) use `connectBrowser` from "@freqlab/nova-core/browser",
 * as `mountNovaEditor` does.
 */
export function connectNova<B extends GeneratedBindings>(bindings: B, options: ConnectOptions<B> = {}): NovaClient<B> {
  const { transport } = options;
  const native = transport === undefined && isNativeHost();
  if (!native && !transport) {
    throw new Error(
      'connectNova: this page is not inside a plugin. Use connectBrowser from "@freqlab/nova-core/browser" for the browser mode, or pass a transport.',
    );
  }
  return createClient(bindings, {
    mode: "plugin",
    native,
    open: transport ? () => ({ transport }) : undefined,
    alwaysOn: options.signals,
    frameloop: options.frameloop,
    hiddenParams: options.hiddenParams,
  });
}

/** The client over `link`: what `connectNova` and `connectBrowser` return. */
export function createClient<B extends GeneratedBindings>(bindings: B, link: ClientLink): NovaClient<B> {
  const signals = new SignalRegistry();
  const { mode, native } = link;
  const opened = link.open?.(signals);
  const runtime = createFrontendRuntime(opened?.transport);

  const store = createStore<NovaState>(() => ({
    ready: false,
    error: undefined,
    plugin: undefined,
    runtime: undefined,
    params: defaultParamStates(bindings.params),
    editorState: {},
    data: {},
    track: null,
    indications: {},
    modulation: {},
    fault: null,
    busConfig: { index: 0, names: [] },
    userScale: 1,
    keyboardMode: bindings.plugin.ui.keyboard ?? "host",
    controlClicks: false,
    editorKeys: false,
    visible: true,
    encoding: undefined,
  }));

  const calls = createPluginCalls(runtime);
  // Undo replays through the same calls an editor makes; `params` and `session` exist by
  // the time a step is replayed.
  const recorder = createHistory({
    param(key, value) {
      params.begin(key);
      params.set(key, value);
      params.end(key);
    },
    data: (patch) => session.setData(patch),
  });
  const params = createParamSync({ bindings, store, runtime, calls, recorder, native });
  const session = createSessionState(store, calls, recorder);
  const messaging = createMessaging(runtime, calls);
  const fileDrops = createFileDrops(runtime);
  const keyboard = createKeyboard(store, runtime, calls);
  const page = createPageVisibility();
  const subscription = createSignalSubscription({
    bindings,
    signals,
    store,
    runtime,
    calls,
    page,
    alwaysOn: link.alwaysOn ?? [],
  });
  const paramHold = createParamHold({ page, calls, hiddenParams: link.hiddenParams ?? "hold" });
  const frameloop = link.frameloop ?? "demand";
  const frames = createFrameLoop(store, frameloop);
  // New signal values wake the frame loop; a silent signal's repeated frames don't.
  const stopSignalWakes = signals.onChange(() => frames.wake());

  const stopListening = listenToPlugin({
    signals: (encoding, payload) => signals.receive(encoding, payload),
    visibility: (visible) => store.setState({ visible }),
  });

  // A push carries the whole value, freshly parsed. Only what differs from the store gets
  // a new identity, so a selector of one key doesn't see every other key's changes (or the
  // echo of the editor's own write).
  const showPushed = <
    K extends "editorState" | "data" | "track" | "indications" | "modulation" | "fault" | "busConfig",
  >(
    key: K,
    pushed: NovaState[K],
  ) => {
    const shown = store.getState()[key];
    const next = reconcile(shown, pushed);
    if (next !== shown) store.setState({ [key]: next });
  };

  const paramsChannel = runtime.createChannel<PushMessage>((message) => {
    // Anything the plugin pushes may change what a frame callback draws (a message that
    // only lands in a ref changes no store).
    frames.wake();
    switch (message.type) {
      case "params":
        params.applyPush(message.values);
        break;
      case "editor-state":
        showPushed("editorState", message.state);
        break;
      case "data":
        showPushed("data", message.data);
        break;
      case "track":
        showPushed("track", message.track);
        break;
      case "indications":
        showPushed("indications", message.indications);
        break;
      case "modulation":
        showPushed("modulation", message.modulation);
        break;
      case "fault":
        showPushed("fault", message.fault);
        break;
      case "busConfig":
        showPushed("busConfig", message.busConfig);
        break;
      case "messages":
      case "midi":
      case "sysex":
      case "bytes":
      case "events":
        messaging.receive(message);
        break;
      case "fileDrop":
        fileDrops.receive(message);
        break;
      default:
        message satisfies never;
    }
  });

  const showHello = (hello: HelloResponse) => {
    const userScale = hello.userScale ?? 1;
    store.setState({
      plugin: hello.plugin,
      runtime: hello.runtime,
      editorState: hello.editorState ?? {},
      data: hello.data ?? {},
      track: hello.track ?? null,
      indications: hello.indications ?? {},
      modulation: hello.modulation ?? {},
      fault: hello.fault ?? null,
      busConfig: hello.busConfig ?? { index: 0, names: [] },
      keyboardMode: hello.keyboardMode,
      controlClicks: hello.controlClicks ?? false,
      // The plugin forgets a page's editor keys when it says hello.
      editorKeys: false,
      encoding: hello.encoding,
      userScale,
    });
    applyZoom(userScale);
    params.applyPayloads(hello.params);
  };
  // Inside a plugin the page already holds the plugin's hello from when its WebView was
  // built: the first render shows the plugin's values, not the defaults. The hello below
  // still runs, for what changed since and for the plugin's own bookkeeping.
  const initial = native ? initialData() : undefined;
  if (initial) showHello(initial);

  // Set by `dispose`: a connection still being made stops at its next step.
  let disposed = false;
  const ready = (async () => {
    try {
      const hello = await runtime.invoke<HelloResponse>("nova.hello");
      if (disposed) return;
      showHello(hello);
      await runtime.invoke("nova.params.subscribe", { channel: paramsChannel });
      if (disposed) return;
      paramHold.connect();
      await subscription.connect();
      store.setState({ ready: true });
    } catch (error) {
      store.setState({ error: String(error) });
      throw error;
    }
  })();
  // Callers can await `ready`; an unobserved failure is already in the store.
  ready.catch(() => undefined);

  return {
    bindings,
    store,
    signals,
    runtime,
    isNative: native,
    mode,
    frameloop,
    ready,
    history: recorder.history,
    spec: params.spec,
    begin: params.begin,
    set: params.set,
    setNormalized: params.setNormalized,
    end: params.end,
    setText: params.setText,
    reset: params.reset,
    renameParam: params.rename,
    ...createParamMenus({
      runtime,
      params,
      text: (key) => store.getState().params[key]?.text ?? "",
      setTextFocus: keyboard.api.setTextFocus,
    }),
    requestBusConfig: (index) =>
      runtime.invoke<{ ok: boolean }>("nova.busConfig.request", { index }).then((response) => response.ok),
    reportControls: params.reportControls,
    controlClick: params.controlClick,
    learnMidi: params.learnMidi,
    forgetMidi: params.forgetMidi,
    midiMap: params.midiMap,
    ...session,
    ...messaging.api,
    ...fileDrops.api,
    ...createPresets({ bindings, runtime, params }),
    ...keyboard.api,
    ...createEditorView(store, runtime, calls),
    ...createHostServices(runtime),
    signal: subscription.signal,
    retainSignal: subscription.retain,
    subscribeSignals: subscription.setAlwaysOn,
    onAnimationFrame: frames.add,
    requestFrame: frames.wake,
    onFrameRequest: frames.onWake,
    dispose() {
      if (disposed) return;
      disposed = true;
      stopListening();
      // The plugin has no "unsubscribe" for the push channel: it stops being delivered.
      paramsChannel.onmessage = undefined;
      stopSignalWakes();
      frames.dispose();
      keyboard.dispose();
      subscription.dispose();
      paramHold.dispose();
      page.dispose();
      messaging.dispose();
      fileDrops.dispose();
      opened?.close?.();
    },
  };
}
