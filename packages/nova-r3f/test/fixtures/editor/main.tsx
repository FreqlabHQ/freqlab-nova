// A React Three Fiber editor as a project's main.tsx would write it, for the bundle test:
// a quality switch among the DOM controls, and the scene in a chunk of its own.
import type { GeneratedBindings } from "@freqlab/nova-core";
import { mountNovaEditor } from "@freqlab/nova-react";
import { lazy, Suspense } from "react";

import { useQuality } from "../../../src/quality";

const Scene = lazy(() => import("./Scene"));

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.bundle-r3f",
    name: "Bundle",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "r3f-hybrid", size: [400, 300], allowedOrigins: [] },
  },
  params: {},
  signals: {},
};

function App() {
  const [quality, setQuality] = useQuality();
  return (
    <>
      <button type="button" onClick={() => setQuality(quality === "still" ? "full" : "still")}>
        {quality}
      </button>
      <Suspense fallback={null}>
        <Scene />
      </Suspense>
    </>
  );
}

void mountNovaEditor({ bindings, App, production: true });
