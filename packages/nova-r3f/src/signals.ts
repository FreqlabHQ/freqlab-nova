// Signal data for shaders, updated in the render loop without re-rendering React.
import { signalFrameLength, type RegisteredSignalKey } from "@freqlab/nova-core";
import { useLatest, useNova, useSignal } from "@freqlab/nova-react";
import { useFrame, useThree } from "@react-three/fiber";
import { useEffect, useMemo, useRef, useState } from "react";
import * as THREE from "three";

/**
 * A 1-pixel-high float texture holding a signal's latest values (fft bins, waveform
 * min/max pairs...). Sample it with `texture(tex, vec2(x, 0.5)).r`.
 */
export function useSignalTexture(key: RegisteredSignalKey): THREE.DataTexture {
  const client = useNova();
  const signal = useSignal(key);
  const decl = client.bindings.signals[key];
  const width = Math.max(1, signalFrameLength(decl?.kind ?? "fft", decl?.size ?? 1));
  // Linear filtering of 32-bit float textures is an extension, not core WebGL2; without
  // it the sampler is incomplete and reads 0.
  const floatLinear = useThree((state) => state.gl.extensions.has("OES_texture_float_linear"));
  const target = useMemo(() => {
    const values = new Float32Array(width);
    const texture = new THREE.DataTexture(values, width, 1, THREE.RedFormat, THREE.FloatType);
    const filter = floatLinear ? THREE.LinearFilter : THREE.NearestFilter;
    texture.magFilter = filter;
    texture.minFilter = filter;
    texture.needsUpdate = true;
    return { texture, values };
  }, [width, floatLinear]);
  useEffect(() => () => target.texture.dispose(), [target]);
  // The render loop writes through a ref: three.js objects change outside React's data flow.
  const targetRef = useLatest(target);
  // The frame the current texture holds. A rebuilt texture (another width or filter) starts
  // empty, so the signal's latest frame is copied into it even if no newer one arrives.
  const uploaded = useRef<{ into: THREE.DataTexture | undefined; sequence: number }>({ into: undefined, sequence: 0 });
  useFrame(() => {
    const { texture, values } = targetRef.current;
    const done = uploaded.current;
    if (done.into === texture && done.sequence === signal.sequence) return;
    done.into = texture;
    done.sequence = signal.sequence;
    // `set` clamps nothing: copy only what fits. No view is allocated for a same-size frame.
    const source = signal.data;
    values.set(source.length > values.length ? source.subarray(0, values.length) : source);
    texture.needsUpdate = true;
  });
  return target.texture;
}

/** How close a smoothed uniform must come to its signal's value to land on it. */
const UNIFORM_REST = 1e-4;

/**
 * A `{ value }` uniform holding one value of a signal (by default the first: the level
 * of a peak or rms signal), optionally smoothed: `smoothing` is the fraction kept per
 * 60 Hz frame (0 = none), corrected for the actual frame rate. While it is still
 * gliding it asks an on-demand canvas for frames.
 */
export function useSignalUniform(key: RegisteredSignalKey, index = 0, smoothing = 0): { value: number } {
  const signal = useSignal(key);
  // useState, not useMemo: the uniform must keep its identity for the material's lifetime.
  // The render loop writes its value through a ref, outside React's data flow.
  const [uniform] = useState(() => ({ value: 0 }));
  const live = useRef(uniform);
  useFrame((state, delta) => {
    const target = signal.data[index] ?? 0;
    const keep = smoothing > 0 ? Math.pow(smoothing, delta * 60) : 0;
    const value = live.current.value * keep + target * (1 - keep);
    const resting = Math.abs(value - target) < UNIFORM_REST;
    live.current.value = resting ? target : value;
    if (!resting) state.invalidate();
  });
  return uniform;
}
