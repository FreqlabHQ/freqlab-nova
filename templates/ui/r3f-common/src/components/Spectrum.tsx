// A ring of bars driven by the output spectrum. Everything happens in useFrame on typed
// buffers, so audio never re-renders React. The canvas draws on demand: a new spectrum
// draws a frame, and the ring asks for more while its bars fall, so a silent editor draws
// nothing.
import { useReducedMotion, useSignal } from "@freqlab/nova-react";
import { useFrame } from "@react-three/fiber";
import { useEffect, useRef } from "react";
import * as THREE from "three";

const RADIUS = 3;
const MAX_HEIGHT = 2.4;
const DECAY_PER_SECOND = 2.2;
/** A bar lower than this has fallen all the way. */
const BAR_REST = 1e-3;
/** Longest frame step in seconds, so the first frame after the canvas slept doesn't jump. */
const MAX_STEP = 0.1;
const LOW_BAND_COLOR = "#ABB0BA";
const HIGH_BAND_COLOR = "#EEEEEC";

// Scratch objects for composing instance matrices. Frame callbacks run one at a time, so
// sharing them is safe, and nothing is allocated per frame.
const matrix = new THREE.Matrix4();
const position = new THREE.Vector3();
const rotation = new THREE.Quaternion();
const scale = new THREE.Vector3();
const UP = new THREE.Vector3(0, 1, 0);

export function SpectrumRing({ bins = 256 }: { bins?: number }) {
  const spectrum = useSignal("output.spectrum");
  const mesh = useRef<THREE.InstancedMesh>(null);
  // Bars jump up with the spectrum and decay smoothly.
  const heights = useRef(new Float32Array(0));
  // Reduced motion stops the ring's turn; the bars are the signal and keep moving.
  const still = useReducedMotion();

  useEffect(() => {
    const instances = mesh.current;
    if (!instances) return;
    const color = new THREE.Color();
    const high = new THREE.Color(HIGH_BAND_COLOR);
    for (let index = 0; index < bins; index += 1) {
      color.set(LOW_BAND_COLOR).lerp(high, index / bins);
      instances.setColorAt(index, color);
    }
    if (instances.instanceColor) instances.instanceColor.needsUpdate = true;
  }, [bins]);

  useFrame((state, frameDelta) => {
    const instances = mesh.current;
    if (!instances) return;
    if (heights.current.length !== bins) heights.current = new Float32Array(bins);
    const delta = Math.min(frameDelta, MAX_STEP);
    const shown = heights.current;
    const decay = Math.exp(-DECAY_PER_SECOND * delta);
    const width = ((2 * Math.PI * RADIUS) / bins) * 0.8;
    let falling = false;
    let raised = false;
    for (let index = 0; index < bins; index += 1) {
      const previous = shown[index] ?? 0;
      const fallen = previous * decay;
      const value = Math.max(spectrum.data[index] ?? 0, fallen < BAR_REST ? 0 : fallen);
      if (value < previous) falling = true;
      if (value > 0) raised = true;
      shown[index] = value;
      const angle = (index / bins) * Math.PI * 2;
      const height = 0.04 + value * MAX_HEIGHT;
      position.set(Math.cos(angle) * RADIUS, height / 2, Math.sin(angle) * RADIUS);
      rotation.setFromAxisAngle(UP, -angle);
      scale.set(width, height, 0.12);
      matrix.compose(position, rotation, scale);
      instances.setMatrixAt(index, matrix);
    }
    instances.instanceMatrix.needsUpdate = true;
    // The ring turns while there are bars, and rests with them: a frame drawn for input
    // over a silent scene (a pointer move) doesn't turn it.
    if (!still && raised) instances.rotation.y += delta * 0.1;
    if (falling) state.invalidate();
  });

  return (
    <instancedMesh ref={mesh} args={[undefined, undefined, bins]}>
      <boxGeometry args={[1, 1, 1]} />
      <meshStandardMaterial roughness={0.35} metalness={0.15} />
    </instancedMesh>
  );
}

/** The scene's background. `attach` sets it on the parent, so this goes directly under
 * the canvas (inside a group it would set nothing). */
export function Backdrop() {
  return <color attach="background" args={["#161A23"]} />;
}

/** Lights and floor. */
export function Stage() {
  return (
    <>
      <ambientLight intensity={0.45} />
      <directionalLight position={[4, 6, 3]} intensity={1.3} color="#EEEEEC" />
      <pointLight position={[0, 2, 0]} intensity={6} color="#CA5849" />
      <mesh rotation={[-Math.PI / 2, 0, 0]}>
        <circleGeometry args={[RADIUS + 0.6, 96]} />
        <meshStandardMaterial color="#1F2632" roughness={0.9} />
      </mesh>
    </>
  );
}
