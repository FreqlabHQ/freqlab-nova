# @freqlab/nova-r3f

React Three Fiber for Nova editors. `three` and `@react-three/fiber` are peer
dependencies.

```tsx
import { NovaCanvas, useSignalTexture } from "@freqlab/nova-r3f";
```

- `NovaCanvas` is a canvas that stops drawing while the host hides the editor, follows
  the saved quality mode (full, reduced, still), draws reduced on a software renderer and
  shows a fallback while the WebGL context is lost. It draws on demand: when something
  new arrives (a parameter, a changed signal frame, a message, input), and while a scene
  calls `invalidate()` from `useFrame` because it is still moving. `redraw="always"` (or
  the editor's `frameloop: "always"`) draws every display frame.
- `useSignalTexture` and `useSignalUniform` put a signal's latest frame where a shader
  reads it, without rendering React.

Import this entry lazily, so the DOM controls paint before three.js loads. Two entries
don't reach three.js and are safe in the editor's first script:

- `@freqlab/nova-r3f/quality`: `useQuality`, for a quality switch.
- `@freqlab/nova-r3f/testing`: `simulateContextLoss`, for a diagnostics panel.
