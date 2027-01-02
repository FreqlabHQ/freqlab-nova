// Echoes travelling through space. Each transient in the input launches a pulse from the
// centre; its echoes appear one delay time apart, alternate sides by the spread, fade by
// the feedback, and drift away into the distance tinted by the damping. Everything is read
// in useFrame from signal buffers and parameter refs, so nothing re-renders React.
import { useParamRef, useReducedMotion, useSignal } from "@freqlab/nova-react";
import { NovaCanvas } from "@freqlab/nova-r3f";
import { useFrame, useThree } from "@react-three/fiber";
import { useEffect, useRef, useState } from "react";
import * as THREE from "three";

const MAX_EMISSIONS = 12;
const MAX_ECHOES = 10;
const STAR_COUNT = 1400;
const HORIZON_BINS = 256;
const WARM_WHITE = new THREE.Color("#EEEEEC");
const OXBLOOD = new THREE.Color("#CA5849");
const TRAVEL_SPEED = 2.2; // world units per second
const DEPTH_STEP = 0.9; // extra distance per repeat
const ECHO_LIFETIME = 8; // seconds an echo stays visible
const INSTANCES = MAX_EMISSIONS * MAX_ECHOES;

// Scratch objects for composing instances. Frame callbacks run one at a time, so sharing
// them is safe, and nothing is allocated per frame.
const matrix = new THREE.Matrix4();
const position = new THREE.Vector3();
const scale = new THREE.Vector3();
const quaternion = new THREE.Quaternion();
const color = new THREE.Color();

type Emission = { born: number; strength: number };

// The star field's depth: stars start between STAR_FAR and the source, drift toward the
// camera, and come back in at the far end once they pass STAR_NEAR.
const STAR_FAR = -60;
const STAR_NEAR = 6;
const STAR_DEPTH = STAR_NEAR - STAR_FAR;

function Stars() {
  const time = useParamRef("time");
  const field = useRef<THREE.Group>(null);
  // Random once per mount (useState, not useMemo: the field must not be regenerated).
  const [geometry] = useState(() => {
    const positions = new Float32Array(STAR_COUNT * 3);
    for (let i = 0; i < STAR_COUNT; i += 1) {
      positions[i * 3] = (Math.random() - 0.5) * 30;
      positions[i * 3 + 1] = (Math.random() - 0.5) * 18;
      positions[i * 3 + 2] = Math.random() * STAR_FAR;
    }
    return new THREE.BufferGeometry().setAttribute("position", new THREE.BufferAttribute(positions, 3));
  });
  useEffect(() => () => geometry.dispose(), [geometry]);
  // The drift is decoration: the stars stand still for a user who asked for less motion.
  const still = useReducedMotion();
  useFrame((_, delta) => {
    if (!field.current || still) return;
    // Shorter delays feel faster.
    const speed = 0.6 + 600 / Math.max(60, time.current.value);
    field.current.position.z = (field.current.position.z + delta * speed) % STAR_DEPTH;
  });
  // The field moves as one object: no vertex is rewritten or uploaded per frame. A second
  // copy one depth behind fills in as the first passes the camera, so each star seems to
  // wrap around. Only one of a star's two copies is ever seen: the other is either behind
  // the camera or past where the fog ends.
  return (
    <group ref={field}>
      {[0, -STAR_DEPTH].map((z) => (
        <points key={z} geometry={geometry} position-z={z}>
          <pointsMaterial size={0.05} color="#ABB0BA" transparent opacity={0.6} sizeAttenuation />
        </points>
      ))}
    </group>
  );
}

