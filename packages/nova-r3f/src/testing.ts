/**
 * Tools for trying a scene's failure handling.
 *
 * No three.js here, so a diagnostics panel can import it into the editor's first chunk.
 *
 * @module
 */

/** Forces a context loss on the first canvas and restores it later, for testing recovery. */
export function simulateContextLoss(restoreAfterMs = 1500): boolean {
  const canvas = document.querySelector("canvas");
  const extension = canvas?.getContext("webgl2")?.getExtension("WEBGL_lose_context");
  if (!extension) return false;
  extension.loseContext();
  window.setTimeout(() => extension.restoreContext(), restoreAfterMs);
  return true;
}
