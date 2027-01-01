import { reportAs } from "@freqlab/nova-core";
import { useStore } from "zustand";

import { useNova } from "./context";
import { withClass } from "./class-name";

/** The zooms `ZoomMenu` offers by default. */
export const ZOOM_STEPS: readonly number[] = [0.75, 1, 1.25, 1.5, 2];

/**
 * A zoom picker for the top bar: the editor drawn at 75–200 % (`setUserScale`), the window
 * resized to match, and the choice saved with the session. `steps` are scales (0.5–3). A
 * saved zoom that isn't one of them is listed too, so the menu always shows the real one.
 */
export function ZoomMenu({ steps = ZOOM_STEPS, className }: { steps?: readonly number[]; className?: string }) {
  const client = useNova();
  const scale = useStore(client.store, (s) => s.userScale);
  const options = steps.includes(scale) ? steps : [...steps, scale].sort((a, b) => a - b);
  return (
    <select
      className={withClass("nova-zoom", className)}
      aria-label="Zoom"
      title="Zoom"
      value={String(scale)}
      onChange={(event) => void client.setUserScale(Number(event.target.value)).catch(reportAs("zooming the editor"))}
    >
      {options.map((step) => (
        <option key={step} value={String(step)}>
          {Math.round(step * 100)}%
        </option>
      ))}
    </select>
  );
}
