// Every parameter as a plain control, generated from the specs: the fast view for when a
// scene is slow or busy.
import type { NovaState, ParamSpec, RegisteredParamKey } from "@freqlab/nova-core";
import type { CSSProperties, KeyboardEvent, ReactNode } from "react";
import { useStore } from "zustand";

import { useNova } from "./context";
import { VALUE_KEYS, useGestureLatch } from "./drag";
import { useParamByKey } from "./hooks";
import { useValueEntry } from "./value-entry";

function ParameterRow({ spec }: { spec: ParamSpec }) {
  const param = useParamByKey(spec.key);
  const gesture = useGestureLatch(param);
  const entry = useValueEntry(param);

  if (spec.readonly) {
    // An output the plugin sets (a meter): shown, not edited.
    return (
      <div className="nova-param-row" data-param={spec.key} data-readonly="">
        <span className="nova-param-name" title={spec.name}>
          {spec.name}
        </span>
        <progress aria-label={spec.name} max={1} value={param.normalized} />
        <output className="nova-param-value">{param.text}</output>
      </div>
    );
  }

  let control: ReactNode;
  if (spec.kind === "bool") {
    control = (
      <input
        type="checkbox"
        aria-label={spec.name}
        checked={param.value >= 0.5}
        onChange={(event) => {
          param.begin();
          param.set(event.target.checked ? 1 : 0);
          param.end();
        }}
      />
    );
  } else if (spec.kind === "choice") {
    control = (
      <select
        aria-label={spec.name}
        value={Math.round(param.value)}
        onChange={(event) => {
          param.begin();
          param.set(Number(event.target.value));
          param.end();
        }}
      >
        {spec.choices.map((choice, index) => (
          <option key={choice} value={index}>
            {choice}
          </option>
        ))}
      </select>
    );
  } else {
    control = (
      <input
        type="range"
        aria-label={spec.name}
        min={0}
        max={1}
        step={spec.kind === "int" ? 1 / Math.max(1, spec.max - spec.min) : 0.001}
        value={param.position}
        // The range runs 0 to 1: say the value as the parameter writes it ("1.80 kHz").
        aria-valuetext={param.text}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          event.currentTarget.setPointerCapture?.(event.pointerId);
          gesture.start();
        }}
        onPointerUp={gesture.finish}
        onPointerCancel={gesture.finish}
        onLostPointerCapture={gesture.finish}
        // A held value key is one gesture; other changes (assistive tech) are one step each.
        onKeyDown={(event: KeyboardEvent<HTMLInputElement>) => {
          if (VALUE_KEYS.has(event.key)) gesture.start();
        }}
        onKeyUp={gesture.finish}
        onBlur={gesture.finish}
        onChange={(event) => {
          const open = gesture.isOpen();
          if (!open) param.begin();
          param.setPosition(Number(event.target.value));
          if (!open) param.end();
        }}
        onDoubleClick={() => param.reset()}
      />
    );
  }

  return (
    <div className="nova-param-row" data-param={spec.key}>
      <span className="nova-param-name" title={spec.name}>
        {spec.name}
      </span>
      {control}
      {entry.draft === undefined ? (
        <button
          type="button"
          className="nova-param-value"
          aria-label={`${spec.name}: ${param.text}, type a value`}
          onClick={entry.start}
          title="Click to type a value"
        >
          {param.text}
        </button>
      ) : (
        <input
          autoFocus
          aria-label={`${spec.name} value`}
          value={entry.draft}
          onChange={(event) => entry.change(event.target.value)}
          onKeyDown={entry.onKeyDown}
          onBlur={entry.commit}
          className="nova-param-input"
        />
      )}
    </div>
  );
}

/** `ParamPanel` props. */
export type ParamPanelProps = {
  /** Parameter keys to show, in order. Defaults to every parameter in the bindings, bypass
   * included, except those marked `hide_in_generic_ui` in plugin.toml; read-only outputs
   * (meters) are shown with their value but can't be edited. */
  keys?: readonly RegisteredParamKey[];
  style?: CSSProperties;
  /** The panel's class, in place of the default `nova-params`. */
  className?: string;
};

/** Each parameter as a plain control. Styled by `@freqlab/nova-theme` through the
 * `nova-params`, `nova-param-row`, `nova-param-name` and `nova-param-value` classes. */
export function ParamPanel({ keys, style, className = "nova-params" }: ParamPanelProps) {
  const client = useNova();
  const ready = useStore(client.store, (s: NovaState) => s.ready);
  const params: Readonly<Record<string, ParamSpec>> = client.bindings.params;
  const specs = keys
    ? keys.flatMap((key) => params[key] ?? [])
    : Object.values(params).filter((spec) => !spec.hideInGenericUi);
  return (
    <div className={className} style={style} role="group" aria-label="Parameters" aria-busy={!ready}>
      {specs.map((spec) => (
        <ParameterRow key={spec.key} spec={spec} />
      ))}
    </div>
  );
}
