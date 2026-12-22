// A control for every editable parameter: tabs for choices, a switch for bools, knobs for
// the rest. Bypass is left to the host, read-only outputs to the Parameters view. Replace
// it with your own layout from @freqlab/nova-react: Knob, Slider, Toggle, Choice,
// NumberField, XYPad, Meter, Scope, PianoKeyboard, PresetBrowser, ABToggle, UndoButtons.
import type { ParamSpec } from "@freqlab/nova-core";
import { Choice, Knob, Toggle } from "@freqlab/nova-react";

import { params, type ParamKey } from "../nova.generated";

// Widened to ParamSpec: the generated bindings are exact types, and a template that
// works for every plugin compares against kinds this one may not have.
const VISIBLE: ParamSpec[] = Object.values(params).filter((spec) => !spec.bypass && !spec.readonly);

export function Controls() {
  return (
    <footer className="nova-controls">
      {VISIBLE.map((spec) => {
        const key = spec.key as ParamKey;
        if (spec.kind === "choice") return <Choice key={key} param={key} />;
        if (spec.kind === "bool") return <Toggle key={key} param={key} />;
        return <Knob key={key} param={key} />;
      })}
    </footer>
  );
}
