// In a browser (no plugin host) it replays ./recordings/demo.json when there is one, so the
// UI can be built without a DAW.
import { mountNovaEditor } from "@freqlab/nova-react";

import { App } from "./App";
import * as bindings from "./nova.generated";
import "@freqlab/nova-theme/theme.css";
import "./style.css";

// The scene animates all the time (the star field drifts, echoes travel on after the
// input stops), so frames run on every display frame rather than on demand.
void mountNovaEditor({ bindings, App, production: import.meta.env.PROD, frameloop: "always" });
