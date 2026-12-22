# Plugin zoo

Checks Nova's plugin host (`nova_plugin_host`) against real open-source plugins: Surge XT,
Dexed, Airwindows Consolidated, Odin 2, ChowTapeModel, Dragonfly Reverb, Six Sines,
Diopser, Spectral Compressor, Crisp, Buffr Glitch, Synth1X and Element (a plugin host that
is itself a plugin), in every format each ships for macOS (CLAP, VST3, AU). It runs locally
only; there is no CI job for it.

```sh
python3 -I tools/plugin-zoo/zoo.py --zoo /path/to/scratch/zoo [--only dexed surge-xt] [--clean]
```

`-I` keeps Python from importing anything from the current folder or the downloads.

## What it does

1. Reads `zoo.json`: each plugin's pinned version, macOS download URL, SHA-256, licence,
   framework and formats (plus `include` to take only some bundles from an archive).
2. Downloads each archive into its own new folder under `<zoo>/downloads`, refuses it if
   the SHA-256 differs from the pin, and extracts only the plugin bundles to
   `<zoo>/plugins/<name>/<format>/`: zips with `ditto`, tarballs with `tar`, disk images
   attached read-only with `hdiutil attach -nobrowse` (and detached after), installer
   packages expanded with `pkgutil --expand-full`. Nothing is installed to `/Library` or
   `~/Library`, and nothing from a download is executed except the plugin bundles the
   checker loads. Archives are deleted right after extraction.
3. Builds and runs the checker, `crates/nova_plugin_host/examples/plugin_zoo/`, with
   `HOME` and `CFFIXED_USER_HOME` pointed at `<zoo>/home`, so the settings and user folders
   plugins create (Surge's `~/Documents/Surge XT`, Element's `Application Support`) land in
   the zoo.
4. Nesting: gives Element FX (CLAP) a session holding Dragonfly Hall (VST3), first
   unconnected to learn the child's ports from the state Element saves back, then wired
   Audio In -> Dragonfly -> Audio Out, and checks the child loaded and audio comes through.
   Element's own state is XML in a small binary wrapper, so the session is written by
   `element_session` in `zoo.py`; loading a child that way needs no GUI.
5. Writes `<zoo>/report/report.md` and `report.json` (the manifest, install results, peak
   disk use, every step's result, the nesting result), plus `results.*` and per-plugin
   logs, saved states and step logs under `<zoo>/report/logs`.

`--clean` deletes everything in the zoo but the report afterwards. `--checker` and
`--scanner` run already-built binaries instead of building (for a checkout whose
`nova_plugin_host` is mid-edit, build the example from another tree).

## The checker

```sh
cargo build -p nova_plugin_host --features vst3 --example plugin_zoo --bin nova-plugin-scanner
target/debug/examples/plugin_zoo --scanner target/debug/nova-plugin-scanner \
    --out <report-dir> [--timeout 240] [--presets <dir>] <folder or bundle>...
```

For every bundle it finds, it scans out of process with `OutOfProcessScanner`, then runs
each plugin in a child process of its own (itself, re-run with `--check-one`), so a crash
or hang is recorded against the step it happened in and the run goes on. The child, on
the main thread with an offscreen AppKit window:

| Step | What |
|---|---|
| load | `create_instance`, dropped, then the format's own instance |
| params | every parameter's value and text |
| activate | 48 kHz, 512-frame blocks |
| process | 3 s of noise (effects) and chords (everything) on an audio thread; output must be finite. Then the thread keeps processing in real time while the main thread works |
| state | save, set a parameter to an end of its range, save, load the first state, load the second, save again; the parameter must follow (waiting up to 2 s, since some plugins apply state on their audio thread) |
| preset | loads `<presets>/<FORMAT>-<id>.state` if given (how the nesting test hands Element its session) |
| editor | CLAP gui (Cocoa, embedded), VST3 IPlugView or AU Cocoa view: created, embedded, sized, shown, closed, removed |
| deactivate | stops the audio thread (checking its output too) and deactivates |
| drop, exit | drops the instance; the child must exit cleanly (dylib teardown) |

Results are pass, warn (passed with a note: silent output, a refused `gui.show`/`gui.hide`,
a re-saved state that differs), skip, fail, crash, timeout, or not run.

## Updating a pin

Download the new archive, `shasum -a 256` it, and change `version`, `url` and `sha256`
together. Airwindows Consolidated and the Diopser bundle publish under rolling tags, so
their old assets disappear when upstream rebuilds: the download then fails or the hash
mismatches, and the entry needs repinning.
