// The standard editor entry point. Outside a plugin it connects to the browser mode
// (./browser-editor), which is loaded only then.
import {
  connectNova,
  isNativeHost,
  reportFailure,
  type Frameloop,
  type GeneratedBindings,
  type HiddenParams,
  type NovaClient,
  type SignalKey,
} from "@freqlab/nova-core";
import { installConsoleLogPipe } from "@freqlab/nova-frontend-runtime";
import { lazy, StrictMode, Suspense, type ComponentType } from "react";
import { createRoot } from "react-dom/client";

import { NovaProvider } from "./context";
import { useFault } from "./hooks";

/** Loaded only once a processor has stopped: no editor pays for it at startup. */
const FaultBanner = lazy(() => import("./FaultBanner").then((module) => ({ default: module.FaultBanner })));

/** `FaultBanner` while the processor is stopped. */
function FaultSlot() {
  const { fault } = useFault();
  return fault ? (
    <Suspense fallback={null}>
      <FaultBanner />
    </Suspense>
  ) : null;
}

/** `mountNovaEditor` options. */
export type MountOptions<B extends GeneratedBindings> = {
  /** The plugin's generated bindings (nova.generated.ts). */
  bindings: B;
  /** The editor's root component, rendered inside a `NovaProvider`. */
  App: ComponentType;
  /** Browser mode: the recording to replay when the URL doesn't name one. Default "demo". */
  defaultRecording?: string;
  /** Element to render into. Default `#root`. */
  root?: HTMLElement;
  /** Release builds: production flag, normally `import.meta.env.PROD`. */
  production: boolean;
  /** Signals to stream even when no component reads them (diagnostics, tests). Components
   * stream what they use through `useSignal` without this. */
  signals?: readonly SignalKey<B>[];
  /** When frame callbacks (and `NovaCanvas` scenes) draw: `"demand"` (default) only while
   * something moves, or `"always"` every display frame, for an editor that animates all the
   * time. See `Frameloop`. */
  frameloop?: Frameloop;
  /** What a page hidden by the system gets of parameter changes: `"hold"` (default) the
   * latest of each when it shows, or `"live"` every change as it happens. See
   * `HiddenParams`. */
  hiddenParams?: HiddenParams;
  /** The chord that hands the keyboard to the editor in host mode (default "Mod+Shift+E"),
   * or `null` for none. */
  editorKeysChord?: string | null;
  /** Whether to print the smoke-test lines to the plugin log: the release build's CSP
   * check, the connection, and each signal's frame count after 5 s. Default true. */
  smokeLog?: boolean;
  /** Whether to show `FaultBanner` over `App` when the processor stops after an internal
   * error. Default true; turn it off to place your own (`useFault`). */
  faultBanner?: boolean;
};

/**
 * Connects, then renders `App`. The page and the connection live as long as the editor:
 * the host destroys the WebView when it closes.
 */
export async function mountNovaEditor<B extends GeneratedBindings>(options: MountOptions<B>): Promise<NovaClient<B>> {
  const { bindings, App, production, smokeLog = true, faultBanner = true } = options;
  const native = isNativeHost();
  let client: NovaClient<B>;
  if (native) {
    client = connectNova(bindings, {
      signals: options.signals,
      frameloop: options.frameloop,
      hiddenParams: options.hiddenParams,
    });
    installConsoleLogPipe(client.runtime.writeToLog);
  } else {
    const { connectBrowserEditor } = await import("./browser-editor");
    client = await connectBrowserEditor(bindings, options);
  }

  document.addEventListener("securitypolicyviolation", (event) => {
    console.warn(`CSP blocked ${event.violatedDirective}: ${event.blockedURI || "inline"}`);
  });
  // Smoke-test lines for the native log: CSP enforcement, then signal delivery.
  if (smokeLog && production && native) {
    let evalBlocked = false;
    try {
      // The probe itself: a release build's Content-Security-Policy must refuse it.
      // eslint-disable-next-line @typescript-eslint/no-implied-eval
      (new Function("return 1") as () => number)();
    } catch {
      evalBlocked = true;
    }
    console.info(`csp check: eval blocked=${evalBlocked}`);
  }
  // A failed connection is already in the store (`useNovaReady().error`); log it too.
  void client.ready.then(
    () => {
      if (!smokeLog) return;
      console.info(
        `nova ready: ${Object.keys(bindings.params).length} params, encoding=${client.store.getState().encoding}`,
      );
      window.setTimeout(() => {
        // The signals the page streams (components retain what they read).
        const counts = client.signals
          .keys()
          .map((key) => `${key}=${client.signals.get(key).framesReceived}`)
          .join(" ");
        console.info(`signal check after 5 s: encoding=${client.store.getState().encoding} ${counts}`);
      }, 5000);
    },
    (error: unknown) => reportFailure("connecting to the plugin", error),
  );

  // Release builds: no browser context menu except in text fields.
  if (production) {
    window.addEventListener(
      "contextmenu",
      (event) => {
        const target = event.target as Element | null;
        if (!target?.closest?.("input, textarea, [contenteditable='true']")) event.preventDefault();
      },
      { capture: true },
    );
  }

  const root = options.root ?? document.getElementById("root");
  if (!root) throw new Error("mountNovaEditor: the page has no #root element; pass `root`");
  createRoot(root).render(
    <StrictMode>
      <NovaProvider client={client} editorKeysChord={options.editorKeysChord}>
        <App />
        {faultBanner && <FaultSlot />}
      </NovaProvider>
    </StrictMode>,
  );
  return client;
}
