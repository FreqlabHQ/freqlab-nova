// A ring of 512 bars driven by the output spectrum. Reads signals and the gain inside
// useFrame, so nothing here re-renders React. The canvas draws on demand: a new spectrum
// or gain draws a frame, and the scene asks for more while its bars are still falling, so
// a silent editor draws nothing.
import { useParamRef, useReducedMotion, useSignal } from "@freqlab/nova-react";
import { NovaCanvas } from "@freqlab/nova-r3f";
import { useFrame } from "@react-three/fiber";
import { useEffect, useRef } from "react";
import * as THREE from "three";

import { Fallback2D } from "./Fallback2D";

const BINS = 512;
const RING_RADIUS = 3;
const BAR_WIDTH = (2 * Math.PI * RING_RADIUS) / BINS;
const MAX_BAR_HEIGHT = 2.6;
const DECAY_PER_SECOND = 2.2;
/** A bar lower than this has fallen all the way. */
const BAR_REST = 1e-3;
/** The longest step a frame takes: the first frame after the canvas slept moves no further. */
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

function SpectrumRing() {
  const spectrum = useSignal("output.spectrum");
  const peak = useSignal("output.peak");
  const gain = useParamRef("gain");
  const mesh = useRef<THREE.InstancedMesh>(null);
  const core = useRef<THREE.Mesh>(null);
  // The bar heights on screen: they jump up with the spectrum and decay smoothly.
  const display = useRef(new Float32Array(BINS));
  const first = useRef(true);
  // The ring's turn and the core's spin are decoration; the bars and the core's size are
  // the signal and keep moving.
  const still = useReducedMotion();

  useEffect(() => {
    const instances = mesh.current;
    if (!instances) return;
    const color = new THREE.Color();
    const high = new THREE.Color(HIGH_BAND_COLOR);
    for (let index = 0; index < BINS; index += 1) {
      // Low bands in text grey, high bands in warm white.
      color.set(LOW_BAND_COLOR).lerp(high, index / BINS);
      instances.setColorAt(index, color);
    }
    if (instances.instanceColor) instances.instanceColor.needsUpdate = true;
  }, []);

  useFrame((state, frameDelta) => {
    const instances = mesh.current;
    if (!instances) return;
    if (first.current) {
      first.current = false;
      console.info(`first scene frame at ${Math.round(performance.now())} ms after navigation start`);
    }
    const delta = Math.min(frameDelta, MAX_STEP);
    const heights = display.current;
    const decay = Math.exp(-DECAY_PER_SECOND * delta);
    let energy = 0;
    let falling = false;
    for (let index = 0; index < BINS; index += 1) {
      const shown = heights[index] ?? 0;
      const fallen = shown * decay;
      const value = Math.max(spectrum.data[index] ?? 0, fallen < BAR_REST ? 0 : fallen);
      if (value < shown) falling = true;
      heights[index] = value;
      energy += value;
      const angle = (index / BINS) * Math.PI * 2;
      const height = 0.04 + value * MAX_BAR_HEIGHT;
      position.set(Math.cos(angle) * RING_RADIUS, height / 2, Math.sin(angle) * RING_RADIUS);
      rotation.setFromAxisAngle(UP, -angle);
      scale.set(BAR_WIDTH * 0.8, height, 0.12);
      matrix.compose(position, rotation, scale);
      instances.setMatrixAt(index, matrix);
    }
    instances.instanceMatrix.needsUpdate = true;
    // The ring turns and the core spins while there are bars, and rest with them: a frame
    // drawn for input over a silent scene (a pointer move) doesn't turn them.
    const spin = !still && energy > 0;
    if (spin) instances.rotation.y += delta * (0.08 + 0.25 * gain.current.normalized);
    if (core.current) {
      const size = 0.4 + (energy / BINS) * 0.4 + Math.min(1, peak.data[0] ?? 0) * 0.3;
      core.current.scale.setScalar(size);
      if (spin) {
        core.current.rotation.x += delta * 0.4;
        core.current.rotation.y += delta * (0.3 + gain.current.normalized);
      }
    }
    if (falling) state.invalidate();
  });

  return (
    <group>
      <instancedMesh ref={mesh} args={[undefined, undefined, BINS]}>
        <boxGeometry args={[1, 1, 1]} />
        <meshStandardMaterial roughness={0.35} metalness={0.15} />
      </instancedMesh>
      <mesh ref={core} position={[0, 1.1, 0]}>
        <icosahedronGeometry args={[1, 1]} />
        <meshStandardMaterial color="#CA5849" emissive="#3a1712" flatShading roughness={0.5} />
      </mesh>
      <mesh rotation={[-Math.PI / 2, 0, 0]}>
        <circleGeometry args={[RING_RADIUS + 0.6, 96]} />
        <meshStandardMaterial color="#1F2632" roughness={0.9} />
      </mesh>
    </group>
  );
}

export default function Scene({ paused = false }: { paused?: boolean }) {
  return (
    <NovaCanvas
      paused={paused}
      className="scene-canvas"
      camera={{ position: [0, 4.2, 7.4], fov: 45 }}
      fallback={<Fallback2D />}
    >
      {/* Scope colours from the Freqlab palette: warm greys, one oxblood centre. */}
      <color attach="background" args={["#161A23"]} />
      <ambientLight intensity={0.45} />
      <directionalLight position={[4, 6, 3]} intensity={1.3} color="#EEEEEC" />
      <pointLight position={[0, 2, 0]} intensity={6} color="#CA5849" />
      <SpectrumRing />
    </NovaCanvas>
  );
}
