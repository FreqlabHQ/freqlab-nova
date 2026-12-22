// In a browser (no plugin host) the client generates test frames.
import { mountNovaEditor } from "@freqlab/nova-react";

import { App } from "./App";
import * as bindings from "./nova.generated";
import "@freqlab/nova-theme/theme.css";
import "./style.css";

void mountNovaEditor({ bindings, App, defaultRecording: "none", production: import.meta.env.PROD });
