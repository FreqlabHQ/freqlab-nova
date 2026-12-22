// With no WebGL2, or after a context loss, NovaCanvas shows the fallback until the
// context comes back.
import { NovaCanvas } from "@freqlab/nova-r3f";

import { Backdrop, SpectrumRing, Stage } from "./Spectrum";

export default function Scene({ paused = false }: { paused?: boolean }) {
  return (
    <NovaCanvas
      paused={paused}
      camera={{ position: [0, 4.2, 7.4], fov: 45 }}
      fallback={<div className="nova-scope-label">3D unavailable</div>}
    >
      <Backdrop />
      <Stage />
      <SpectrumRing />
    </NovaCanvas>
  );
}
