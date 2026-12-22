// Editing many parameters at once: reset a group, randomise a patch, copy one group's
// values to another. Every change is an ordinary gesture, so hosts record it as
// automation and the editor's undo history gets one step per parameter.
import type { NovaClient, ParamKey } from "./client";
import { denormalize, type ParamSpec } from "./params";
import type { GeneratedBindings } from "./types";

/** Which parameters a bulk edit touches. With neither field: every editable parameter. */
export type ParamSelection = {
  /** A `[[group]]` id from plugin.toml (`""` is the parameters outside any group). */
  group?: string;
  /** These keys only (also narrowed by `group` when both are given). */
  keys?: readonly string[];
};

/** The parameters a bulk edit may write, in plugin.toml order: not bypass, not read-only
 * outputs, and inside `selection`. Unknown keys throw, as `client.spec` does. */
export function editableParams<B extends GeneratedBindings>(
  client: NovaClient<B>,
  selection: ParamSelection = {},
): ParamSpec[] {
  const all: ParamSpec[] = Object.values(client.bindings.params);
  const wanted = selection.keys ? new Set(selection.keys.map((key) => client.spec(key as ParamKey<B>).key)) : undefined;
  return all.filter(
    (spec) =>
      !spec.bypass &&
      !spec.readonly &&
      (selection.group === undefined || spec.group === selection.group) &&
      (wanted === undefined || wanted.has(spec.key)),
  );
}

/** Whether `value` is already what the parameter holds (a tapered value comes back from
 * its round trip through the control's travel a rounding error away). */
function holds(spec: ParamSpec, current: number | undefined, value: number): boolean {
  return current !== undefined && Math.abs(current - value) <= (spec.max - spec.min) * 1e-9;
}

function setAsGesture<B extends GeneratedBindings>(client: NovaClient<B>, name: string, value: number): void {
  const key = name as ParamKey<B>;
  client.begin(key);
  client.set(key, value);
  client.end(key);
}

/** Sets the selected parameters back to their defaults. Returns the keys it wrote (those
 * already at their default are left alone, so they add no undo step). */
export function resetParams<B extends GeneratedBindings>(
  client: NovaClient<B>,
  selection: ParamSelection = {},
): string[] {
  const params = client.store.getState().params;
  const written: string[] = [];
  for (const spec of editableParams(client, selection)) {
    if (holds(spec, params[spec.key]?.value, spec.default)) continue;
    setAsGesture(client, spec.key, spec.default);
    written.push(spec.key);
  }
  return written;
}

/** What `randomizeParams` touches, how far it moves them, and its source of numbers. */
export type RandomizeOptions = ParamSelection & {
  /** How far each parameter may move from where it is, as a fraction of its travel:
   * 1 (the default) picks anywhere in the range, 0.1 nudges by up to a tenth either way.
   * Stepped parameters (choices, switches, ints) move only when `amount` is 1. */
  amount?: number;
  /** A source of numbers in [0, 1), for repeatable results. Default `Math.random`. */
  random?: () => number;
};

/** Gives the selected parameters random values, evenly spread over each control's travel
 * (so a log-tapered frequency is spread evenly in octaves). Returns the keys it wrote (a
 * parameter that drew the value it already had is left alone). */
export function randomizeParams<B extends GeneratedBindings>(
  client: NovaClient<B>,
  options: RandomizeOptions = {},
): string[] {
  const random = options.random ?? Math.random;
  const amount = Math.min(1, Math.max(0, Number.isFinite(options.amount) ? (options.amount as number) : 1));
  const params = client.store.getState().params;
  const written: string[] = [];
  for (const spec of editableParams(client, options)) {
    const roll = Math.min(Math.max(random(), 0), 1 - Number.EPSILON);
    let value: number;
    if (spec.kind !== "float") {
      if (amount < 1) continue;
      // Each step with the same chance (rounding a position would give the ends half a share).
      value = spec.min + Math.floor(roll * (spec.max - spec.min + 1));
    } else if (amount >= 1) {
      value = denormalize(spec, roll);
    } else if (amount === 0) {
      continue;
    } else {
      const current = params[spec.key]?.normalized ?? 0;
      value = denormalize(spec, Math.min(1, Math.max(0, current + (roll * 2 - 1) * amount)));
    }
    if (holds(spec, params[spec.key]?.value, value)) continue;
    setAsGesture(client, spec.key, value);
    written.push(spec.key);
  }
  return written;
}

/** Copies one group's values to another, pairing their parameters in plugin.toml order
 * (two oscillators, two bands with the same controls). A value outside the target's range
 * is clamped by `client.set`. Throws when the groups don't hold the same number of
 * editable parameters or a pair differs in kind. Returns the keys it wrote. */
export function copyParamValues<B extends GeneratedBindings>(
  client: NovaClient<B>,
  fromGroup: string,
  toGroup: string,
): string[] {
  const from = editableParams(client, { group: fromGroup });
  const to = editableParams(client, { group: toGroup });
  if (from.length !== to.length) {
    throw new Error(`groups "${fromGroup}" and "${toGroup}" hold ${from.length} and ${to.length} editable parameters`);
  }
  from.forEach((spec, index) => {
    const target = to[index] as ParamSpec;
    if (spec.kind !== target.kind)
      throw new Error(`"${spec.key}" is ${spec.kind} but "${target.key}" is ${target.kind}`);
  });
  const params = client.store.getState().params;
  const written: string[] = [];
  from.forEach((spec, index) => {
    const target = to[index] as ParamSpec;
    const value = params[spec.key]?.value;
    if (value === undefined || holds(target, params[target.key]?.value, value)) return;
    setAsGesture(client, target.key, value);
    written.push(target.key);
  });
  return written;
}
