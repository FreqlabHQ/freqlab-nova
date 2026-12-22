# Nova Gain GUI

Nova Gain's editor, in the `r3f-hybrid` layout: an R3F spectrum scene with DOM controls on
top. It talks to the plugin through `@freqlab/nova-react`.

In a plain browser the editor generates test frames, so the UI can be checked without a
DAW.

## Commands

Run from the repository root:

```sh
pnpm install
pnpm --filter nova-gain-gui dev     # Vite dev server on 127.0.0.1:5173 (debug plugin builds load this)
pnpm --filter nova-gain-gui build   # typecheck and build dist/ (embedded in release builds)
```
