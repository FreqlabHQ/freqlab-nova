// The web build's page chrome, in plain DOM so it works with any editor: a "start audio"
// overlay (browsers only start audio from a user gesture) and a toolbar strip below the
// editor for the effect's input (a demo loop, a file, the microphone) and MIDI devices.

import { reportAs, reportFailure } from "./report";
import type { WebEngine } from "./web";

/** `nova-web.json`, written by `nova web` next to the page. */
export type WebConfig = {
  format: "nova-web";
  version: 1;
  /** The plugin's WebAssembly, relative to the page. */
  wasm: string;
  /** A looping audio file effects play by default, relative to the page. */
  input?: string;
  /** Show the toolbar. Default true. */
  toolbar?: boolean;
};

/**
 * Reads the web build's config; undefined when the page isn't a web build. `nova web` marks
 * its page with `<meta name="nova-web" content="nova-web.json">`, so other pages (browser
 * mode, `nova dev`) don't request a file that isn't there.
 */
export async function loadWebConfig(url?: string): Promise<WebConfig | undefined> {
  const marked = typeof document === "undefined" ? null : document.querySelector('meta[name="nova-web"]');
  if (!url && !marked) return undefined;
  url ??= marked?.getAttribute("content") || "./nova-web.json";
  try {
    const response = await fetch(url);
    if (!response.ok) return undefined;
    const config = (await response.json()) as WebConfig;
    return config?.format === "nova-web" && typeof config.wasm === "string" ? config : undefined;
  } catch {
    return undefined;
  }
}

// The toolbar is a strip below the editor rather than a box over it: the body gives up the
// strip's height, so an editor sized to the page (as Nova's are) keeps every control in view.
const STYLE = `
html { --nova-web-bar-height: 34px; }
.nova-web-overlay { position: fixed; inset: 0; z-index: 2147483000; display: flex; align-items: center;
  justify-content: center; background: rgba(8, 10, 14, 0.55); backdrop-filter: blur(3px); cursor: pointer;
  font: 600 15px/1.2 system-ui, sans-serif; color: #fff; }
.nova-web-overlay span { padding: 12px 20px; border-radius: 999px; background: rgba(255, 255, 255, 0.14);
  border: 1px solid rgba(255, 255, 255, 0.3); }
html.nova-web-has-bar body { box-sizing: border-box; padding-bottom: var(--nova-web-bar-height); }
.nova-web-bar { position: fixed; left: 0; right: 0; bottom: 0; z-index: 2147482000; display: flex; gap: 6px;
  align-items: center; justify-content: flex-end; box-sizing: border-box; height: var(--nova-web-bar-height);
  padding: 0 8px; background: #0c0e12; border-top: 1px solid rgba(255, 255, 255, 0.12);
  font: 12px/1 system-ui, sans-serif; color: #e8e8ec; }
.nova-web-bar button, .nova-web-bar select { font: inherit; color: inherit; background: rgba(255, 255, 255, 0.08);
  border: 1px solid rgba(255, 255, 255, 0.16); border-radius: 5px; padding: 4px 7px; cursor: pointer; }
.nova-web-bar button[aria-pressed="true"] { background: rgba(120, 170, 255, 0.35); }
`;

/** Options for `mountWebShell`. */
export type WebShellOptions = {
  /** The web build's config (`loadWebConfig`). */
  config: WebConfig;
  /** Where the overlay and toolbar go. Default `document.body`. */
  parent?: HTMLElement;
};

/** Adds the overlay and toolbar; returns a function that removes them. */
export function mountWebShell(engine: WebEngine, options: WebShellOptions): () => void {
  const parent = options.parent ?? document.body;
  const style = document.createElement("style");
  style.textContent = STYLE;
  document.head.append(style);
  const removers: (() => void)[] = [() => style.remove()];

  const overlay = document.createElement("div");
  overlay.className = "nova-web-overlay";
  overlay.setAttribute("role", "button");
  overlay.tabIndex = 0;
  const label = document.createElement("span");
  label.textContent = "Click to start audio";
  overlay.append(label);
  parent.append(overlay);
  removers.push(() => overlay.remove());
  const defaultInput = options.config.input;
  // Every failure here (audio refused, a file that isn't audio, no microphone, MIDI
  // refused) is logged, never left as an unhandled rejection.
  const start = async () => {
    overlay.remove();
    await engine.start();
    if (engine.kind === "effect" && defaultInput) {
      await engine.setInput({ kind: "url", url: defaultInput }).catch(reportAs(`playing ${defaultInput}`));
    }
  };
  overlay.addEventListener("click", () => void start().catch(reportAs("starting audio")), { once: true });
  overlay.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") void start().catch(reportAs("starting audio"));
  });

  if (options.config.toolbar === false) return () => removers.forEach((remove) => remove());

  const bar = document.createElement("div");
  bar.className = "nova-web-bar";
  bar.setAttribute("aria-label", "Audio input");
  parent.append(bar);
  document.documentElement.classList.add("nova-web-has-bar");
  removers.push(() => {
    bar.remove();
    document.documentElement.classList.remove("nova-web-has-bar");
  });

  if (engine.kind === "effect") {
    const select = document.createElement("select");
    select.title = "What plays through the plugin";
    const choices: [string, string][] = [];
    if (defaultInput) choices.push(["demo", "Demo loop"]);
    choices.push(["none", "No input"], ["file", "Audio file…"], ["microphone", "Microphone"]);
    for (const [value, label] of choices) select.append(new Option(label, value));
    const picker = document.createElement("input");
    picker.type = "file";
    picker.accept = "audio/*";
    picker.hidden = true;
    const playFile = async (file: File) => {
      await engine.start();
      const buffer = await engine.context.decodeAudioData(await file.arrayBuffer());
      await engine.setInput({ kind: "buffer", buffer });
    };
    picker.addEventListener("change", () => {
      const file = picker.files?.[0];
      if (!file) {
        select.value = "none";
        return;
      }
      void playFile(file).catch((error: unknown) => {
        reportFailure(`playing ${file.name}`, error);
        select.value = "none";
      });
    });
    const choose = async (value: string) => {
      await engine.start();
      overlay.remove();
      if (value === "demo" && defaultInput) await engine.setInput({ kind: "url", url: defaultInput });
      else if (value === "microphone") await engine.setInput({ kind: "microphone" });
      else if (value === "file") picker.click();
      else await engine.setInput({ kind: "none" });
    };
    select.addEventListener("change", () => {
      const value = select.value;
      void choose(value).catch((error: unknown) => {
        reportFailure(value === "microphone" ? "opening the microphone" : `switching the input to ${value}`, error);
        select.value = "none";
      });
    });
    bar.append(select, picker);
  }

  if (engine.kind !== "effect" || "requestMIDIAccess" in navigator) {
    const midi = document.createElement("button");
    midi.type = "button";
    midi.textContent = "MIDI";
    midi.title = "Play from connected MIDI devices";
    midi.setAttribute("aria-pressed", "false");
    midi.addEventListener("click", () => {
      void engine.enableMidiInput().then(
        (offered) => {
          midi.setAttribute("aria-pressed", String(offered));
          if (!offered) midi.title = "This browser doesn't offer MIDI devices";
        },
        (error: unknown) => {
          reportFailure("opening MIDI devices", error);
          midi.title = "MIDI devices couldn't be opened (the browser may have refused permission)";
        },
      );
    });
    bar.append(midi);
  }

  return () => removers.forEach((remove) => remove());
}
