// Parameter values between the editor and the plugin. A drag sends at most one set per frame
// (the latest value), and while a key has a gesture open or a set in flight the editor's
// value wins: pushes and late replies for it are ignored, so a knob never snaps back to an
// older value.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";
import type { StoreApi } from "zustand/vanilla";

import { denormalize, formatValue, normalize, type ParamSpec } from "../params";
import type { GeneratedBindings, ParamPayload } from "../types";
import type { PluginCalls } from "./calls";
import type { HistoryRecorder } from "./history";
import type { ControlBox, MidiMap, NovaState, ParamState } from "./types";

/** The plugin's answer to the MIDI map commands: parameters by id. */
export type MidiMapPayload = {
  learn: boolean;
  learning: number | null;
  assignments: { id: number; channel: number | null; controller: string }[];
};

export type ParamSync = {
  spec: (key: string) => ParamSpec;
  begin: (key: string) => void;
  set: (key: string, value: number) => void;
  setNormalized: (key: string, normalized: number) => void;
  end: (key: string) => void;
  setText: (key: string, text: string) => Promise<void>;
  reset: (key: string) => void;
  rename: (key: string, name: string | null) => Promise<void>;
  showParamMenu: (key: string, x: number, y: number) => Promise<boolean>;
  reportControls: (controls: readonly ControlBox[]) => void;
  controlClick: (key: string, secondary: boolean) => Promise<boolean>;
  learnMidi: (key: string, on?: boolean) => Promise<MidiMap | null>;
  forgetMidi: (key: string) => Promise<MidiMap | null>;
  midiMap: () => Promise<MidiMap | null>;
  /** Shows every value of `nova.hello` in one store update. */
  applyPayloads: (payloads: readonly ParamPayload[]) => void;
  /** Shows the values of a `params` push, except for keys the editor is setting. */
  applyPush: (values: readonly [number, number, string][]) => void;
  /** Sends the sets a drag has coalesced now rather than at the next frame. */
  flush: () => void;
  /**
   * Runs an operation that replaces parameter values on the plugin (a state import, a
   * preset load). Coalesced sets go out first, so they land before it; replies to sets sent
   * before it are dropped (they'd show values it replaced); and the store is reloaded
   * afterwards, since pushes during it may have been ignored for keys the editor was setting.
   */
  replacingState: <T>(operation: () => Promise<T>) => Promise<T>;
};

/** The store's starting parameter values: every parameter at its default. */
export function defaultParamStates(specs: Readonly<Record<string, ParamSpec>>): Record<string, ParamState> {
  const params: Record<string, ParamState> = {};
  for (const spec of Object.values(specs)) {
    params[spec.key] = {
      value: spec.default,
      text: formatValue(spec, spec.default),
      normalized: normalize(spec, spec.default),
    };
  }
  return params;
}

