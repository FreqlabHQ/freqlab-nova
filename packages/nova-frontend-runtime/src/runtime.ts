import { Channel as WebViewBridgeChannel, invoke as webViewBridgeInvoke } from "@novonotes/webview-bridge";

/**
 * A push channel from the plugin to the page.
 *
 * Opaque to page code: it may replace `onmessage` and pass the channel in `invoke`
 * arguments, but not inspect or construct it.
 */
export type RuntimeChannel<T> = {
  onmessage: ((message: T) => void) | undefined;
};

/**
 * How the runtime reaches the plugin: the WebView bridge by default, a fake in tests.
 *
 * A channel serializes correctly only when passed back through the `invoke` of the
 * transport that created it.
 */
export type FrontendTransport = {
  /** Sends a command and its arguments unchanged; `TResponse` is not validated. */
  invoke<TResponse = unknown>(command: string, args?: Record<string, unknown>): Promise<TResponse>;
  /** A channel whose messages go to `onMessage`. */
  createChannel<T = unknown>(onMessage?: (message: T) => void): RuntimeChannel<T>;
};

/** The plugin's answer to a command that returns nothing else. */
export type RuntimeOkResponse = {
  /** True when the command did what it was asked. */
  ok?: boolean;
};

/** Where the page runs, as `getFrontendRuntimeContext()` answers. */
export type FrontendRuntimeContext = {
  /** The operating system, as Rust names it (`macos`, `windows`, `linux`). */
  os?: string;
  /** The format the host loaded the plugin as. */
  pluginFormat?: string;
  /** The host's display name, when the plugin recognised it. */
  hostName?: string;
  /** The host's process name. */
  processName?: string;
  /** The host doesn't show the page's CSS cursors: the plugin sets them natively
   * (`installNativeCursorBridge`). */
  nativeCursorBridge?: boolean;
};

/** The level a page's log line is written at in the plugin's log. */
export type NativeLogLevel = "debug" | "info" | "warn" | "error";

/** Structured data that goes with a log line, as JSON. */
export type NativeLogData = null | string | number | boolean | NativeLogData[] | { [key: string]: NativeLogData };

/** One line for the plugin's log (`writeToLog`). */
export type NativeLogEntry = {
  level: NativeLogLevel;
  message: string;
  /** Written after the message as `data=<json>`. */
  data?: NativeLogData;
};

/** A size for the plugin's window, in CSS pixels. */
export type ResizeRequest = {
  width: number;
  height: number;
  /** The drag the size comes from: the plugin measures it on the desktop where it can. */
  dragId?: number;
};

/** The size the host gave the window, which may differ from the one asked for. */
export type ResizeResponse = RuntimeOkResponse & {
  width?: number;
  height?: number;
};

/** The start of a resize drag: its ID and the window's size as it starts, in CSS pixels. */
export type BeginResizeDragRequest = {
  dragId: number;
  width: number;
  height: number;
};

/** The end of the resize drag with this ID. */
export type EndResizeDragRequest = {
  dragId: number;
};

/** A CSS cursor, as the native cursor the plugin sets for it; `unsupported` for any other. */
export type NativeCursorIntent =
  | "alias"
  | "all-scroll"
  | "arrow"
  | "cell"
  | "col-resize"
  | "context-menu"
  | "copy"
  | "crosshair"
  | "e-resize"
  | "ew-resize"
  | "grab"
  | "grabbing"
  | "help"
  | "move"
  | "n-resize"
  | "ne-resize"
  | "nesw-resize"
  | "no-drop"
  | "none"
  | "not-allowed"
  | "ns-resize"
  | "nw-resize"
  | "nwse-resize"
  | "pointer"
  | "progress"
  | "row-resize"
  | "s-resize"
  | "se-resize"
  | "sw-resize"
  | "text"
  | "vertical-text"
  | "w-resize"
  | "wait"
  | "zoom-in"
  | "zoom-out"
  | "unsupported";

