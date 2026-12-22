// The output spectrum behind a row of 3D knobs, one per parameter. Knobs read parameters
// through refs in useFrame and edit them with gestures (drag up or down; double-click
// resets), so nothing re-renders while audio plays. Keyboard and screen-reader users get a
// visually hidden DOM slider per knob: Tab to one and use the arrow keys, and its 3D knob
// turns and lights up.
import { controlPosition, type ParamSpec } from "@freqlab/nova-core";
import { useParamDrag, useParamRef } from "@freqlab/nova-react";
import { NovaCanvas } from "@freqlab/nova-r3f";
import { useFrame, type ThreeEvent } from "@react-three/fiber";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import * as THREE from "three";

import { params, type ParamKey } from "../nova.generated";
import { Backdrop, SpectrumRing, Stage } from "./Spectrum";

const CONTROLS: ParamSpec[] = Object.values(params).filter((spec) => !spec.bypass && !spec.readonly);
const SWEEP = Math.PI * 1.5;
const SPACING = 1.5;
// As nova-react's knobs: 180 px for the whole travel, a tenth of that with Shift.
const DRAG_RANGE = 180;
const FINE = 0.1;

type TextLabel = { texture: THREE.CanvasTexture; draw: (text: string) => void };

/** A text label drawn into a canvas texture (no font download); `draw` repaints it only
 * when the text changes. */
function createTextLabel(): TextLabel {
  const canvas = document.createElement("canvas");
  canvas.width = 256;
  canvas.height = 64;
  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  let shown = "";
  const draw = (text: string) => {
    if (text === shown) return;
    shown = text;
    const context = canvas.getContext("2d");
    if (!context) return;
    context.clearRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = "#EEEEEC";
    context.font = "500 30px Archivo, system-ui, sans-serif";
    context.textAlign = "center";
    context.textBaseline = "middle";
    context.fillText(text, canvas.width / 2, canvas.height / 2);
    texture.needsUpdate = true;
  };
  return { texture, draw };
}

function Knob3D({ param, x, focused }: { param: ParamKey; x: number; focused: boolean }) {
  const handle = useParamRef(param);
  const pointer = useRef<THREE.Group>(null);
  const drag = useRef<{ y: number; start: number } | undefined>(undefined);
  // One pair of labels for the knob's life (useState, not useMemo: they hold GPU textures).
  const [name] = useState(createTextLabel);
  const [value] = useState(createTextLabel);
  useEffect(() => name.draw(handle.spec.name), [name, handle.spec.name]);
  useEffect(
    () => () => {
      name.texture.dispose();
      value.texture.dispose();
    },
    [name, value],
  );

  useFrame(() => {
    const state = handle.current;
    // Along the control's travel, so an `inverted` parameter turns the way its DOM twin does.
    const position = controlPosition(handle.spec, state.normalized);
    if (pointer.current) pointer.current.rotation.z = SWEEP / 2 - position * SWEEP;
    value.draw(state.text);
  });

  // The gesture always closes: pointer up, cancel, lost capture, or the knob unmounting.
  useEffect(
    () => () => {
      if (!drag.current) return;
      drag.current = undefined;
      handle.end();
    },
    [handle],
  );

  const onDown = (event: ThreeEvent<PointerEvent>) => {
    if (event.button !== 0 || drag.current) return;
    event.stopPropagation();
    (event.target as Element).setPointerCapture?.(event.pointerId);
    drag.current = { y: event.clientY, start: controlPosition(handle.spec, handle.current.normalized) };
    handle.begin();
  };
  const onMove = (event: ThreeEvent<PointerEvent>) => {
    if (!drag.current) return;
    const travel = ((drag.current.y - event.clientY) / DRAG_RANGE) * (event.shiftKey ? FINE : 1);
    handle.setPosition(Math.min(1, Math.max(0, drag.current.start + travel)));
  };
  const onUp = (event: ThreeEvent<PointerEvent>) => {
    if (!drag.current) return;
    (event.target as Element).releasePointerCapture?.(event.pointerId);
    drag.current = undefined;
    handle.end();
  };

  return (
    <group position={[x, 0.2, 3.4]}>
      <mesh
        rotation={[Math.PI / 2, 0, 0]}
        onPointerDown={onDown}
        onPointerMove={onMove}
        onPointerUp={onUp}
        onPointerCancel={onUp}
        onLostPointerCapture={onUp}
        onDoubleClick={() => handle.reset()}
      >
        <cylinderGeometry args={[0.5, 0.55, 0.3, 48]} />
        <meshStandardMaterial color={focused ? "#5D6B82" : "#4A5568"} roughness={0.55} metalness={0.1} />
      </mesh>
      <group ref={pointer} position={[0, 0, 0.16]}>
        <mesh position={[0, 0.32, 0]}>
          <boxGeometry args={[0.06, 0.3, 0.04]} />
          <meshStandardMaterial color="#CA5849" emissive="#3a1712" />
        </mesh>
      </group>
      <mesh position={[0, -0.85, 0]}>
        <planeGeometry args={[1.4, 0.35]} />
        <meshBasicMaterial map={name.texture} transparent />
      </mesh>
      <mesh position={[0, 0.85, 0]}>
        <planeGeometry args={[1.4, 0.35]} />
        <meshBasicMaterial map={value.texture} transparent />
      </mesh>
    </group>
  );
}

/** Visually hidden but focusable and read by screen readers. */
const HIDDEN: CSSProperties = {
  position: "absolute",
  width: 1,
  height: 1,
  overflow: "hidden",
  clipPath: "inset(50%)",
  whiteSpace: "nowrap",
};

/** A knob's keyboard and screen-reader twin: arrows, Page keys, Home/End (useParamDrag). */
function KnobProxy({ spec, onFocus, onBlur }: { spec: ParamSpec; onFocus: () => void; onBlur: () => void }) {
  const drag = useParamDrag(spec.key as ParamKey);
  return (
    <div
      {...drag}
      aria-label={spec.name}
      onFocus={onFocus}
      onBlur={() => {
        drag.onBlur();
        onBlur();
      }}
    />
  );
}

export default function World({ paused = false, onFallback }: { paused?: boolean; onFallback?: () => void }) {
  const first = -((CONTROLS.length - 1) * SPACING) / 2;
  const [focused, setFocused] = useState<string | undefined>(undefined);
  return (
    <>
      <div role="group" aria-label="Controls" style={HIDDEN}>
        {CONTROLS.map((spec) => (
          <KnobProxy
            key={spec.key}
            spec={spec}
            onFocus={() => setFocused(spec.key)}
            onBlur={() => setFocused((current) => (current === spec.key ? undefined : current))}
          />
        ))}
      </div>
      <NovaCanvas
        paused={paused}
        camera={{ position: [0, 2.4, 9], fov: 40 }}
        onFallback={onFallback}
        fallback={<div className="nova-scope-label">3D unavailable: showing the parameter view</div>}
      >
        <Backdrop />
        <group position={[0, 0, -3]}>
          <Stage />
          <SpectrumRing />
        </group>
        {CONTROLS.map((spec, index) => (
          <Knob3D
            key={spec.key}
            param={spec.key as ParamKey}
            x={first + index * SPACING}
            focused={focused === spec.key}
          />
        ))}
      </NovaCanvas>
    </>
  );
}
