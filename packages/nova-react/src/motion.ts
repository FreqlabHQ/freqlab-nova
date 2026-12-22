// The user's reduced-motion setting, for decorative animation.
import { REDUCED_MOTION_QUERY, prefersReducedMotion } from "@freqlab/nova-core";
import { useSyncExternalStore } from "react";

function subscribe(onChange: () => void): () => void {
  if (typeof matchMedia !== "function") return () => undefined;
  const query = matchMedia(REDUCED_MOTION_QUERY);
  query.addEventListener("change", onChange);
  return () => query.removeEventListener("change", onChange);
}

/** True while the user has asked the system for less motion (macOS "Reduce motion",
 * Windows animation effects off). It updates when they change the setting.
 *
 * Use it to calm decorative motion: camera drift, particles, big transitions. Keep meters,
 * spectra and other signal displays moving; they carry information. Nova doesn't change
 * the canvas quality for it. */
export function useReducedMotion(): boolean {
  return useSyncExternalStore(subscribe, prefersReducedMotion, () => false);
}
