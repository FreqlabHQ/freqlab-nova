# @freqlab/nova-core

An editor page's connection to its plugin, with no UI framework: parameters and gestures,
session state, streamed signals, presets, undo and host calls.

```ts
import { connectNova } from "@freqlab/nova-core";
import * as bindings from "./nova.generated";

const client = connectNova(bindings);
await client.ready;
client.begin("gain");
client.set("gain", -6);
client.end("gain");
```

- `.` is what an editor needs inside a plugin. State is in a Zustand vanilla store
  (`client.store`); signals arrive in typed buffers (`client.signal(key)`) and never enter
  the store.
- `./browser` is the browser mode (a preview, a replayed recording, or the web build's
  DSP in an AudioWorklet). An editor inside a plugin doesn't load it.
- `./wam` wraps a web build as a Web Audio Module.
- `./testing` is the signal wire format (`encodeBatch`, `decodeBatch`), for tests and tools.

`@freqlab/nova-react` builds on this for React editors. Guide: `docs/cookbook.md`.
