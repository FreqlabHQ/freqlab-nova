// The default layout with a DOM/canvas editor and no 3D. The scope shows the output
// waveform; the keyboard lights the notes the synth is playing.
import {
  Choice,
  Glyph,
  Knob,
  ParamPanel,
  PianoKeyboard,
  Scope,
  oneOf,
  useCpuLoad,
  useEditorState,
  useMessage,
  useNova,
  usePluginInfo,
  useVersionLabel,
} from "@freqlab/nova-react";
import { useState } from "react";

import type { ParamKey } from "./nova.generated";

const GROUPS: { title: string; knobs: [ParamKey, string][] }[] = [
  {
    title: "Envelope",
    knobs: [
      ["attack", "Attack"],
      ["decay", "Decay"],
      ["sustain", "Sustain"],
      ["release", "Release"],
    ],
  },
  {
    title: "Filter",
    knobs: [
      ["cutoff", "Cutoff"],
      ["resonance", "Reso"],
    ],
  },
  {
    title: "Output",
    knobs: [
      ["voices", "Voices"],
      ["level", "Level"],
    ],
  },
];

/** Active voices, sent by the DSP (`send_to_editor`), the processing load the plugin
 * measures (shown while it is active in a host), and a panic button (`client.sendMessage`). */
function Voices() {
  const client = useNova();
  const [active, setActive] = useState(0);
  const cpu = useCpuLoad();
  useMessage("voices", ([count]) => setActive(count ?? 0));
  return (
    <span className="synth-voices">
      <span className="nova-meta" data-testid="active-voices">
        {active} {active === 1 ? "voice" : "voices"}
      </span>
      {cpu.active ? (
        <span className="nova-meta" data-testid="cpu-load" title={`${cpu.overruns} overruns`}>
          {Math.round(cpu.load * 100)}% CPU
        </span>
      ) : null}
      <button type="button" className="nova-button" onClick={() => client.sendMessage("panic")}>
        Panic
      </button>
    </span>
  );
}

const asView = oneOf(["synth", "params"]);

export function App() {
  const { plugin, ready } = usePluginInfo();
  const version = useVersionLabel();
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState("view", "synth", asView);
  return (
    <div className="nova-editor" data-ready={ready ? "true" : "false"}>
      <header className="nova-topbar">
        <Glyph />
        {/* Near the minimum width the glyph stands in for the name, so the controls fit. */}
        <span className="nova-product nova-hide-narrow">{plugin?.name ?? "Nova Synth"}</span>
        <span className="nova-meta brand-version">{version}</span>
        <span className="nova-spacer" />
        <Voices />
        <Choice param="wave" label="Wave" className="wave" />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "synth"} onClick={() => setView("synth")}>
            Synth
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      {view === "synth" ? (
        <div className="nova-scope synth-scope">
          <Scope
            signal="output.waveform"
            autoGain
            className="synth-wave"
            data-testid="scope"
            aria-label="Output waveform"
          />
          <PianoKeyboard
            first={36}
            last={96}
            signal="notes"
            className="synth-keys"
            data-testid="keys"
            aria-label="Keyboard: playing notes"
          />
        </div>
      ) : (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      {view === "synth" && (
        <footer className="nova-controls synth-controls">
          {GROUPS.map((group) => (
            <section key={group.title} className="synth-group" aria-label={group.title}>
              <div className="nova-label synth-group-title">{group.title}</div>
              <div className="synth-group-knobs">
                {group.knobs.map(([key, label]) => (
                  <Knob key={key} param={key} label={label} />
                ))}
              </div>
            </section>
          ))}
        </footer>
      )}
    </div>
  );
}
