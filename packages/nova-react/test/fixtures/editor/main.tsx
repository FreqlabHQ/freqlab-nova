// A small editor as a project's main.tsx would write it, for the bundle test.
import { fnv1a32, type GeneratedBindings } from "@freqlab/nova-core";

import { Knob, mountNovaEditor } from "../../../src";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.bundle",
    name: "Bundle",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    gain: {
      key: "gain",
      id: fnv1a32("gain"),
      name: "Gain",
      kind: "float",
      min: -60,
      max: 12,
      default: 0,
      unit: "dB",
      taper: "linear",
      skew: 1,
      precision: 1,
      choices: [],
      group: "",
      automatable: true,
      bypass: false,
    },
  },
  signals: {},
};

function App() {
  return <Knob param="gain" />;
}

void mountNovaEditor({ bindings, App, production: true });
