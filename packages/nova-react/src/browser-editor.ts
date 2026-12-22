// The editor's connection when the page isn't inside a plugin. It runs the plugin's DSP
// when the page is a web build (the `nova-web` meta tag `nova web` adds, naming its
// nova-web.json) or a WAM's GUI, else replays a recording from ./recordings/<name>.json
// (?replay=<name>, "none" to skip). `mountNovaEditor` imports this module on demand, so a
// plugin's editor never loads it or the browser code in @freqlab/nova-core/browser.
import type { GeneratedBindings, NovaClient } from "@freqlab/nova-core";
import {
  connectBrowser,
  createWebEngine,
  isWamGui,
  loadWebConfig,
  mountWebShell,
  parseRecording,
  wamGuiEngine,
  type BrowserConnectOptions,
  type BrowserEngine,
  type Recording,
  type WebEngine,
} from "@freqlab/nova-core/browser";

declare global {
  interface Window {
    /** Browser mode only: the client, for tests and the console. */
    __nova?: NovaClient;
    /** Web builds only: the engine running the DSP, for tests and the console. */
    __novaEngine?: WebEngine;
  }
}

/** The `MountOptions` the browser connection uses. */
export type BrowserEditorOptions<B extends GeneratedBindings> = Pick<
  BrowserConnectOptions<B>,
  "signals" | "frameloop" | "hiddenParams"
> & {
  /** The recording to replay when the URL doesn't name one. Default "demo". */
  defaultRecording?: string;
};

async function loadRecording(fallback: string): Promise<Recording | undefined> {
  const name = new URLSearchParams(location.search).get("replay") ?? fallback;
  if (name === "none") return undefined;
  try {
    const response = await fetch(`./recordings/${encodeURIComponent(name)}.json`);
    return response.ok ? parseRecording(await response.json()) : undefined;
  } catch {
    return undefined;
  }
}

export async function connectBrowserEditor<B extends GeneratedBindings>(
  bindings: B,
  options: BrowserEditorOptions<B>,
): Promise<NovaClient<B>> {
  // A WAM's GUI (`?wam` in the WAM's iframe): the DSP runs in the WAM, not in this page.
  const wam = isWamGui();
  const web = wam ? undefined : await loadWebConfig();
  const webEngine = web
    ? await createWebEngine({ bindings, wasm: new URL(web.wasm, location.href) }).catch((error: unknown) => {
        console.error(`nova web: the DSP didn't start (${String(error)}); showing the editor without audio`);
        return undefined;
      })
    : undefined;
  const engine: BrowserEngine | undefined = wam ? wamGuiEngine() : webEngine;
  const recording = engine ? undefined : await loadRecording(options.defaultRecording ?? "demo");
  // Plain browser mode routes keys as a host would (`?keys=page` gives the page every key);
  // a web build or WAM page has no host to send them to.
  const hostKeys = !engine && new URLSearchParams(location.search).get("keys") !== "page";
  const client = connectBrowser(bindings, {
    recording,
    signals: options.signals,
    frameloop: options.frameloop,
    hiddenParams: options.hiddenParams,
    engine,
    hostKeys,
  });
  if (webEngine && web) {
    mountWebShell(webEngine, { config: web });
    window.__novaEngine = webEngine;
  }
  window.__nova = client;
  return client;
}
