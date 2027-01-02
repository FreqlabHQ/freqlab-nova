import { channelLabels } from "@freqlab/nova-core";
import { memo, useMemo, useState } from "react";
import { useShallow } from "zustand/react/shallow";

import { hostedBuild, useRack, useRackData, useRackStatus } from "./context";
import { HostedParams, paramLabel } from "./params";
import {
  type BusShape,
  type ChangeSummary,
  type ChannelMatrix,
  type LogEntry,
  type MacroFlag,
  type MacroInfo,
  type MacroList,
  type MappableParam,
  matrixGain,
  type MidiBinding,
  type NotePorts,
  type StateOutcome,
  withGain,
} from "./types";

/** A bus's layout as `channelLabels` takes it: its speaker positions, or a layout name. */
function busLayout(bus: BusShape): string | readonly number[] {
  switch (bus.kind) {
    case "mono":
    case "stereo":
      return bus.kind;
    case "surround":
      return bus.positions ?? `discrete-${bus.channels}`;
    case "ambisonic":
      return `ambisonic-${Math.round(Math.sqrt(bus.channels)) - 1}`;
    case "channels":
      return `discrete-${bus.channels}`;
  }
}

/** A label for every channel of a list of buses, by each bus's layout: `Input L`,
 * `Input R`, `Sidechain 1 M`. A bus without a name of its own takes `names[bus]`, else
 * `Bus n`. */
export function busChannelLabels(buses: BusShape[], names: string[] = []): string[] {
  return buses.flatMap((bus, index) => {
    const name = bus.name ?? names[index] ?? `Bus ${index + 1}`;
    return channelLabels(busLayout(bus)).map((channel) => `${name} ${channel}`);
  });
}

/** Names for the hosted plugin's buses: its main bus, then numbered extra buses. */
function pluginBusNames(buses: BusShape[], main: string, extra: string): string[] {
  return buses.map((_, index) => (index === 0 ? main : `${extra} ${index}`));
}

