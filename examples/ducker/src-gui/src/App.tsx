// Knobs, a sidechain-listen toggle and input/output meters.
import { Glyph, Knob, Meter, ParamPanel, Toggle, usePluginInfo, useVersionLabel } from "@freqlab/nova-react";
import { useState } from "react";

import type { ParamKey, SignalKey } from "./nova.generated";

const KNOBS: [ParamKey, string][] = [
  ["threshold", "Threshold"],
  ["ratio", "Ratio"],
  ["attack", "Attack"],
  ["release", "Release"],
];

/** A labelled level meter: the shipped Meter, vertical, with no ballistics (it shows the
 * peak signal as it arrives). */
function LevelMeter({ signal, label }: { signal: SignalKey; label: string }) {
  return (
    <div className="ducker-meter" data-testid={`meter-${signal}`}>
      <Meter signal={signal} orientation="vertical" attack={0} release={0} />
      <div className="nova-label">{label}</div>
    </div>
  );
}

export function App() {
  const { plugin, ready } = usePluginInfo();
  const version = useVersionLabel();
  const [view, setView] = useState<"main" | "params">("main");
  return (
    <div className="nova-editor" data-ready={ready ? "true" : "false"}>
      <header className="nova-topbar">
        <Glyph />
        <span className="nova-product">{plugin?.name ?? "Nova Ducker"}</span>
        <span className="nova-meta brand-version">{version}</span>
        <span className="nova-spacer" />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "main"} onClick={() => setView("main")}>
            Ducker
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      {view === "main" ? (
        <div className="nova-scope ducker-scope">
          <LevelMeter signal="input.peak" label="In" />
          <LevelMeter signal="output.peak" label="Out" />
          <Toggle param="listen" label="Listen to sidechain" />
        </div>
      ) : (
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
