// The chain's steps as the rack changes them: where a slot is, the chain without it, and
// the chain with it put somewhere. The rack does the same on its side; the strip works
// out where its move buttons send a slot, and the in-memory rack keeps its chain.
import type { ChainPosition, SlotId, Step } from "./types";

/** Where a slot is: a step of its own, or a place in a split's lane. */
export type SlotPlace = { step: number } | { split: number; lane: number; index: number };

/** Where `slot` is in `steps`, or `null` when it isn't in the chain. */
export function locate(steps: readonly Step[], slot: SlotId): SlotPlace | null {
  for (const [step, each] of steps.entries()) {
    if ("slot" in each) {
      if (each.slot === slot) return { step };
      continue;
    }
    for (const [lane, slots] of each.split.entries()) {
      const index = slots.indexOf(slot);
      if (index >= 0) return { split: step, lane, index };
    }
  }
  return null;
}

/** Every slot in chain order, lanes in order. */
export function chainSlots(steps: readonly Step[]): SlotId[] {
  return steps.flatMap((step) => ("slot" in step ? [step.slot] : step.split.flat()));
}

/** The chain without `slot`: a lane left empty goes, and a split left with one lane
 * becomes that lane's steps. */
export function withoutSlot(steps: readonly Step[], slot: SlotId): Step[] {
  const place = locate(steps, slot);
  if (!place) return [...steps];
  if ("step" in place) return steps.filter((_, index) => index !== place.step);
  const split = steps[place.split];
  if (!split || "slot" in split) return [...steps];
  const lanes = split.split.map((lane) => lane.filter((each) => each !== slot)).filter((lane) => lane.length > 0);
  const replaced: Step[] = lanes.length < 2 ? lanes.flat().map((each) => ({ slot: each })) : [{ split: lanes }];
  return [...steps.slice(0, place.split), ...replaced, ...steps.slice(place.split + 1)];
}

/** The chain with `slot` put at `at`, or `null` when there is no such place (or the slot
 * is in it already). */
export function withSlot(steps: readonly Step[], slot: SlotId, at: ChainPosition): Step[] | null {
  if (locate(steps, slot)) return null;
  if ("step" in at) {
    if (at.step < 0 || at.step > steps.length) return null;
    return [...steps.slice(0, at.step), { slot }, ...steps.slice(at.step)];
  }
  if ("lane" in at) {
    const { split, lane, index } = at.lane;
    const step = steps[split];
    if (!step || "slot" in step) return null;
    const lanes = step.split.map((each) => [...each]);
    if (lane === lanes.length && index === 0) lanes.push([slot]);
    else {
      const target = lanes[lane];
      if (!target || index < 0 || index > target.length) return null;
      target.splice(index, 0, slot);
    }
    return steps.map((each, position) => (position === split ? { split: lanes } : each));
  }
  // A lane of its own just after the other slot's lane, or just before it.
  const after = "parallelTo" in at;
  const other = "parallelTo" in at ? at.parallelTo : at.parallelBefore;
  const beside = locate(steps, other);
  if (!beside) return null;
  const index = "step" in beside ? beside.step : beside.split;
  const step = steps[index];
  if (!step) return null;
  let split: Step;
  if ("slot" in step) split = { split: after ? [[step.slot], [slot]] : [[slot], [step.slot]] };
  else {
    const lane = "lane" in beside ? beside.lane : 0;
    const lanes = step.split.map((each) => [...each]);
    lanes.splice(lane + (after ? 1 : 0), 0, [slot]);
    split = { split: lanes };
  }
  return steps.map((each, position) => (position === index ? split : each));
}

/**
 * Where moving `slot` one place earlier or later takes it, as a place in the chain without
 * it (what `moveSlot` takes); `null` at the chain's start or end. A slot that is a step of
 * its own moves past the step beside it, a whole split included. A slot in a lane moves
 * along its lane, and out of the split from either end of it.
 */
