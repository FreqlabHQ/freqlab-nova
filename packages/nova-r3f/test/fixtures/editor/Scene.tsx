import { NovaCanvas } from "../../../src";

export default function Scene() {
  return (
    <NovaCanvas>
      <mesh>
        <boxGeometry />
        <meshBasicMaterial />
      </mesh>
    </NovaCanvas>
  );
}
