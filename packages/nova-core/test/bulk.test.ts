// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";

import { copyParamValues, editableParams, randomizeParams, resetParams } from "../src/bulk";
import { connectBrowser } from "../src/browser";
import type { NovaClient } from "../src/client";
import { fnv1a32 } from "../src/ids";
import type { ParamSpec } from "../src/params";
import type { GeneratedBindings } from "../src/types";

const float = (key: string, group: string, more: Partial<ParamSpec> = {}): ParamSpec => ({
  key,
  id: fnv1a32(key),
  name: key,
  kind: "float",
  min: 0,
  max: 10,
  default: 5,
  unit: "",
  taper: "linear",
  skew: 1,
  precision: 2,
  choices: [],
  group,
  automatable: true,
  bypass: false,
  ...more,
});
const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.bulk",
    name: "Bulk",
    vendor: "Test",
    kind: "instrument",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    bypass: float("bypass", "", { kind: "bool", min: 0, max: 1, default: 0, bypass: true }),
    level: float("level", ""),
    "osc1.tune": float("osc1.tune", "osc1", { min: -12, max: 12, default: 0 }),
    "osc1.wave": float("osc1.wave", "osc1", {
      kind: "choice",
      min: 0,
      max: 2,
      default: 0,
      choices: ["Sine", "Saw", "Square"],
    }),
    "osc2.tune": float("osc2.tune", "osc2", { min: -12, max: 12, default: 0 }),
    "osc2.wave": float("osc2.wave", "osc2", {
      kind: "choice",
      min: 0,
      max: 2,
      default: 0,
      choices: ["Sine", "Saw", "Square"],
    }),
    cutoff: float("cutoff", "filter", { min: 20, max: 20000, default: 1000, taper: "log" }),
    reduction: float("reduction", "filter", { readonly: true }),
  },
  signals: {},
};

/** Records every command the client sends, passing it through to the browser mode. */
function spy(client: NovaClient) {
  const calls: string[] = [];
  const invoke = client.runtime.invoke.bind(client.runtime);
  (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
    calls.push(command);
    return invoke(command, args as never);
  };
  return calls;
}

const value = (client: NovaClient, key: string) => client.store.getState().params[key]?.value;

/** A repeatable source: the same numbers every run. */
function sequence(values: number[]): () => number {
  let index = 0;
  return () => values[index++ % values.length] as number;
}

describe("bulk parameter edits", () => {
  it("selects editable parameters by group and key, never bypass or read-only outputs", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(editableParams(client).map((spec) => spec.key)).toEqual([
      "level",
      "osc1.tune",
      "osc1.wave",
      "osc2.tune",
      "osc2.wave",
      "cutoff",
    ]);
    expect(editableParams(client, { group: "filter" }).map((spec) => spec.key)).toEqual(["cutoff"]);
    expect(editableParams(client, { group: "" }).map((spec) => spec.key)).toEqual(["level"]);
    expect(editableParams(client, { keys: ["cutoff", "bypass", "reduction"] }).map((spec) => spec.key)).toEqual([
      "cutoff",
    ]);
    expect(editableParams(client, { group: "osc1", keys: ["cutoff", "osc1.wave"] }).map((spec) => spec.key)).toEqual([
      "osc1.wave",
    ]);
    expect(() => editableParams(client, { keys: ["nope"] })).toThrow("unknown parameter nope");
    client.dispose();
  });

  it("randomises over each control's travel, one gesture and one undo step per parameter", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    const written = randomizeParams(client, { random: sequence([0.75, 0, 0.999, 0.25, 0.4, 0.5]) });
    expect(written).toEqual(["level", "osc1.tune", "osc1.wave", "osc2.tune", "osc2.wave", "cutoff"]);
    expect(value(client, "level")).toBe(7.5);
    expect(value(client, "osc1.tune")).toBe(-12);
    // Stepped values come out whole, each with an equal share of the roll.
    expect(value(client, "osc1.wave")).toBe(2);
    expect(value(client, "osc2.tune")).toBe(-6);
    expect(value(client, "osc2.wave")).toBe(1);
    // Half the travel of a log-tapered frequency is its geometric middle.
    expect(value(client, "cutoff")).toBeCloseTo(Math.sqrt(20 * 20000), 3);
    expect(value(client, "bypass")).toBe(0);
    expect(calls.filter((command) => command === "nova.param.begin")).toHaveLength(6);
    expect(calls.filter((command) => command === "nova.param.end")).toHaveLength(6);
    for (let step = 0; step < 6; step += 1) expect(client.history.undo()).toBe(true);
    expect(client.history.canUndo()).toBe(false);
    expect(value(client, "cutoff")).toBeCloseTo(1000, 6);
    expect(value(client, "osc1.wave")).toBe(0);
    // A parameter that draws the value it already has is left alone: no gesture, no step.
    expect(randomizeParams(client, { group: "", random: () => 0.5 })).toEqual([]);
    expect(client.history.canUndo()).toBe(false);
    client.dispose();
  });

  it("nudges by a fraction of the travel and leaves stepped parameters alone", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    // level sits at half travel; a roll of 1 moves it up by `amount` of the travel.
    expect(randomizeParams(client, { amount: 0.1, random: () => 0.999999 })).toEqual([
      "level",
      "osc1.tune",
      "osc2.tune",
      "cutoff",
    ]);
    expect(value(client, "level")).toBeCloseTo(6, 3);
    expect(value(client, "osc1.wave")).toBe(0);
    // Never past the ends.
    for (let round = 0; round < 12; round += 1)
      randomizeParams(client, { group: "", amount: 0.1, random: () => 0.999999 });
    expect(value(client, "level")).toBe(10);
    expect(randomizeParams(client, { amount: 0 })).toEqual([]);
    client.dispose();
  });

  it("resets a selection to its defaults, skipping what is already there", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    randomizeParams(client, { random: () => 0.9 });
    expect(resetParams(client, { group: "osc1" })).toEqual(["osc1.tune", "osc1.wave"]);
    expect(value(client, "osc1.tune")).toBe(0);
    expect(value(client, "osc2.tune")).not.toBe(0);
    expect(resetParams(client)).toEqual(["level", "osc2.tune", "osc2.wave", "cutoff"]);
    expect(resetParams(client)).toEqual([]);
    client.dispose();
  });

  it("copies one group's values to another in order and refuses groups that don't match", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.set("osc1.tune", 7);
    client.set("osc1.wave", 2);
    expect(copyParamValues(client, "osc1", "osc2")).toEqual(["osc2.tune", "osc2.wave"]);
    expect(value(client, "osc2.tune")).toBe(7);
    expect(value(client, "osc2.wave")).toBe(2);
    expect(copyParamValues(client, "osc1", "osc2")).toEqual([]);
    expect(() => copyParamValues(client, "osc1", "filter")).toThrow(
      'groups "osc1" and "filter" hold 2 and 1 editable parameters',
    );
    expect(value(client, "cutoff")).toBe(1000);
    client.dispose();
  });
});
