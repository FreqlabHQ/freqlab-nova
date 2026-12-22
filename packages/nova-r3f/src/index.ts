/**
 * React Three Fiber support for Nova editors.
 *
 * Import it only from r3f-hybrid and r3f-full UIs (lazily, so the DOM controls load
 * first). What a DOM control needs is in entries that don't reach three.js:
 * "@freqlab/nova-r3f/quality" (the quality setting) and "@freqlab/nova-r3f/testing".
 *
 * @module
 */
export type { Redraw } from "./drawing";
export { NovaCanvas, type NovaCanvasProps, type RendererInfo } from "./NovaCanvas";
export type { QualityMode } from "./quality";
export { useSignalTexture, useSignalUniform } from "./signals";