export function createParamSync(options: {
  bindings: GeneratedBindings;
  store: StoreApi<NovaState>;
  runtime: FrontendRuntime;
  calls: PluginCalls;
  recorder: HistoryRecorder;
  /** Inside a plugin: custom-text parameters wait for the plugin's text. */
  native: boolean;
}): ParamSync {
  const { bindings, store, runtime, calls, recorder, native } = options;
  const specs = bindings.params;
  const byId = new Map<number, ParamSpec>(Object.values(specs).map((spec) => [spec.id, spec]));

  const gesturing = new Set<string>();
  const gestureStart = new Map<string, number>();
  const pendingSet = new Map<string, number>();
  const inFlight = new Map<string, number>();
  const latestSet = new Map<string, number>();
  let setSequence = 0;
  // Bumped when the plugin's state is replaced: sets sent before then no longer count as
  // in flight, and their late replies must not touch the counts of sets sent after.
  let stateGeneration = 0;
  let flushScheduled = false;

  const spec = (key: string): ParamSpec => {
    const found = specs[key];
    if (!found) throw new Error(`unknown parameter ${key}`);
    return found;
  };
  const currentValue = (key: string) => store.getState().params[key]?.value;

  const show = (target: ParamSpec, value: number, text: string) => {
    const current = store.getState().params[target.key];
    // Same value and text: no new object, so nothing re-renders.
    if (current && current.value === value && current.text === text) return;
    store.setState((state) => ({
      params: { ...state.params, [target.key]: { value, text, normalized: normalize(target, value) } },
    }));
  };
  const applyPayload = (payload: ParamPayload) => {
    const target = byId.get(payload.id);
    if (target) show(target, payload.value, payload.text);
  };
  const editorOwns = (key: string) => gesturing.has(key) || pendingSet.has(key) || inFlight.has(key);
  // Shows many values in one store update (one render), except for the keys `skip` names.
  const showAll = (values: Iterable<readonly [number, number, string]>, skip: (key: string) => boolean) => {
    store.setState((state) => {
      // Copied on the first real change only: most pushes repeat current values.
      let params: Record<string, ParamState> | undefined;
      for (const [id, value, text] of values) {
        const target = byId.get(id);
        if (!target || skip(target.key)) continue;
        const current = (params ?? state.params)[target.key];
        if (current && current.value === value && current.text === text) continue;
        params ??= { ...state.params };
        params[target.key] = { value, text, normalized: normalize(target, value) };
      }
      return params ? { params } : state;
    });
  };
  const payloadValues = (payloads: readonly ParamPayload[]) =>
    payloads.map(({ id, value, text }) => [id, value, text] as const);

  const sendSet = ({ key, id }: ParamSpec, value: number) => {
    const sequence = ++setSequence;
    const generation = stateGeneration;
    latestSet.set(key, sequence);
    inFlight.set(key, (inFlight.get(key) ?? 0) + 1);
    void calls
      .notify<ParamPayload>("nova.param.set", { id, value }, (payload) => {
        // A newer set for this key is on its way: its reply is the one that counts.
        if (latestSet.get(key) === sequence) applyPayload(payload);
      })
      .finally(() => {
        if (generation !== stateGeneration) return;
        const left = (inFlight.get(key) ?? 1) - 1;
        if (left <= 0) inFlight.delete(key);
        else inFlight.set(key, left);
      });
  };
  const flush = () => {
    flushScheduled = false;
    for (const [key, value] of pendingSet) sendSet(spec(key), value);
    pendingSet.clear();
  };
  const scheduleFlush = () => {
    if (flushScheduled) return;
    flushScheduled = true;
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(flush);
    else setTimeout(flush, 0);
  };

  const set = (key: string, value: number) => {
    const target = spec(key);
    // Optimistic: draw now, take the plugin's text when it answers.
    const local = denormalize(target, normalize(target, value));
    // Until a custom-text parameter's reply arrives, keep what's shown rather than flash
    // Nova's formatting.
    const text = target.customText && native ? (store.getState().params[key]?.text ?? "") : formatValue(target, local);
    show(target, local, text);
    if (gesturing.has(key)) {
      pendingSet.set(key, local);
      scheduleFlush();
    } else {
      sendSet(target, local);
    }
  };

  /** A MIDI learn command; `null` when the plugin refused it (no `[midi] learn`). */
  async function midiCommand(command: string, args: Record<string, unknown>): Promise<MidiMap | null> {
    try {
      const map = await runtime.invoke<MidiMapPayload>(command, args);
      return {
        learn: map.learn,
        learning: map.learning === null ? null : (byId.get(map.learning)?.key ?? null),
        assignments: map.assignments.flatMap((a) => {
          const target = byId.get(a.id);
          return target ? [{ key: target.key, channel: a.channel, controller: a.controller }] : [];
        }),
      };
    } catch {
      return null;
    }
  }

  return {
    spec,
    begin(key) {
      const { id } = spec(key);
      gesturing.add(key);
      if (!gestureStart.has(key)) gestureStart.set(key, currentValue(key) ?? 0);
      void calls.notify("nova.param.begin", { id });
    },
    set,
    setNormalized: (key, normalized) => set(key, denormalize(spec(key), normalized)),
    end(key) {
      const target = spec(key);
      // The last value goes out before the gesture closes.
      const pending = pendingSet.get(key);
      if (pending !== undefined) {
        pendingSet.delete(key);
        sendSet(target, pending);
      }
      gesturing.delete(key);
      const from = gestureStart.get(key);
      gestureStart.delete(key);
      if (from !== undefined) recorder.param(key, from, currentValue(key) ?? from);
      void calls.notify("nova.param.end", { id: target.id });
    },
    async setText(key, text) {
      const from = currentValue(key);
      const payload = await runtime.invoke<ParamPayload>("nova.param.setText", { id: spec(key).id, text });
      applyPayload(payload);
      if (from !== undefined) recorder.param(key, from, payload.value);
    },
    reset(key) {
      const from = currentValue(key);
      void calls.notify<ParamPayload>("nova.param.reset", { id: spec(key).id }, (payload) => {
        applyPayload(payload);
        if (from !== undefined) recorder.param(key, from, payload.value);
      });
    },
    async rename(key, name) {
      await runtime.invoke("nova.param.rename", { id: spec(key).id, name });
    },
    async showParamMenu(key, x, y) {
      try {
        const response = await runtime.invoke<{ shown: boolean }>("nova.param.contextMenu", {
          id: spec(key).id,
          x,
          y,
          scale: window.devicePixelRatio || 1,
        });
        return response.shown;
      } catch {
        // No host menu: the editor shows its own.
        return false;
      }
    },
    reportControls(controls) {
      const boxes = controls.flatMap((box) => {
        const found = specs[box.key];
        return found ? [[found.id, box.x, box.y, box.width, box.height]] : [];
      });
      void calls.notify("nova.param.layout", { controls: boxes, scale: window.devicePixelRatio || 1 });
    },
    learnMidi: (key, on = true) => midiCommand("nova.midi.learn", { id: spec(key).id, on }),
    forgetMidi: (key) => midiCommand("nova.midi.forget", { id: spec(key).id }),
    midiMap: () => midiCommand("nova.midi.map", {}),
    async controlClick(key, secondary) {
      try {
        const response = await runtime.invoke<{ handled: boolean }>("nova.param.controlClick", {
          id: spec(key).id,
          secondary,
        });
        return response.handled;
      } catch {
        return false;
      }
    },
    applyPayloads: (payloads) => showAll(payloadValues(payloads), () => false),
    applyPush: (values) => showAll(values, editorOwns),
    flush,
    async replacingState(operation) {
      flush();
      try {
        return await operation();
      } finally {
        stateGeneration += 1;
        latestSet.clear();
        inFlight.clear();
        await calls.notify<{ params: ParamPayload[] }>("nova.params.get", undefined, ({ params }) =>
          showAll(payloadValues(params), (key) => gesturing.has(key)),
        );
      }
    },
  };
}
