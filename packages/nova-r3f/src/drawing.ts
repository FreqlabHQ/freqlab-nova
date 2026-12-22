// How a canvas draws, without React or three.js.
import type { Frameloop, NovaClient } from "@freqlab/nova-core";

import type { QualityMode } from "./quality";

/** When a canvas draws: every display frame, or only on changes and `invalidate()`. */
export type Redraw = "always" | "changes";

/** The redraw a canvas uses when it doesn't name one: the client's frame loop's. */
export function defaultRedraw(frameloop: Frameloop): Redraw {
  return frameloop === "always" ? "always" : "changes";
}

/** What the canvas's frame loop does: nothing while it isn't shown, a frame per change in
 * the "still" mode or when the scene asked for that, every frame otherwise. */
export function frameLoop(
  running: boolean,
  mode: QualityMode,
  redraw: Redraw = "always",
): "never" | "demand" | "always" {
  if (!running) return "never";
  return mode === "still" || redraw === "changes" ? "demand" : "always";
}

/** The mode a canvas draws in: the one asked for, else the saved one, taken down from
 * "full" on a CPU renderer (full quality there costs the host's CPU). */
export function drawMode(asked: QualityMode | undefined, saved: QualityMode, software: boolean): QualityMode {
  return asked ?? (software && saved === "full" ? "reduced" : saved);
}

/**
 * Calls `invalidate` when the scene has something new to show: whatever wakes the
 * client's frame loop (`onFrameRequest`: parameters, changed signal frames, messages,
 * input) or, without `signals` (the still mode), a parameter change only. Returns the
 * function that stops it.
 */
export function invalidateOnChanges(
  client: Pick<NovaClient, "store" | "onFrameRequest">,
  invalidate: () => void,
  { signals }: { signals: boolean },
): () => void {
  if (signals) return client.onFrameRequest(invalidate);
  return client.store.subscribe((state, previous) => {
    if (state.params !== previous.params) invalidate();
  });
}
