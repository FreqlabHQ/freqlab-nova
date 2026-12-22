import { Channel as WebViewBridgeChannel, invoke as webViewBridgeInvoke } from "@novonotes/webview-bridge";

type RuntimeInvokeArgs = Record<string, unknown>;

type RuntimeChannelMessageHandler<T> = (message: T) => void;

// Opaque to frontend code: it may replace the receiver and pass the handle through invoke
// arguments, but not inspect or construct it.
export type RuntimeChannel<T> = {
  onmessage: RuntimeChannelMessageHandler<T> | undefined;
};

// A channel serializes correctly only when passed back through the `invoke` of the
// transport that created it.
export type FrontendTransport = {
  // Forwards commands unchanged; `TResponse` is not validated.
  invoke<TResponse = unknown>(command: string, args?: RuntimeInvokeArgs): Promise<TResponse>;
  createChannel<T = unknown>(onMessage?: RuntimeChannelMessageHandler<T>): RuntimeChannel<T>;
};

export type RuntimeOkResponse = {
  ok?: boolean;
};

export type FrontendRuntimeContext = {
  os?: string;
  pluginFormat?: string;
  hostName?: string;
  processName?: string;
  /** The host doesn't show the page's CSS cursors: the plugin sets them natively
   * (`installNativeCursorBridge`). */
  nativeCursorBridge?: boolean;
};

export type NativeLogLevel = "debug" | "info" | "warn" | "error";

export type NativeLogData = null | string | number | boolean | NativeLogData[] | { [key: string]: NativeLogData };

export type NativeLogEntry = {
  level: NativeLogLevel;
  message: string;
  data?: NativeLogData;
};

export type ResizeRequest = {
  width: number;
  height: number;
  dragId?: number;
};

export type ResizeResponse = RuntimeOkResponse & {
  width?: number;
  height?: number;
};

export type BeginResizeDragRequest = {
  dragId: number;
  width: number;
  height: number;
};

export type EndResizeDragRequest = {
  dragId: number;
};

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

export type ApplyNativeCursorResponse = RuntimeOkResponse & {
  applied?: boolean;
};

export type FrontendRuntime = {
  invoke<TResponse = unknown>(command: string, args?: RuntimeInvokeArgs): Promise<TResponse>;
  createChannel<T = unknown>(onMessage?: RuntimeChannelMessageHandler<T>): RuntimeChannel<T>;
  writeToLog: (entry: NativeLogEntry) => Promise<RuntimeOkResponse>;
  focusHostWindow: () => Promise<RuntimeOkResponse>;
  getFrontendRuntimeContext: () => Promise<FrontendRuntimeContext>;
  beginGuiResizeDrag: (request: BeginResizeDragRequest) => Promise<RuntimeOkResponse>;
  requestGuiResize: (request: ResizeRequest) => Promise<ResizeResponse>;
  endGuiResizeDrag: (request: EndResizeDragRequest) => Promise<RuntimeOkResponse>;
  applyNativeCursor: (cursorIntent: NativeCursorIntent, reason: string) => Promise<ApplyNativeCursorResponse>;
};

// The only place the frontend stack touches the WebView bridge.
const defaultTransport: FrontendTransport = {
  invoke<TResponse>(command: string, args?: RuntimeInvokeArgs) {
    return webViewBridgeInvoke<TResponse>(command, args);
  },
  createChannel<T>(onMessage?: RuntimeChannelMessageHandler<T>) {
    return new WebViewBridgeChannel<T>(onMessage);
  },
};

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
