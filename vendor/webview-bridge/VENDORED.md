# Vendored: `@novonotes/webview-bridge`

- Source: <https://github.com/novonotes/wxp>, directory `packages/webview-bridge`
- Commit: `099806003be863e2a26c7c5b25f0a54b73130b8f` (the wxp commit WRAC `e415a72` pins)
- License: MIT, Copyright (c) 2026 NovoNotes. See `../../licenses/wxp-LICENSE-MIT.txt`.

WRAC installs this package as a tarball from `files.novonotes.download`. Freqlab Nova
builds it from this copy instead, so no build needs NovoNotes' server.

## Changes from upstream (Freqlab Nova)

- `package.json`: marked `private`, pinned an exact `typescript` version, and added a
  `typecheck` script. The package keeps its upstream name so rebases on wxp stay small.
- `package.json` exports `src/index.ts` (types and import), like Nova's own packages, so
  type checks and editor builds work from a fresh checkout without building `dist/` first.
  The upstream tsup `build` script, `tsup.config.ts` and the `tsup` and `@types/node`
  dev-dependencies are removed: nothing reads `dist/`, and `src/` uses no Node APIs.
- Removed upstream `package-lock.json`; this repository uses one pnpm lockfile.
- `src/` is unchanged.

The rest of wxp stays a pinned Cargo git dependency until milestone 3.
