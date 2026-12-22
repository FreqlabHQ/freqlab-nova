import { mountNovaEditor } from "@freqlab/nova-react";

import { App } from "./App";
import * as bindings from "./nova.generated";
import "@freqlab/nova-theme/theme.css";
import "./style.css";

// No recording ships with Gain: browser mode generates test frames instead.
void mountNovaEditor({ bindings, App, defaultRecording: "none", production: import.meta.env.PROD });