/** The plugin's answer to `applyNativeCursor`. */
export type ApplyNativeCursorResponse = RuntimeOkResponse & {
  /** False where the platform shows the page's own cursors and nothing was set. */
  applied?: boolean;
};

/**
 * The page's connection to its plugin: commands, push channels, and the commands every
 * Nova editor answers.
 *
 * Each method's promise rejects with the plugin's error when the command fails.
 */
export type FrontendRuntime = {
  /** Sends one of the plugin's own commands; `TResponse` is not validated. */
  invoke<TResponse = unknown>(command: string, args?: Record<string, unknown>): Promise<TResponse>;
  /** A push channel whose messages go to `onMessage`; pass it to the plugin in `invoke`. */
  createChannel<T = unknown>(onMessage?: (message: T) => void): RuntimeChannel<T>;
  /** Writes a line to the plugin's log, under the `frontend` target. */
  writeToLog: (entry: NativeLogEntry) => Promise<RuntimeOkResponse>;
  /** Gives keyboard focus back to the host's window, so its shortcuts work again. */
  focusHostWindow: () => Promise<RuntimeOkResponse>;
  /** Where the page runs: the OS, the plugin format and the host. */
  getFrontendRuntimeContext: () => Promise<FrontendRuntimeContext>;
  /**
   * Starts a resize drag the plugin measures on the desktop pointer, from the window's size
   * now; `ok` is false where it can't, and the page's own sizes are used.
   */
  beginGuiResizeDrag: (request: BeginResizeDragRequest) => Promise<RuntimeOkResponse>;
  /** Asks the host to resize the plugin's window; answers the size it gave. */
  requestGuiResize: (request: ResizeRequest) => Promise<ResizeResponse>;
  /** Ends a resize drag started with `beginGuiResizeDrag`. */
  endGuiResizeDrag: (request: EndResizeDragRequest) => Promise<RuntimeOkResponse>;
  /** Sets the native cursor for a CSS one, where the host doesn't show the page's own. */
  applyNativeCursor: (cursorIntent: NativeCursorIntent, reason: string) => Promise<ApplyNativeCursorResponse>;
};

// The only place the frontend stack touches the WebView bridge.
const defaultTransport: FrontendTransport = {
  invoke<TResponse>(command: string, args?: Record<string, unknown>) {
    return webViewBridgeInvoke<TResponse>(command, args);
  },
  createChannel<T>(onMessage?: (message: T) => void) {
    return new WebViewBridgeChannel<T>(onMessage);
  },
};

/**
 * The page's runtime, over the WebView bridge or the `transport` given.
 *
 * Tests pass a transport of their own instead of needing a WebView host.
 */
export function createFrontendRuntime(transport: FrontendTransport = defaultTransport): FrontendRuntime {
  return {
    invoke(command, args) {
      return transport.invoke(command, args);
    },
    createChannel(onMessage) {
      return transport.createChannel(onMessage);
    },
    writeToLog(entry) {
      return transport.invoke<RuntimeOkResponse>("write_to_log", { entry });
    },
    focusHostWindow() {
      return transport.invoke<RuntimeOkResponse>("focus_host_window");
    },
    getFrontendRuntimeContext() {
      return transport.invoke<FrontendRuntimeContext>("get_frontend_runtime_context");
    },
    beginGuiResizeDrag(request) {
      return transport.invoke<RuntimeOkResponse>("begin_gui_resize_drag", {
        request,
      });
    },
    requestGuiResize(request) {
      return transport.invoke<ResizeResponse>("request_gui_resize", {
        request,
      });
    },
    endGuiResizeDrag(request) {
      return transport.invoke<RuntimeOkResponse>("end_gui_resize_drag", {
        request,
      });
    },
    applyNativeCursor(cursorIntent, reason) {
      return transport.invoke<ApplyNativeCursorResponse>("apply_native_cursor", {
        cursorIntent,
        reason,
      });
    },
  };
}
