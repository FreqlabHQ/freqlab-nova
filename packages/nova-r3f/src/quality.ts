/**
 * The quality setting. This entry reaches neither React Three Fiber nor three.js, so a DOM
 * control can use it and paint before the scene's chunk loads.
 *
 * @module
 */
import { useEditorState } from "@freqlab/nova-react";

/** How a `NovaCanvas` draws: "full" at up to two device pixels per CSS pixel, with
 * antialiasing; "reduced" at one, without; "still" as "reduced", drawing a frame only when
 * a parameter changes or the scene calls `invalidate()`. */
export type QualityMode = "full" | "reduced" | "still";

const MODES: readonly unknown[] = ["full", "reduced", "still"] satisfies QualityMode[];

/** A saved mode, if this version has it. */
const asQualityMode = (saved: unknown) => (MODES.includes(saved) ? (saved as QualityMode) : undefined);

/** The editor's quality mode, saved with the session; "full" until the user picks one. */
export function useQuality(): [QualityMode, (mode: QualityMode) => void] {
  return useEditorState<QualityMode>("quality", "full", asQualityMode);
}