/** One matrix as a grid of cells: click a cell to connect or disconnect it. */
export function MatrixGrid({
  matrix,
  rows,
  columns,
  label,
  onChange,
}: {
  matrix: ChannelMatrix;
  rows: string[];
  columns: string[];
  label: string;
  onChange: (matrix: ChannelMatrix) => void;
}) {
  return (
    <table className="nhk-matrix" aria-label={label}>
      <thead>
        <tr>
          <th scope="col">from \ to</th>
          {columns.map((column) => (
            <th key={column} scope="col">
              {column}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((row, input) => (
          <tr key={row}>
            <th scope="row">{row}</th>
            {columns.map((column, output) => {
              const gain = matrixGain(matrix, input, output);
              return (
                <td key={column}>
                  <button
                    type="button"
                    className="nhk-cell"
                    aria-label={`${row} to ${column}`}
                    aria-pressed={gain !== 0}
                    title={gain !== 0 ? `${(20 * Math.log10(Math.abs(gain))).toFixed(1)} dB` : "off"}
                    onClick={() => onChange(withGain(matrix, input, output, gain !== 0 ? 0 : 1))}
                  >
                    {gain !== 0 ? (gain === 1 ? "●" : "◐") : ""}
                  </button>
                </td>
              );
            })}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/** The rack's buses to the hosted plugin's and back. */
export function RoutingMatrix() {
  const { run } = useRack();
  const info = useRackData((client) => client.matrix(), { watch: hostedBuild });
  if (!info) return null;
  const rackIn = busChannelLabels(info.rackInputs);
  const rackOut = busChannelLabels(info.rackOutputs);
  const pluginIn = busChannelLabels(info.pluginInputs, pluginBusNames(info.pluginInputs, "Plug-in in", "Plug-in side"));
  const pluginOut = busChannelLabels(
    info.pluginOutputs,
    pluginBusNames(info.pluginOutputs, "Plug-in out", "Plug-in aux"),
  );
  return (
    <div className="nhk-routing">
      {info.input ? (
        <section>
          <h3>
            Into the plugin {info.inputCustom ? <ResetButton input /> : <span className="nhk-muted">(default)</span>}
          </h3>
          <MatrixGrid
            matrix={info.input}
            rows={rackIn}
            columns={pluginIn}
            label="Input routing"
            onChange={(matrix) => void run((client) => client.setMatrix(true, matrix))}
          />
        </section>
      ) : null}
      {info.output ? (
        <section>
          <h3>
            Out of the plugin{" "}
            {info.outputCustom ? <ResetButton input={false} /> : <span className="nhk-muted">(default)</span>}
          </h3>
          <MatrixGrid
            matrix={info.output}
            rows={pluginOut}
            columns={rackOut}
            label="Output routing"
            onChange={(matrix) => void run((client) => client.setMatrix(false, matrix))}
          />
        </section>
      ) : (
        <p className="nhk-muted">Load a plugin to route its channels.</p>
      )}
    </div>
  );
}

function ResetButton({ input }: { input: boolean }) {
  const { run } = useRack();
  return (
    <button type="button" className="nhk-button" onClick={() => void run((client) => client.setMatrix(input, null))}>
      Reset
    </button>
  );
}

const WHY: Record<Extract<MacroFlag, { kind: "ambiguous" }>["why"], string> = {
  "shared-name": "several parameters now have its name",
  "shape-changed": "its ID has a new name and another range",
  contested: "another parameter claims the same one",
};

/** What a flag says, in a sentence. */
export function flagText(macro: MacroInfo): string {
  const flag = macro.flag;
  if (!flag) return "";
  if (flag.kind === "clamped") {
    const name = macro.paramName ?? "Its parameter";
    return `${name}'s range changed: the value was clamped from ${flag.from.toPrecision(4)} to ${flag.to.toPrecision(4)}`;
  }
  const suggestion = flag.candidates[0] ? ` Suggested: ${flag.candidates[0].name}.` : "";
  return `Was ${macro.paramName ?? "?"}: not sure which parameter it is now (${WHY[flag.why]}). It drives nothing until you choose.${suggestion}`;
}

type MacroData = MacroList;

/** Macros a new build left in doubt, each with Accept (the suggestion) and a picker to fix
 * it by hand. Automation is never moved to another parameter without this click. */
function FlaggedList({ data }: { data: MacroData }) {
  const { run } = useRack();
  const flagged = data.macros.filter((macro) => macro.flag !== null);
  if (flagged.length === 0) return null;
  return (
    <section className="nhk-flagged" aria-label="Mappings to check">
      <h3>
        {flagged.length} mapping{flagged.length === 1 ? "" : "s"} to check
      </h3>
      <ul>
        {flagged.map((macro) => (
          <li key={macro.index}>
            <span className="nhk-macro-index">{macro.index + 1}</span>
            <span className="nhk-flag-text">{flagText(macro)}</span>
            <span className="nhk-row-actions">
              <button
                type="button"
                className="nhk-button nhk-primary"
                aria-label={`Accept macro ${macro.index + 1}`}
                onClick={() => void run((client) => client.acceptMacro(macro.index))}
              >
                {macro.flag?.kind === "ambiguous" ? "Accept" : "OK"}
              </button>
              <select
                aria-label={`Fix macro ${macro.index + 1}`}
                value=""
                onChange={(event) => {
                  const paramId = event.target.value === "none" ? null : Number(event.target.value);
                  void run((client) => client.mapMacro(macro.index, paramId));
                }}
              >
                <option value="" disabled>
                  Fix…
                </option>
                <option value="none">Unmap</option>
                {data.params.map((param) => (
                  <option key={param.id} value={param.id}>
                    {paramLabel(param)}
                  </option>
                ))}
              </select>
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function useMacros(everyMs?: number): MacroData | null {
  return useRackData((client) => client.macros(), { watch: hostedBuild, everyMs });
}

/** The macros a new build left in doubt (see `MacroMapper`, which includes them), for a
 * product that shows them on their own. */
export function FlaggedMappings() {
  const data = useMacros();
  return data ? <FlaggedList data={data} /> : null;
}

/** A controller as the user knows it: `CC 74 · ch 3` (channels from 1). */
export function controllerText(binding: MidiBinding): string {
  return `CC ${binding.controller} · ch ${binding.channel + 1}`;
}

/** The MIDI controllers that drive a macro, Learn (or, while learning, Cancel) and Forget. */
function MacroMidi({ index, learning, bindings }: { index: number; learning: boolean; bindings: MidiBinding[] }) {
  const { run } = useRack();
  const number = index + 1;
  if (learning) {
    return (
      <span className="nhk-macro-midi" data-learning>
        <span role="status" title="Move a MIDI controller to drive this macro">
          Learning…
        </span>
        <button
          type="button"
          className="nhk-button nhk-small"
          aria-label={`Stop learning macro ${number}`}
          onClick={() => void run((client) => client.cancelLearn())}
        >
          Cancel
        </button>
      </span>
    );
  }
  return (
    <span className="nhk-macro-midi">
      {bindings.length ? (
        <>
          <span className="nhk-macro-cc" aria-label={`Macro ${number} MIDI`}>
            {bindings.map(controllerText).join(", ")}
          </span>
          <button
            type="button"
            className="nhk-button nhk-small"
            aria-label={`Forget MIDI for macro ${number}`}
            title="Its controllers no longer drive it"
            onClick={() => void run((client) => client.forgetMidi(index))}
          >
            Forget
          </button>
        </>
      ) : null}
      <button
        type="button"
        className="nhk-button nhk-small"
        aria-label={`Learn MIDI for macro ${number}`}
        title="The next MIDI controller that moves drives this macro"
        onClick={() => void run((client) => client.learnMidi(index))}
      >
        Learn
      </button>
    </span>
  );
}

/** The macros' MIDI controllers, by macro; `null` for a rack without MIDI learn. */
function useMidiBindings(): { learning: number | null; byMacro: Map<number, MidiBinding[]> } | null {
  const midi = useRackStatus((status) => status?.midi);
  const learning = useRackStatus((status) => status?.learning ?? null);
  // Grouped once per change to the bindings, so each macro's list keeps its identity.
  const byMacro = useMemo(() => {
    const grouped = new Map<number, MidiBinding[]>();
    for (const binding of midi ?? []) grouped.set(binding.index, [...(grouped.get(binding.index) ?? []), binding]);
    return grouped;
  }, [midi]);
  return midi ? { learning, byMacro } : null;
}

const NO_BINDINGS: MidiBinding[] = [];

/** One macro: its target, its value and, in a rack with MIDI learn, its controllers.
 * Memoised, so a macro the DAW moves redraws alone. */
const MacroRow = memo(function MacroRow({
  macro,
  params,
  learning = false,
  bindings = null,
}: {
  macro: MacroInfo;
  params: MappableParam[];
  /** It is being learnt. */
  learning?: boolean;
  /** The controllers that drive it; `null` in a rack without MIDI learn. */
  bindings?: MidiBinding[] | null;
}) {
  const { run } = useRack();
  const missing = macro.paramId !== null && !macro.present;
  return (
    <li
      className={macro.flag ? "nhk-flagged-row" : missing ? "nhk-missing" : undefined}
      title={macro.flag ? flagText(macro) : undefined}
    >
      <span className="nhk-macro-index">{macro.index + 1}</span>
      <select
        aria-label={`Macro ${macro.index + 1} target`}
        value={macro.paramId ?? ""}
        onChange={(event) => {
          const paramId = event.target.value === "" ? null : Number(event.target.value);
          void run((client) => client.mapMacro(macro.index, paramId));
        }}
      >
        <option value="">(none)</option>
        {macro.paramId !== null && missing ? (
          <option value={macro.paramId}>
            {macro.paramName} ({macro.flag ? "to check" : "missing"})
          </option>
        ) : null}
        {params.map((param) => (
          <option key={param.id} value={param.id}>
            {paramLabel(param)}
          </option>
        ))}
      </select>
      <meter min={0} max={1} value={macro.value} aria-label={`Macro ${macro.index + 1} value`} />
      {bindings ? <MacroMidi index={macro.index} learning={learning} bindings={bindings} /> : null}
    </li>
  );
});

/** Which hosted parameter each macro drives, each macro's value now and, in a rack with
 * MIDI learn, the controllers that drive it, then the hosted parameters with the rack's
 * actions for each (`HostedParams`): the mapping is asked for again every `everyMs` while
 * the panel is shown, as the DAW's automation moves macros too. */
export function MacroMapper({ shown = 16, everyMs = 500 }: { shown?: number; everyMs?: number }) {
  const { run } = useRack();
  const data = useMacros(everyMs);
  const midi = useMidiBindings();
  const [count, setCount] = useState(shown);
  if (!data) return null;
  return (
    <div className="nhk-macros">
      <FlaggedList data={data} />
      <div className="nhk-row-actions">
        <button type="button" className="nhk-button" onClick={() => void run((client) => client.autoMapMacros())}>
          Map automatically
        </button>
        <span className="nhk-muted">IDs never change: DAW automation of a macro survives swaps.</span>
      </div>
      <ol className="nhk-macro-list" data-midi={midi ? true : undefined}>
        {data.macros.slice(0, count).map((macro) => (
          <MacroRow
            key={macro.index}
            macro={macro}
            params={data.params}
            learning={midi?.learning === macro.index}
            bindings={midi ? (midi.byMacro.get(macro.index) ?? NO_BINDINGS) : null}
          />
        ))}
      </ol>
      {count < data.macros.length ? (
        <button type="button" className="nhk-button" onClick={() => setCount(data.macros.length)}>
          Show all {data.macros.length}
        </button>
      ) : null}
      <HostedParams data={data} />
    </div>
  );
}

const busList = (buses: number[]) => (buses.length ? buses.join("+") : "none");
/** A length in samples; `u32::MAX` is how the rack writes "never ends". */
const sampleCount = (samples: number | null) =>
  samples === null ? "unknown" : samples >= 4294967295 ? "endless" : `${samples} samples`;
const notePorts = (ports: NotePorts) =>
  `${ports.inputs} in (${ports.dialectsIn.join(", ") || "any"}), ${ports.outputs} out`;

/** What a new build started from, in words. */
export function stateText(state: StateOutcome): string {
  switch (state.kind) {
    case "restored":
      return "It took the previous build's state.";
    case "rebuilt":
      return `It refused the previous build's state: ${state.values} parameters were set from the previous build's values (the old state is kept).`;
    case "refused":
      return "It refused the previous build's state and started from its defaults.";
    case "fresh":
      return "It started from its defaults.";
  }
}

/** The lines of a summary: one per kind of change. */
export function changeLines(changes: ChangeSummary): string[] {
  const { buses, notes, latency, tail, editor } = changes;
  const lines: string[] = [];
  if (changes.added.length) lines.push(`Added: ${changes.added.join(", ")}`);
  if (changes.removed.length) {
    lines.push(`Removed: ${changes.removed.join(", ")} (their macros are kept for when they return)`);
  }
  if (changes.renamed.length) {
    lines.push(`Renamed: ${changes.renamed.map((rename) => `${rename.from} → ${rename.to}`).join(", ")}`);
  }
  if (changes.renumbered.length) lines.push(`Renumbered: ${changes.renumbered.join(", ")}`);
  if (changes.ranges.length) {
    const ranges = changes.ranges.map((range) => `${range.name} ${range.from.join("–")} → ${range.to.join("–")}`);
    lines.push(`New ranges: ${ranges.join(", ")}`);
  }
  if (changes.undecided.length) lines.push(`To check: ${changes.undecided.join(", ")} (see the macros)`);
  if (buses) {
    const [fromIn, fromOut] = buses.from;
    const [toIn, toOut] = buses.to;
    lines.push(
      `Buses: in ${busList(fromIn)}, out ${busList(fromOut)} → in ${busList(toIn)}, out ${busList(toOut)} (routing kept where it still applies)`,
    );
  }
  if (notes) lines.push(`Note ports: ${notePorts(notes.from)} → ${notePorts(notes.to)}`);
  if (latency) lines.push(`Latency: ${sampleCount(latency.from)} → ${sampleCount(latency.to)}`);
  if (tail) lines.push(`Tail: ${sampleCount(tail.from)} → ${sampleCount(tail.to)}`);
  if (editor) lines.push(`Editor: ${editor.from?.join(" × ") ?? "none"} → ${editor.to?.join(" × ") ?? "none"}`);
  return lines;
}

/** What the last new build changed, with a one-click rollback to the build before. */
export function BuildChanges() {
  const { run } = useRack();
  const lastGood = useRackStatus((status) => status?.lastGood);
  const changes = useRackData((client) => client.changes(), { watch: (status) => status?.changed });
  if (!changes) return <p className="nhk-muted">No new build yet.</p>;
  const lines = changeLines(changes);
  return (
    <section className="nhk-changes" aria-label="What changed">
      <h3>
        {changes.from} → {changes.to}
      </h3>
      {lines.length ? (
        <ul>
          {lines.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      ) : (
        <p className="nhk-muted">Nothing but the version changed.</p>
      )}
      <p>{stateText(changes.state)}</p>
      {lastGood ? (
        <button type="button" className="nhk-button" onClick={() => void run((client) => client.rollback())}>
          Roll back to {lastGood.version}
        </button>
      ) : null}
    </section>
  );
}

const percent = (value: number) => `${(value * 100).toFixed(1)} %`;
const milliseconds = (value: number) => value.toFixed(0);

/** A key per log entry that survives entries being added at the end and dropped from the
 * start (the rack keeps the latest): its time, and its place among entries of that time. */
function logKeys(log: LogEntry[]): string[] {
  const seen = new Map<number, number>();
  return log.map((entry) => {
    const nth = seen.get(entry.atMs) ?? 0;
    seen.set(entry.atMs, nth + 1);
    return `${entry.atMs}:${nth}`;
  });
}

/** The log, newest first. Memoised: the readings beside it change far more often. */
const DiagnosticsLog = memo(function DiagnosticsLog({ log }: { log: LogEntry[] }) {
  const keys = logKeys(log);
  return (
    <ol className="nhk-log" aria-label="Log">
      {log
        .map((entry, index) => (
          <li key={keys[index]} className={`nhk-log-${entry.level}`}>
            <time>{(entry.atMs / 1000).toFixed(1)} s</time> {entry.message}
          </li>
        ))
        .reverse()}
    </ol>
  );
});

/** The hosted plugin's latency, load, buses, timings, faults and log. Its readings are
 * asked for again every `everyMs` while the panel is shown. */
export function DiagnosticsPanel({ everyMs = 500 }: { everyMs?: number }) {
  const diagnostics = useRackData((client) => client.diagnostics(), { everyMs });
  // The latency the rack reports to the DAW now, and the one it will after a restart.
  const reported = useRackStatus(
    useShallow((status) => (status ? { latency: status.latency, pending: status.pendingLatency } : null)),
  );
  if (!diagnostics) return null;
  if (!diagnostics.name) return <p className="nhk-muted">No plugin loaded.</p>;
  const { load, timings, dropouts } = diagnostics;
  return (
    <div className="nhk-diagnostics">
      <dl>
        <dt>Plugin</dt>
        <dd>
          {diagnostics.name} {diagnostics.version} ({diagnostics.format}, {diagnostics.isolation}
          {diagnostics.processId ? `, pid ${diagnostics.processId}` : ""})
        </dd>
        <dt>Latency</dt>
        <dd>
          {diagnostics.latency} samples; reported {reported?.latency ?? diagnostics.reportedLatency}
          {reported && reported.pending !== reported.latency
            ? ` (→ ${reported.pending} after the host restarts the rack)`
            : ""}
        </dd>
        <dt>CPU</dt>
        <dd>
          {percent(load.average)} average, {percent(load.peak)} peak
        </dd>
        <dt>Buses</dt>
        <dd>
          in {diagnostics.inputs.join("+") || "–"}, out {diagnostics.outputs.join("+") || "–"}
          {diagnostics.midiInput ? ", notes in" : ""}
        </dd>
        <dt>Tail</dt>
        <dd>{diagnostics.tail ?? "–"}</dd>
        <dt>Parameters</dt>
        <dd>{diagnostics.params}</dd>
        <dt>Thread rules</dt>
        <dd className={diagnostics.threadViolations ? "nhk-error" : undefined}>
          {diagnostics.threadViolations} violations
        </dd>
        <dt>Dropouts</dt>
        <dd>
          {dropouts[0]} late, {dropouts[1]} skipped
        </dd>
        <dt>Last load</dt>
        <dd>
          {milliseconds(timings.totalMs)} ms (load {milliseconds(timings.loadMs)}, state {milliseconds(timings.stateMs)}
          , start {milliseconds(timings.activateMs)})
        </dd>
      </dl>
      <DiagnosticsLog log={diagnostics.log} />
    </div>
  );
}
