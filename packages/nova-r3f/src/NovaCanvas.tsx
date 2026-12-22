// The system's reduced-motion setting doesn't change the quality (a "still" canvas would
// freeze meters); scenes calm their decorative motion with `useReducedMotion`.
import { isSoftwareRenderer, webglRenderer } from "@freqlab/nova-core";
import { useEditorVisible, useLatest, useNova } from "@freqlab/nova-react";
import { Canvas, useThree, type CanvasProps, type RootState } from "@react-three/fiber";
import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import type * as THREE from "three";

import { defaultRedraw, drawMode, frameLoop, invalidateOnChanges, type Redraw } from "./drawing";
import { type QualityMode, useQuality } from "./quality";

/** The GPU a canvas renders with, from {@link NovaCanvasProps}' `onRenderer`. */
export type RendererInfo = {
  /** The driver's name for it (`UNMASKED_RENDERER_WEBGL`). */
  renderer: string;
  /** It rasterizes on the CPU (SwiftShader, llvmpipe, Basic Render Driver). */
  software: boolean;
};

function subscribeToVisibility(onChange: () => void): () => void {
  document.addEventListener("visibilitychange", onChange);
  return () => document.removeEventListener("visibilitychange", onChange);
}
const pageVisible = () => document.visibilityState === "visible";

function usePageVisible(): boolean {
  return useSyncExternalStore(subscribeToVisibility, pageVisible, () => true);
}

/** Draws a frame on mount (shown again, or switched to on-demand drawing), then whenever
 * something new arrives. */
function InvalidateOnChanges({ signals }: { signals: boolean }) {
  const client = useNova();
  const invalidate = useThree((state) => state.invalidate);
  useEffect(() => {
    invalidate();
    return invalidateOnChanges(client, () => invalidate(), { signals });
  }, [client, invalidate, signals]);
  return null;
}

type WebglProbe = { supported: boolean; software: boolean };
let webgl: WebglProbe | undefined;

/** Whether the page gets a WebGL2 context, and whether that context draws on the CPU.
 * Known before the canvas makes its own, as antialiasing is fixed when a context is made.
 * Probed once per page; the probe's context is released at once, since it would count
 * toward the browser's per-page context limit otherwise. */
function probeWebgl(): WebglProbe {
  if (webgl) return webgl;
  try {
    const context = document.createElement("canvas").getContext("webgl2");
    webgl = { supported: Boolean(context), software: context ? isSoftwareRenderer(webglRenderer(context)) : false };
    context?.getExtension("WEBGL_lose_context")?.loseContext();
  } catch {
    webgl = { supported: false, software: false };
  }
  return webgl;
}

/** `Canvas` props, less the `frameloop` and `dpr` it sets itself. */
export type NovaCanvasProps = Omit<CanvasProps, "frameloop" | "dpr" | "onCreated"> & {
  /** Overrides the saved quality mode. */
  quality?: QualityMode;
  /** "changes" draws only when something new arrives (a parameter change, a changed
   * signal frame, a message, input); a scene that is still moving calls
   * `state.invalidate()` from `useFrame`. "always" draws every display frame. Default:
   * the client's `frameloop`. */
  redraw?: Redraw;
  /** Shown when WebGL2 is unavailable or the context is lost. */
  fallback?: ReactNode;
  onCreated?: (state: RootState) => void;
  /** Called when the context is lost; the count is for diagnostics. */
  onContextLost?: (losses: number) => void;
  /** Called when the fallback shows (no WebGL2, or the context was lost), e.g. to switch
   * to the parameter view. */
  onFallback?: () => void;
  /** Stops rendering without unmounting. */
  paused?: boolean;
  /** Called once the context exists, with the GPU it runs on. A software renderer makes
   * the canvas use the "reduced" mode unless `quality` is set. */
  onRenderer?: (info: RendererInfo) => void;
  children: ReactNode;
};

/** A React Three Fiber `Canvas` for a plugin editor: it stops drawing while the editor or
 * page is hidden, follows the quality mode, and shows `fallback` without WebGL2 or while
 * the context is lost. */
export function NovaCanvas({
  quality,
  redraw,
  fallback = null,
  onCreated,
  onContextLost,
  onFallback,
  onRenderer,
  paused = false,
  gl,
  children,
  ...props
}: NovaCanvasProps) {
  const client = useNova();
  const editorVisible = useEditorVisible();
  const pageVisible = usePageVisible();
  const [savedQuality] = useQuality();
  const [{ supported, software }] = useState(probeWebgl);
  const mode = drawMode(quality, savedQuality, software);
  const [contextLost, setContextLost] = useState(false);
  const losses = useRef(0);
  const renderer = useRef<THREE.WebGLRenderer | undefined>(undefined);
  // The latest callbacks, so listeners added once don't call stale ones.
  const callbacks = useLatest({ onCreated, onContextLost, onFallback, onRenderer });
  const listeners = useRef<(() => void) | undefined>(undefined);
  useEffect(() => () => listeners.current?.(), []);
  const showingFallback = !supported || contextLost;
  useEffect(() => {
    if (showingFallback) callbacks.current.onFallback?.();
  }, [showingFallback, callbacks]);

  // Free the GPU context when the page unloads (editor closed): dispose the renderer and
  // give the context back now, not at garbage collection (browsers cap live contexts).
  useEffect(() => {
    const release = () => {
      renderer.current?.dispose();
      renderer.current?.forceContextLoss();
    };
    window.addEventListener("pagehide", release);
    return () => window.removeEventListener("pagehide", release);
  }, []);

  if (!supported) return <>{fallback}</>;

  const frameloop = frameLoop(
    editorVisible && pageVisible && !contextLost && !paused,
    mode,
    redraw ?? defaultRedraw(client.frameloop),
  );

  const created = (state: RootState) => {
    renderer.current = state.gl;
    const canvas = state.gl.domElement;
    const name = webglRenderer(state.gl.getContext());
    const info = { renderer: name, software: isSoftwareRenderer(name) };
    console.info(`WebGL renderer: ${name}${info.software ? " (software: drawing reduced)" : ""}`);
    callbacks.current.onRenderer?.(info);
    const lost = (event: Event) => {
      // preventDefault tells the browser the page will restore the context.
      event.preventDefault();
      losses.current += 1;
      console.warn("WebGL context lost; showing the fallback view");
      callbacks.current.onContextLost?.(losses.current);
      setContextLost(true);
    };
    // three.js rebuilds its GPU state on restore, so the same canvas keeps going. (A
    // remount would dispose the old renderer, which forces a second context loss.)
    const restored = () => {
      console.info("WebGL context restored");
      setContextLost(false);
    };
    listeners.current?.();
    canvas.addEventListener("webglcontextlost", lost);
    canvas.addEventListener("webglcontextrestored", restored);
    listeners.current = () => {
      canvas.removeEventListener("webglcontextlost", lost);
      canvas.removeEventListener("webglcontextrestored", restored);
    };
    callbacks.current.onCreated?.(state);
  };

  return (
    <>
      <Canvas
        {...props}
        frameloop={frameloop}
        dpr={mode === "full" ? [1, 2] : 1}
        // Antialiasing is fixed when the context is created: the mode at mount decides it
        // (never on for a software renderer, where it costs the most); later changes
        // adjust the pixel ratio and frame loop only.
        gl={gl ?? { antialias: mode === "full", powerPreference: "default" }}
        onCreated={created}
      >
        {frameloop === "demand" && <InvalidateOnChanges signals={mode !== "still"} />}
        {children}
      </Canvas>
      {contextLost && fallback}
    </>
  );
}
