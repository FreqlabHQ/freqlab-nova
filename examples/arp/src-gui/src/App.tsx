// Mode and rate, gate/octaves/tempo knobs, a step pattern saved as plugin data, and a
// keyboard lit by the notes coming in.
import {
  Choice,
  Glyph,
  Knob,
  ParamPanel,
  PianoKeyboard,
  oneOf,
  useData,
  useEditorState,
  useParam,
  usePluginInfo,
  useVersionLabel,
} from "@freqlab/nova-react";

import { params } from "./nova.generated";

const PATTERN_MODE = params.mode.choices.indexOf("Pattern");
/** The DSP's `MAX_STEPS`: longer patterns are cut there. */
const MAX_STEPS = 32;
const DEFAULT_PATTERN: (number | null)[] = [0, 7, 12, 7];
const OFFSETS = [24, 19, 17, 12, 7, 5, 4, 3, 0, null] as const;

/** Steps of semitone offsets from the lowest held note; empty = rest. Saved as plugin data. */
function PatternEditor() {
  const [pattern, setPattern] = useData<(number | null)[]>("pattern", DEFAULT_PATTERN);
  const setStep = (step: number, value: number | null) => {
    const next = [...pattern];
    next[step] = value;
    setPattern(next);
  };
  const resize = (length: number) => {
    const next = Array.from({ length }, (_, step) => pattern[step] ?? null);
    setPattern(next);
  };
  return (
    <div className="arp-pattern" data-testid="pattern">
      <div className="arp-grid" style={{ gridTemplateColumns: `repeat(${pattern.length}, 1fr)` }}>
        {OFFSETS.map((offset) =>
          pattern.map((value, step) => (
            <button
              key={`${offset}-${step}`}
              type="button"
              className="arp-cell"
              aria-label={`Step ${step + 1}: ${offset === null ? "rest" : `+${offset}`}`}
              aria-pressed={value === offset}
              data-rest={offset === null ? "" : undefined}
              onClick={() => setStep(step, offset)}
            />
          )),
        )}
      </div>
      <div className="arp-length">
        <button
          type="button"
          className="nova-button"
          onClick={() => resize(Math.max(1, pattern.length - 1))}
          aria-label="Fewer steps"
        >
          −
        </button>
        <span className="nova-meta">{pattern.length} steps</span>
        <button
          type="button"
          className="nova-button"
          onClick={() => resize(Math.min(MAX_STEPS, pattern.length + 1))}
          aria-label="More steps"
        >
          +
        </button>
      </div>
    </div>
  );
}

const asView = oneOf(["arp", "params"]);

export function App() {
  const { plugin, ready } = usePluginInfo();
  const version = useVersionLabel();
  const mode = useParam("mode");
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState("view", "arp", asView);
  return (
    <div className="nova-editor" data-ready={ready ? "true" : "false"}>
      <header className="nova-topbar">
        <Glyph />
        <span className="nova-product">{plugin?.name ?? "Nova Arp"}</span>
        <span className="nova-meta brand-version">{version}</span>
        <span className="nova-spacer" />
        <Choice param="mode" label="Mode" />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "arp"} onClick={() => setView("arp")}>
            Arp
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      {view === "arp" ? (
        <div className="nova-scope arp-scope">
          {Math.round(mode.value) === PATTERN_MODE ? <PatternEditor /> : <div className="arp-hint">Hold a chord</div>}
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
      <footer className="nova-controls arp-controls">
        <Choice param="rate" label="Rate" />
        <Knob param="gate" label="Gate" />
        <Knob param="octaves" label="Octaves" />
        <Knob param="tempo" label="Tempo" />
      </footer>
    </div>
  );
}
