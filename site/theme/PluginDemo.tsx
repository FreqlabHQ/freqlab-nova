// A live demo: the example's `nova web` build (public/demos/<slug>/) in an iframe. The
// page inside shows its own "Click to start audio" overlay, since browsers start audio
// only from a click in the frame that plays it. Before loading the frame this checks the
// browser can run it (WebAssembly, AudioWorklet, a secure context) and that the demo was
// built, and says what's missing instead of showing a blank box.
import { withBase } from "@rspress/core/runtime";
import { useEffect, useState } from "react";
import "./PluginDemo.css";

export interface PluginDemoProps {
  slug: string;
  name: string;
  /** The editor's default size (plugin.toml [ui] size): the frame is the editor at this
   * aspect ratio, plus the web page's toolbar strip below it. */
  width: number;
  height: number;
  kind: "effect" | "instrument";
}

type State = { kind: "checking" } | { kind: "ready" } | { kind: "missing" } | { kind: "unsupported"; needs: string[] };

const missingFeatures = () => {
  const missing: string[] = [];
  if (typeof WebAssembly !== "object") missing.push("WebAssembly");
  if (typeof AudioWorkletNode !== "function") missing.push("AudioWorklet (Web Audio)");
  if (!window.isSecureContext) missing.push("a secure context (https or localhost)");
  return missing;
};

export function PluginDemo({ slug, name, width, height, kind }: PluginDemoProps) {
  const [state, setState] = useState<State>({ kind: "checking" });
  // index.html explicitly: the dev server doesn't map a public folder to its index.
  const src = withBase(`/demos/${slug}/index.html`);

  useEffect(() => {
    let cancelled = false;
    const check = async (): Promise<State> => {
      const needs = missingFeatures();
      if (needs.length) return { kind: "unsupported", needs };
      const built = await fetch(withBase(`/demos/${slug}/nova-web.json`), { method: "HEAD" }).then(
        (response) => response.ok,
        () => false,
      );
      return { kind: built ? "ready" : "missing" };
    };
    void check().then((next) => {
      if (!cancelled) setState(next);
    });
    return () => {
      cancelled = true;
    };
  }, [slug]);

  return (
    <figure className="nova-demo" data-state={state.kind}>
      <div
        className="nova-demo__frame"
        style={{
          maxWidth: `${width}px`,
          height: `calc(min(100cqw, ${width}px) * ${height / width} + var(--nova-demo-toolbar))`,
        }}
      >
        {state.kind === "ready" ? (
          // No `allow`: the frame is same-origin, so it already has the microphone and MIDI
          // (their default allowlist is 'self'), and Firefox warns about features it doesn't
          // know.
          <iframe src={src} title={`${name}, running in the browser`} loading="lazy" />
        ) : (
          <div className="nova-demo__message" role="status">
            {state.kind === "checking" && <p>Loading the demo…</p>}
            {state.kind === "unsupported" && (
              <>
                <p>
                  <strong>This browser can't run the demo.</strong>
                </p>
                <p>It needs {state.needs.join(", ")}. Current Chrome, Edge, Firefox and Safari have all of these.</p>
              </>
            )}
            {state.kind === "missing" && (
              <>
                <p>
                  <strong>This demo hasn't been built.</strong>
                </p>
                <p>
                  Run <code>pnpm --filter site assets demos</code> in the repository, then reload. It builds each
                  example with <code>nova web</code> into <code>site/public/demos/</code>.
                </p>
              </>
            )}
          </div>
        )}
      </div>
      <figcaption>
        {kind === "instrument" ? (
          <span>
            Click the editor to start audio, then play its keyboard with the mouse, or Tab to it and use the arrow keys
            and Enter. The MIDI button plays from a connected controller (Chrome, Edge, Firefox).
          </span>
        ) : (
          <span>
            Click the editor to start audio. A demo loop plays through the plugin; the menu under the editor switches to
            an audio file of your own, the microphone, or nothing.
          </span>
        )}
        <a href={src} target="_blank" rel="noopener">
          Open in a new tab
        </a>
      </figcaption>
    </figure>
  );
}
