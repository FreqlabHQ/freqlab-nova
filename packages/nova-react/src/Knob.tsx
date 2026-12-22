import type { RegisteredParamKey } from "@freqlab/nova-core";

import { useNova } from "./context";
import { paramAria, useParamGestures } from "./drag";
import { useParamByKey } from "./hooks";
import type { WantsKeys } from "./keyboard";
import { useValueEntry } from "./value-entry";

const START = -135;
const SWEEP = 270;

function polar(angle: number, radius: number): [number, number] {
  const radians = ((angle - 90) * Math.PI) / 180;
  return [28 + radius * Math.cos(radians), 28 + radius * Math.sin(radians)];
}

function arc(from: number, to: number, radius: number): string {
  const [x1, y1] = polar(from, radius);
  const [x2, y2] = polar(to, radius);
  const large = to - from > 180 ? 1 : 0;
  return `M ${x1} ${y1} A ${radius} ${radius} 0 ${large} 1 ${x2} ${y2}`;
}

/** A rotary control for one parameter: drag, wheel or arrow keys to change it, double-click
 * to reset, click the value to type one, right-click for the host's parameter menu. In
 * host keyboard mode its arrow keys work while it has keyboard focus (`wantsKeys`). */
export function Knob({
  param: key,
  label: labelProp,
  wantsKeys,
}: {
  param: RegisteredParamKey;
  label?: string;
  wantsKeys?: WantsKeys;
}) {
  const param = useParamByKey(key);
  const label = labelProp ?? param.spec.name;
  // 180 px of drag covers the whole range; Shift is fine control.
  const drag = useParamGestures(key, { wantsKeys });
  const client = useNova();
  const entry = useValueEntry(param);
  const angle = START + param.position * SWEEP;
  const [px, py] = polar(angle, 15);

  return (
    <div className="nova-knob" data-knob={key} data-param={key}>
      <button
        type="button"
        className="nova-knob-dial"
        aria-label={label}
        {...drag}
        {...paramAria(param)}
        onContextMenu={(event) => {
          // The host's own menu for the parameter (automation, MIDI learn), where it has one.
          event.preventDefault();
          void client.showParamMenu(key, event.clientX, event.clientY);
        }}
      >
        <svg viewBox="0 0 56 56" aria-hidden="true">
          <path className="nova-knob-track" d={arc(START, START + SWEEP, 24)} />
          {param.position > 0.002 && <path className="nova-knob-value-arc" d={arc(START, angle, 24)} />}
          <circle className="nova-knob-cap" cx="28" cy="28" r="18" />
          <line className="nova-knob-pointer" x1="28" y1="28" x2={px} y2={py} />
        </svg>
      </button>
      <div className="nova-label" title={label}>
        {label}
      </div>
      {entry.draft === undefined ? (
        <button
          type="button"
          className="nova-value"
          aria-label={`${label}: ${param.text}, type a value`}
          onClick={entry.start}
          title="Click to type a value"
        >
          {param.text}
        </button>
      ) : (
        <input
          className="nova-value-input"
          autoFocus
          onFocus={(event) => event.currentTarget.select()}
          aria-label={`${label} value`}
          value={entry.draft}
          onChange={(event) => entry.change(event.target.value)}
          onKeyDown={entry.onKeyDown}
          onBlur={entry.commit}
        />
      )}
    </div>
  );
}
