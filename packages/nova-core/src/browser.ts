/**
 * An editor page outside a plugin: the browser mode (a preview, or a recording replayed),
 * the web build's engine and shell, and a WAM's GUI.
 *
 * `mountNovaEditor` loads this entry only when the page isn't inside a plugin.
 *
 * @packageDocumentation
 */
export {
  connectBrowser,
  createBrowserTransport,
  syntheticFrame,
  type BrowserConnectOptions,
  type BrowserModeOptions,
} from "./browser-transport";
export { parseRecording, playRecording, type PlayerCallbacks, type Recording } from "./recording";
export {
  createWebEngine,
  decodeWebEvents,
  type BrowserEngine,
  type WebEngine,
  type WebEngineOptions,
  type WebEngineSink,
  type WebInput,
  type WebNote,
} from "./web";
export { isWamGui, wamGuiEngine } from "./wam-gui";
export { loadWebConfig, mountWebShell, type WebConfig, type WebShellOptions } from "./web-shell";
