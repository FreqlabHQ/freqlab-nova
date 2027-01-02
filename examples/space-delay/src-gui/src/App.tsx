// The Nova default layout: a light frame, the echo space in a dark scope, knobs below.
import {
  Glyph,
  Knob,
  ParamPanel,
  oneOf,
  useEditorState,
  usePluginInfo,
  useSignal,
  useVersionLabel,
} from "@freqlab/nova-react";
import { Suspense, lazy, useEffect, useState } from "react";

import type { ParamKey } from "./nova.generated";

const EchoScene = lazy(() => import("./components/EchoScene"));

const KNOBS: [ParamKey, string][] = [
  ["time", "Time"],
  ["feedback", "Feedback"],
  ["mix", "Mix"],
  ["spread", "Spread"],
  ["damping", "Damping"],
  ["drift", "Drift"],
];

function FrameRate() {
  // useSignal streams the signal while this is mounted.
  const inputPeak = useSignal("input.peak");
  const [rate, setRate] = useState(0);
  useEffect(() => {
    let last = inputPeak.framesReceived;
    const timer = window.setInterval(() => {
      const now = inputPeak.framesReceived;
      setRate(now - last);
      last = now;
    }, 1000);
    return () => window.clearInterval(timer);
  }, [inputPeak]);
  return (
    <span className="nova-meta" data-testid="signal-rate">
      {rate} frames/s
    </span>
  );
}

const asView = oneOf(["space", "params"]);

export function App() {
  const { plugin, ready } = usePluginInfo();
  const version = useVersionLabel();
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState("view", "space", asView);
  return (
    <div className="nova-editor" data-ready={ready ? "true" : "false"}>
      <header className="nova-topbar">
        <Glyph />
        <span className="nova-product">{plugin?.name ?? "Space Delay"}</span>
        <span className="nova-meta brand-version">{version}</span>
        <span className="nova-spacer" />
        <FrameRate />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "space"} onClick={() => setView("space")}>
            Space
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      <div className="nova-scope scene" hidden={view !== "space"}>
        <Suspense fallback={<div className="nova-scope-label">Loading space…</div>}>
          <EchoScene paused={view !== "space"} />
        </Suspense>
      </div>
      {view === "params" && (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      <footer className="nova-controls">
        {KNOBS.map(([key, label]) => (
          <Knob key={key} param={key} label={label} />
        ))}
      </footer>
    </div>
  );
}