function Echoes() {
  const inputPeak = useSignal("input.peak");
  const time = useParamRef("time");
  const feedback = useParamRef("feedback");
  const mix = useParamRef("mix");
  const spread = useParamRef("spread");
  const damping = useParamRef("damping");
  const drift = useParamRef("drift");
  const mesh = useRef<THREE.InstancedMesh>(null);
  const emissions = useRef<Emission[]>([]);
  const envelope = useRef({ smooth: 0, lastSpawn: -1, lastSequence: 0 });

  useFrame((state) => {
    const instances = mesh.current;
    if (!instances) return;
    const now = state.clock.elapsedTime;

    // Onset detection on the input peak: a jump well above its recent level.
    const env = envelope.current;
    if (inputPeak.sequence !== env.lastSequence) {
      env.lastSequence = inputPeak.sequence;
      const peak = inputPeak.data[0] ?? 0;
      if (peak > Math.max(0.12, env.smooth * 1.6) && now - env.lastSpawn > 0.09) {
        env.lastSpawn = now;
        emissions.current.push({ born: now, strength: Math.min(1, peak) });
        if (emissions.current.length > MAX_EMISSIONS) emissions.current.shift();
      }
      env.smooth = env.smooth * 0.85 + peak * 0.15;
    }

    const delaySeconds = Math.max(0.02, time.current.value / 1000);
    const fb = feedback.current.value;
    const wet = 0.25 + 0.75 * mix.current.value;
    const side = spread.current.value;
    // Darker damping pulls repeats from warm white towards oxblood (Freqlab palette).
    const tone = 1 - damping.current.normalized;
    const wobble = drift.current.value;
    let instance = 0;
    for (const emission of emissions.current) {
      for (let k = 0; k < MAX_ECHOES; k += 1) {
        const appear = emission.born + k * delaySeconds;
        const age = now - appear;
        const amplitude = emission.strength * fb ** k * (k === 0 ? 1 : wet);
        if (age < 0 || amplitude < 0.015 || age > ECHO_LIFETIME) continue;
        const direction = k === 0 ? 0 : k % 2 === 1 ? 1 : -1;
        // Echoes fan outward as they travel: ping-pong repeats swing to their side.
        const reach = 0.5 + age * 0.45 + k * 0.15;
        position.set(
          direction * side * reach + Math.sin(now * 1.3 + k) * wobble * 0.3,
          0.15 * k * (k % 3 === 0 ? 1 : -0.5) + Math.sin(now * 0.9 + k * 1.7) * 0.25 * wobble,
          -0.8 - age * TRAVEL_SPEED - k * DEPTH_STEP,
        );
        const fade = Math.max(0, 1 - age / ECHO_LIFETIME);
        const size = (0.07 + amplitude * 0.36) * (0.6 + 0.4 * fade) * (k === 0 ? 0.75 : 1);
        scale.set(size, size, size);
        matrix.compose(position, quaternion, scale);
        instances.setMatrixAt(instance, matrix);
        color.copy(WARM_WHITE).lerp(OXBLOOD, Math.min(1, tone * (0.4 + 0.15 * k)));
        color.multiplyScalar(0.4 + 0.6 * amplitude * fade);
        instances.setColorAt(instance, color);
        instance += 1;
      }
    }
    for (let i = instance; i < INSTANCES; i += 1) {
      scale.set(0, 0, 0);
      matrix.compose(position.set(0, 0, -100), quaternion, scale);
      instances.setMatrixAt(i, matrix);
    }
    instances.count = INSTANCES;
    instances.instanceMatrix.needsUpdate = true;
    if (instances.instanceColor) instances.instanceColor.needsUpdate = true;
    // Drop old emissions with no visible echoes left (oldest first, without allocating).
    const list = emissions.current;
    while (list[0] && now - list[0].born >= ECHO_LIFETIME + MAX_ECHOES * delaySeconds) list.shift();
  });

  return (
    <instancedMesh ref={mesh} args={[undefined, undefined, INSTANCES]}>
      <sphereGeometry args={[1, 18, 12]} />
      <meshBasicMaterial
        toneMapped={false}
        transparent
        opacity={0.85}
        blending={THREE.AdditiveBlending}
        depthWrite={false}
      />
    </instancedMesh>
  );
}

function SourceRing() {
  const rms = useSignal("output.rms");
  const ring = useRef<THREE.Mesh>(null);
  const still = useReducedMotion();
  useFrame((_, delta) => {
    if (!ring.current) return;
    const level = Math.min(1, (rms.data[0] ?? 0) * 3);
    const target = 0.55 + level * 0.5;
    const current = ring.current.scale.x;
    ring.current.scale.setScalar(current + (target - current) * Math.min(1, delta * 12));
    // It turns while there is sound: a frame drawn for input over silence doesn't turn it.
    if (!still && level > 0) ring.current.rotation.z += delta * 0.4;
  });
  return (
    <mesh ref={ring}>
      <torusGeometry args={[1, 0.035, 12, 96]} />
      <meshBasicMaterial color="#EEEEEC" toneMapped={false} />
    </mesh>
  );
}

function SpectrumHorizon() {
  const spectrum = useSignal("output.spectrum");
  const horizon = useRef<THREE.Line>(null);
  const [line] = useState(() => {
    // x and z are fixed; only the heights (y) change.
    const positions = new Float32Array(HORIZON_BINS * 3);
    for (let i = 0; i < HORIZON_BINS; i += 1) {
      positions[i * 3] = (i / (HORIZON_BINS - 1) - 0.5) * 24;
      positions[i * 3 + 2] = -18;
    }
    const geometry = new THREE.BufferGeometry().setAttribute("position", new THREE.BufferAttribute(positions, 3));
    const material = new THREE.LineBasicMaterial({ color: "#454E5F", transparent: true, opacity: 0.9 });
    return new THREE.Line(geometry, material);
  });
  useFrame(() => {
    const vertices = horizon.current?.geometry.getAttribute("position");
    if (!vertices) return;
    for (let i = 0; i < HORIZON_BINS; i += 1) vertices.setY(i, -2.6 + (spectrum.data[i] ?? 0) * 2.2);
    vertices.needsUpdate = true;
  });
  // R3F never disposes a <primitive>: free its GPU buffers ourselves.
  useEffect(
    () => () => {
      line.geometry.dispose();
      line.material.dispose();
    },
    [line],
  );
  return <primitive ref={horizon} object={line} />;
}

function FallbackView() {
  return <div className="nova-scope-label fallback">WebGL is unavailable: the controls still work.</div>;
}

export default function EchoScene({ paused = false }: { paused?: boolean }) {
  return (
    <NovaCanvas
      paused={paused}
      className="scene-canvas"
      camera={{ position: [3.2, 1.8, 4.2], fov: 50 }}
      fallback={<FallbackView />}
    >
      <color attach="background" args={["#161A23"]} />
      <fog attach="fog" args={["#161A23", 8, 40]} />
      <LookAt />
      <Stars />
      <SourceRing />
      <Echoes />
      <SpectrumHorizon />
      <FirstFrameLog />
    </NovaCanvas>
  );
}

/** Looks past the source down the path the echoes travel, so they trail away. */
function LookAt() {
  const camera = useThree((state) => state.camera);
  useEffect(() => {
    camera.lookAt(-0.6, -0.2, -5);
  }, [camera]);
  return null;
}

/** Logs when the first frame renders (load time, for testers reading the log). */
function FirstFrameLog() {
  const logged = useRef(false);
  useFrame(() => {
    if (logged.current) return;
    logged.current = true;
    console.info(`first scene frame at ${Math.round(performance.now())} ms after navigation start`);
  });
  return null;
}
