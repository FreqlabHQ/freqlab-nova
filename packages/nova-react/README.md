# @freqlab/nova-react

React bindings for Nova editors: the entry point, a provider, hooks for parameters,
signals and session state, host key routing, and controls styled by
`@freqlab/nova-theme`.

```tsx
import { Knob, Meter, mountNovaEditor } from "@freqlab/nova-react";
import * as bindings from "./nova.generated";

function App() {
  return (
    <>
      <Knob param="gain" />
      <Meter signal="output.peak" />
    </>
  );
}

void mountNovaEditor({ bindings, App, production: import.meta.env.PROD });
```

- A component re-renders only for what it reads: `useParam(key)` for one parameter,
  `useEditorState(key)` and `useData(key)` for one key of the saved state.
- Signals never render React. Draw them in a frame callback: `useSignalFrame`,
  `useSignalEnvelope`, `useAnimationFrame`, or the `Meter` and `Scope` controls. The
  frame loop sleeps while nothing moves. A `useAnimationFrame` callback returns `true`
  while it still has motion to show, and `mountNovaEditor({ frameloop: "always" })` redraws
  every frame.
- Every edit is a gesture (begin, set, end), so a host records one automation move.
  `useParamDrag` gives a custom control the same pointer, wheel and key handling as the
  built-in ones.
- A DSP that panicked mutes the plugin until it is restarted. `mountNovaEditor` shows
  `FaultBanner` over the editor then (an alert with a Reload button);
  `faultBanner: false` leaves it out, and `useFault()` gives what it shows.

Guide: `docs/cookbook.md`.
