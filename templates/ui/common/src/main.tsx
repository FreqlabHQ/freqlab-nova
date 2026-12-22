// In a browser (no plugin host) the editor runs on mock parameters, with signals replayed
// from ./recordings/<name>.json (?replay=<name>) or generated when there is no recording.
import { mountNovaEditor } from "@freqlab/nova-react";

import { App } from "./App";
import * as bindings from "./nova.generated";
import "@freqlab/nova-theme/theme.css";
import "./style.css";

void mountNovaEditor({ bindings, App, production: import.meta.env.PROD });