export function moveTarget(steps: readonly Step[], slot: SlotId, direction: "earlier" | "later"): ChainPosition | null {
  const place = locate(steps, slot);
  if (!place) return null;
  if ("step" in place) {
    if (direction === "earlier") return place.step > 0 ? { step: place.step - 1 } : null;
    return place.step < steps.length - 1 ? { step: place.step + 1 } : null;
  }
  const split = steps[place.split];
  if (!split || "slot" in split) return null;
  const lane = split.split[place.lane] ?? [];
  if (direction === "earlier") {
    return place.index > 0
      ? { lane: { split: place.split, lane: place.lane, index: place.index - 1 } }
      : { step: place.split };
  }
  if (place.index < lane.length - 1) {
    return { lane: { split: place.split, lane: place.lane, index: place.index + 1 } };
  }
  // Out past the split, whose steps may have changed shape without the slot.
  const without = withoutSlot(steps, slot);
  return { step: place.split + (without.length - steps.length) + 1 };
}

/** Where on a slot a dragged one is dropped: before or after it, or in a lane of its own
 * above or below the slot's; or before or after the whole step it is in (a split's frame,
 * or the gap between two steps). */
export type DropSide = "before" | "after" | "above" | "below" | "stepBefore" | "stepAfter";

/**
 * Where dropping `slot` on `target` (at `side`), or at the chain's end, puts it, as a place
 * in the chain without it (what `moveSlot` takes); `null` when the drop changes nothing
 * (onto itself, or where it is already) or `target` isn't in the chain.
 */
export function dropTarget(
  steps: readonly Step[],
  slot: SlotId,
  target: SlotId | "end",
  side: DropSide = "before",
): ChainPosition | null {
  if (target === slot) return null;
  const without = withoutSlot(steps, slot);
  let to: ChainPosition;
  if (target === "end") to = { step: without.length };
  else {
    const place = locate(without, target);
    if (!place) return null;
    const after = side === "after" || side === "stepAfter" ? 1 : 0;
    if (side === "stepBefore" || side === "stepAfter")
      to = { step: ("step" in place ? place.step : place.split) + after };
    else if (side === "above") to = { parallelBefore: target };
    else if (side === "below") to = { parallelTo: target };
    else if ("step" in place) to = { step: place.step + after };
    else to = { lane: { split: place.split, lane: place.lane, index: place.index + after } };
  }
  const moved = withSlot(without, slot, to);
  return moved && JSON.stringify(moved) !== JSON.stringify(steps) ? to : null;
}

/** The slots that start the chain: its first step's slot, or the first of each lane of a
 * split there. */
export function heads(steps: readonly Step[]): SlotId[] {
  const first = steps[0];
  if (!first) return [];
  return "slot" in first ? [first.slot] : first.split.flatMap((lane) => lane.slice(0, 1));
}

/** Whether moving `slot` to `to` keeps every one of `sources` starting the chain, as an
 * instrument rack needs (an instrument further along would take the audio before it and
 * drop it). A place that doesn't exist is left for the rack to refuse. */
export function keepsSourcesFirst(
  steps: readonly Step[],
  slot: SlotId,
  to: ChainPosition,
  sources: ReadonlySet<SlotId>,
): boolean {
  const moved = withSlot(withoutSlot(steps, slot), slot, to);
  if (!moved) return true;
  const first = heads(moved);
  return [...sources].every((source) => first.includes(source));
}

/**
 * Where moving `slot`, in a split, up or down a lane takes it: a lane of its own just above
 * the lane above its own, or just below the lane below; `null` outside a split or at its
 * top or bottom. As a place in the chain without it (what `moveSlot` takes).
 */
export function laneTarget(steps: readonly Step[], slot: SlotId, direction: "up" | "down"): ChainPosition | null {
  const place = locate(steps, slot);
  if (!place || "step" in place) return null;
  const split = steps[place.split];
  if (!split || "slot" in split) return null;
  const neighbour = split.split[place.lane + (direction === "up" ? -1 : 1)]?.[0];
  if (neighbour === undefined) return null;
  return direction === "up" ? { parallelBefore: neighbour } : { parallelTo: neighbour };
}
