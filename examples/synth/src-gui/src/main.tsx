// In a browser (no plugin host) it replays ./recordings/demo.json, so the UI can be built
// without a DAW.
import { mountNovaEditor } from "@freqlab/nova-react";

import { App } from "./App";
import * as bindings from "./nova.generated";
import "@freqlab/nova-theme/theme.css";
import "./style.css";

void mountNovaEditor({ bindings, App, production: import.meta.env.PROD });
