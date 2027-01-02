// The standalone app's Audio/MIDI settings. Every change applies at once (there is no OK
// button): each control sends its command and shows the state the command answers with.
import { Glyph } from "@freqlab/nova-react";
import { type KeyboardEvent, type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";

import type { StandaloneClient } from "./client";
import {
  DENOMINATORS,
  isDenominator,
  latencyText,
  type Parsed,
  parseNumerator,
  parseTempo,
  rateText,
  reportedLatencyText,
} from "./format";
import type { AudioDevice, MidiPort, PortChoice, PortMenu, StandaloneState } from "./state";

export type SettingsPageProps = {
  client: StandaloneClient;
  /** How often the page asks for the state while it is visible, in milliseconds. */
  pollInterval?: number;
};

type Run = (call: () => Promise<StandaloneState>) => void;

/** The latest state, polled while the page is visible, and `run` for commands. A response
 * older than the one shown (a poll overtaken by a change) is dropped. */
function useStandaloneState(client: StandaloneClient, pollInterval: number) {
  const [state, setState] = useState<StandaloneState | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const issued = useRef(0);
  const shown = useRef(0);

  const run = useCallback<Run>((call) => {
    const sequence = ++issued.current;
    call().then(
      (next) => {
        if (sequence < shown.current) return;
        shown.current = sequence;
        setState(next);
        setFailure(null);
      },
      (error: unknown) => setFailure(error instanceof Error ? error.message : String(error)),
    );
  }, []);

  useEffect(() => {
    let timer: ReturnType<typeof setInterval> | undefined;
    const poll = () => run(() => client.getState());
    const start = () => {
      if (timer !== undefined) return;
      poll();
      timer = setInterval(poll, pollInterval);
    };
    const stop = () => {
      clearInterval(timer);
      timer = undefined;
    };
    const onVisibilityChange = () => (document.hidden ? stop() : start());
    if (!document.hidden) start();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      stop();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [client, pollInterval, run]);

  return { state, failure, run };
}

export function SettingsPage({ client, pollInterval = 1000 }: SettingsPageProps) {
  const { state, failure, run } = useStandaloneState(client, pollInterval);
  return (
    <div className="settings">
      <header className="settings-header">
        <Glyph />
        <h1>
          {state && <span className="settings-plugin">{state.pluginName}</span>}
          <span className="settings-title">Audio/MIDI Settings</span>
        </h1>
      </header>
      {failure && (
        <p className="settings-failure" role="alert">
          {failure}
        </p>
      )}
      {state ? (
        <main>
          <AudioSection state={state} client={client} run={run} />
          <PortsSection state={state} client={client} run={run} />
          <MidiSection state={state} client={client} run={run} />
          <TransportSection state={state} client={client} run={run} />
          <MicrophoneSection state={state} client={client} run={run} />
        </main>
      ) : (
        !failure && <p className="settings-loading">Loading…</p>
      )}
    </div>
  );
}

type SectionProps = { state: StandaloneState; client: StandaloneClient; run: Run };

function Section({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  return (
    <section className="settings-section" aria-labelledby={id}>
      <h2 id={id}>{title}</h2>
      {children}
    </section>
  );
}

/** A labelled row: the label, the control, and optional text beside the control. */
function Row({
  label,
  htmlFor,
  children,
  aside,
}: {
  label: string;
  htmlFor: string;
  children: ReactNode;
  aside?: ReactNode;
}) {
  return (
    <div className="settings-row">
      <label htmlFor={htmlFor}>{label}</label>
      <div className="settings-control">
        {children}
        {aside}
      </div>
    </div>
  );
}

type Option = { value: string; label: string };

function Select({
  label,
  value,
  options,
  onChange,
  aside,
}: {
  label: string;
  value: string;
  options: Option[];
  onChange: (value: string) => void;
  aside?: ReactNode;
}) {
  const id = useId();
  return (
    <Row label={label} htmlFor={id} aside={aside}>
      <select id={id} value={value} onChange={(event) => onChange(event.target.value)}>
        {options.map((option) => (
          <option key={option.value} value={option.value}>
            {option.label}
          </option>
        ))}
      </select>
    </Row>
  );
}

function Checkbox({
  label,
  checked,
  onChange,
  describedBy,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  describedBy?: string;
}) {
  return (
    <label className="settings-check">
      <input
        type="checkbox"
        checked={checked}
        aria-describedby={describedBy}
        onChange={(event) => onChange(event.target.checked)}
      />
      {label}
    </label>
  );
}

/** A number typed and then committed (Enter or leaving the field). Invalid text stays in
 * the field with its error and is not sent; Escape restores the current value. */
function NumberInput({
  label,
  value,
  parse,
  onCommit,
  inputMode,
  className,
}: {
  label: string;
  value: number;
  parse: (text: string) => Parsed;
  onCommit: (value: number) => void;
  inputMode: "decimal" | "numeric";
  className?: string;
}) {
  const id = useId();
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const commit = () => {
    if (draft === null) return;
    const parsed = parse(draft);
    if (!parsed.ok) {
      setError(parsed.error);
      return;
    }
    setDraft(null);
    setError(null);
    if (parsed.value !== value) onCommit(parsed.value);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Enter") commit();
    if (event.key === "Escape") {
      setDraft(null);
      setError(null);
    }
  };
  return (
    <span className={className}>
      <label htmlFor={id} className="settings-sublabel">
        {label}
      </label>
      <input
        id={id}
        type="text"
        inputMode={inputMode}
        autoComplete="off"
        value={draft ?? String(value)}
        aria-invalid={error !== null}
        aria-describedby={error ? `${id}-error` : undefined}
        onChange={(event) => {
          setDraft(event.target.value);
          setError(null);
        }}
        onBlur={commit}
        onKeyDown={onKeyDown}
      />
      {error && (
        <span id={`${id}-error`} className="settings-invalid" role="alert">
          {error}
        </span>
      )}
    </span>
  );
}

const NONE = "";

function deviceOptions(devices: AudioDevice[], current: string | null): Option[] {
  const options = devices.map((device) => ({
    value: device.id,
    label: `${device.name} (${device.channels} ch)`,
  }));
  // A remembered device that has gone stays listed, so the select shows what is chosen.
  if (current !== null && !devices.some((device) => device.id === current)) {
    options.push({ value: current, label: `${current} (not connected)` });
  }
  return [{ value: NONE, label: "None" }, ...options];
}

/** `values` as options, with `current` added (in order) when the list lacks it. */
function numberOptions(values: number[], current: number, label: (value: number) => string): Option[] {
  const all = values.includes(current) || !(current > 0) ? values : [...values, current].sort((a, b) => a - b);
  return all.map((value) => ({ value: String(value), label: label(value) }));
}

function AudioSection({ state, client, run }: SectionProps) {
  const { audio } = state;
  const muteWarningId = useId();
  const setAudio = (request: Parameters<StandaloneClient["setAudio"]>[0]) => run(() => client.setAudio(request));
  return (
    <Section title="Audio">
      <Select
        label="Audio system"
        value={audio.api}
        options={audio.apis.map((api) => ({ value: api.id, label: api.name }))}
        onChange={(api) => setAudio({ api })}
      />
      <Select
        label="Output device"
        value={audio.outputDevice ?? NONE}
        options={deviceOptions(audio.outputs, audio.outputDevice)}
        onChange={(id) => setAudio({ outputDevice: id === NONE ? null : id })}
      />
      {audio.takesInput && (
        <Select
          label="Input device"
          value={audio.inputDevice ?? NONE}
          options={deviceOptions(audio.inputs, audio.inputDevice)}
          onChange={(id) => setAudio({ inputDevice: id === NONE ? null : id })}
        />
      )}
      <Select
        label="Sample rate"
        value={String(audio.sampleRate)}
        options={numberOptions(audio.sampleRates, audio.sampleRate, rateText)}
        onChange={(rate) => setAudio({ sampleRate: Number(rate) })}
      />
      <Select
        label="Buffer size"
        value={String(audio.period)}
        options={numberOptions(audio.periods, audio.period, (frames) => `${frames} frames`)}
        onChange={(period) => setAudio({ period: Number(period) })}
        aside={
          <span className="settings-aside" data-testid="buffer-latency">
            {latencyText(audio.period, audio.sampleRate)}
          </span>
        }
      />
      {audio.supportsShareMode && (
        <Checkbox
          label="Exclusive mode"
          checked={!audio.sharedMode}
          onChange={(exclusive) => setAudio({ sharedMode: !exclusive })}
        />
      )}
      {audio.takesInput && (
        <>
          <Checkbox
            label="Mute input"
            checked={audio.muteInput}
            describedBy={muteWarningId}
            onChange={(mute) => run(() => client.setMuteInput({ mute }))}
          />
          <p id={muteWarningId} className="settings-note">
            A microphone heard through speakers can feed back. Use headphones, or mute the input.
          </p>
        </>
      )}
      <AudioStatus audio={audio} />
    </Section>
  );
}

function AudioStatus({ audio }: { audio: StandaloneState["audio"] }) {
  const { stream } = audio;
  const channels =
    stream &&
    [stream.inputChannels > 0 && `${stream.inputChannels} in`, `${stream.outputChannels} out`]
      .filter(Boolean)
      .join(" / ");
  return (
    <div className="settings-status">
      <p role="status" data-running={audio.running}>
        {audio.running ? "Running" : (audio.error ?? "Stopped")}
      </p>
      {audio.running && stream && (
        <>
          <p>
            {rateText(stream.sampleRate)}, {stream.period} frames, {channels}
            {stream.shareMode && `, ${stream.shareMode} mode`}
          </p>
          <p>
            Latency:{" "}
            {stream.inputChannels > 0 && <>input {reportedLatencyText(stream.inputLatency, stream.sampleRate)}, </>}
            output {reportedLatencyText(stream.outputLatency, stream.sampleRate)}
          </p>
          {audio.pluginLatency > 0 && (
            <p>Plugin latency: {reportedLatencyText(audio.pluginLatency, stream.sampleRate)}</p>
          )}
          {stream.joinedDevices && <p>Joined devices (drift-corrected)</p>}
        </>
      )}
      <p>Dropouts (xruns): {audio.xruns}</p>
    </div>
  );
}

/** The Audio menu's port menus: each group a select of its items, the ticked one chosen. */
function PortsSection({ state, client, run }: SectionProps) {
  if (state.ports.length === 0) return null;
  return (
    <Section title="Ports">
      {state.ports.map((menu) => (
        <PortMenuGroups key={menu.id} menu={menu} onChoose={(choice) => run(() => client.choosePort(choice))} />
      ))}
    </Section>
  );
}

const UNCHOSEN = "";

function PortMenuGroups({ menu, onChoose }: { menu: PortMenu; onChoose: (choice: PortChoice) => void }) {
  const routing = menu.groups.some((group) => group.title !== null);
  const selects = menu.groups.map((group, index) => {
    const chosen = group.options.findIndex((option) => option.checked);
    const options: Option[] = group.options.map((option, at) => ({ value: String(at), label: option.title }));
    return (
      <Select
        key={group.title ?? index}
        label={group.title ?? menu.title}
        value={chosen < 0 ? UNCHOSEN : String(chosen)}
        options={chosen < 0 ? [{ value: UNCHOSEN, label: "—" }, ...options] : options}
        onChange={(value) => {
          const option = value === UNCHOSEN ? undefined : group.options[Number(value)];
          if (option) onChoose(option.choice);
        }}
      />
    );
  });
  return routing ? (
    <fieldset className="settings-routing">
      <legend>{menu.title}</legend>
      {selects}
    </fieldset>
  ) : (
    <>{selects}</>
  );
}

function MidiSection({ state, client, run }: SectionProps) {
  const { midi } = state;
  const wanted = (ports: MidiPort[]) => ports.filter((port) => port.wanted).map((port) => port.id);
  const toggle = (direction: "inputs" | "outputs", id: string, on: boolean) => {
    const ids = wanted(midi[direction]).filter((wantedId) => wantedId !== id);
    const request = {
      inputs: wanted(midi.inputs),
      outputs: wanted(midi.outputs),
      [direction]: on ? [...ids, id] : ids,
    };
    run(() => client.setMidi(request));
  };
  return (
    <Section title="MIDI">
      {midi.available ? (
        <div className="settings-ports">
          <PortList legend="Inputs" ports={midi.inputs} onToggle={(id, on) => toggle("inputs", id, on)} />
          <PortList legend="Outputs" ports={midi.outputs} onToggle={(id, on) => toggle("outputs", id, on)} />
        </div>
      ) : (
        <p className="settings-note">MIDI is unavailable on this system.</p>
      )}
    </Section>
  );
}

function PortList({
  legend,
  ports,
  onToggle,
}: {
  legend: string;
  ports: MidiPort[];
  onToggle: (id: string, on: boolean) => void;
}) {
  return (
    <fieldset>
      <legend>{legend}</legend>
      {ports.length === 0 && <p className="settings-note">None found</p>}
      {ports.map((port) => (
        <label key={port.id} className="settings-check">
          <input type="checkbox" checked={port.wanted} onChange={(event) => onToggle(port.id, event.target.checked)} />
          {port.name}
          {port.wanted && !port.open && <span className="settings-aside"> (not connected)</span>}
        </label>
      ))}
    </fieldset>
  );
}

function TransportSection({ state, client, run }: SectionProps) {
  const { transport } = state;
  const denominatorId = useId();
  const setTransport = (request: Parameters<StandaloneClient["setTransport"]>[0]) =>
    run(() => client.setTransport(request));
  const denominators = isDenominator(transport.denominator) ? DENOMINATORS : [...DENOMINATORS, transport.denominator];
  return (
    <Section title="Transport">
      <div className="settings-transport">
        <NumberInput
          label="Tempo (BPM)"
          className="settings-tempo"
          value={transport.tempo}
          parse={parseTempo}
          inputMode="decimal"
          onCommit={(tempo) => setTransport({ tempo })}
        />
        <span className="settings-timesig">
          <NumberInput
            label="Beats per bar"
            value={transport.numerator}
            parse={parseNumerator}
            inputMode="numeric"
            onCommit={(numerator) => setTransport({ numerator })}
          />
          <span className="settings-slash" aria-hidden="true">
            /
          </span>
          <span>
            <label htmlFor={denominatorId} className="settings-sublabel">
              Note value
            </label>
            <select
              id={denominatorId}
              value={String(transport.denominator)}
              onChange={(event) => setTransport({ denominator: Number(event.target.value) })}
            >
              {denominators.map((value) => (
                <option key={value} value={value}>
                  {value}
                </option>
              ))}
            </select>
          </span>
        </span>
      </div>
      <div className="settings-buttons">
        <button type="button" onClick={() => setTransport({ playing: !transport.playing })}>
          {transport.playing ? "Stop" : "Play"}
        </button>
        <button type="button" onClick={() => setTransport({ rewind: true })}>
          Rewind
        </button>
      </div>
    </Section>
  );
}

const MICROPHONE_TEXT = {
  granted: "Microphone access is allowed.",
  denied: "Microphone access is denied. Allow it in the system's privacy settings.",
  undetermined: "The app hasn't asked for microphone access yet.",
} as const;

function MicrophoneSection({ state, client, run }: SectionProps) {
  if (state.microphone === "not-needed") return null;
  return (
    <Section title="Microphone">
      <p>{MICROPHONE_TEXT[state.microphone]}</p>
      {state.microphone === "undetermined" && (
        <button type="button" onClick={() => run(() => client.requestMicrophone())}>
          Request access
        </button>
      )}
    </Section>
  );
}
