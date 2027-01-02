# Architecture

The repository's layers, its crates and the rules the code follows. Every crate is listed
here; [docs/modules.md](docs/modules.md) says which to depend on.

## The layers

```text
plugin crate            plugin.toml, a `Dsp` implementation, optionally an editor
      │
nova                    the facade a project depends on; its features turn on the rest
      │
nova_plugin             the authoring API and the processor
      │
nova_plugin_api         the format-neutral plugin core: traits, events, buffers, layouts
      ▲
format backends         nova_clap_adapter, nova_vst3, nova_auv2, nova_auv3, nova_aax,
                        nova_standalone: each drives the core as one plugin format
```

- Primitives depend only on each other and work without the plugin runtime.
  `nova_sync`, `nova_params`, `nova_midi`, `nova_alloc_check`, `nova_files` and `nova_ipc`
  depend on no other Nova crate; `nova_dsp` and `nova_osc` use `nova_sync`, `nova_signal`
  uses `nova_params` and `nova_sync`, and `nova_audio_io` uses `nova_dsp`, `nova_sync` and
  `nova_files`.
- Editors run in `nova_gui_host`. `nova_webview_editor` is the WebView editor; a
  plugin's own native view uses the host alone. The TypeScript side is
  [the packages](#the-packages).
- Hosting is separate from the plugin runtime: `nova_plugin_host` loads CLAP, VST3, AU
  and LV2 plugins, `nova_graph` connects processors, and `nova_host_kit` builds on both. A
  plugin that hosts other plugins links them (`examples/rack`, `examples/dev-rack`).
  `nova_graph` knows nothing of the plugin runtime: a plugin's DSP becomes a node through
  `nova_plugin`'s `graph` feature.
- Build and tools never link into a plugin: `nova_manifest` and `nova_codegen` read
  `plugin.toml` and generate bindings, `nova_build_ops` builds, bundles and validates,
  `nova_cli` is the `nova` command, and `xtask` runs the same tasks on this repository.

## The crates

Every crate is a directory of `crates/` unless a path is given. The example plugins are
workspace members too (`examples/*/src-plugin`, packages named `nova_<example>`): plugins
built on these crates, not part of them.

Primitives:

| Crate | Role |
| --- | --- |
| `nova_sync` | Lock-free queues and hand-offs between the audio thread and the rest |
| `nova_files` | Whole-file writes (a file is written beside its target and renamed over it), private temp folders, and the names of what ships beside a one-file plugin |
| `nova_ipc` | Unix: framed messages, shared memory and a wait and wake across processes, used by out-of-process hosting and the Linux editor helper |
| `nova_params` | Parameter specs, tapers, formatting, the lock-free store, versioned state |
| `nova_midi` | MIDI 1.0 and 2.0, UMP, MIDI-CI, MIDI files, MPE |
| `nova_dsp` | Filters, delays, oscillators, dynamics, FFT, oversampling, convolution, SIMD |
| `nova_osc` | OSC 1.0 over UDP (opt-in for plugins) |
| `nova_signal` | DSP-to-editor signal taps and their transports |
| `nova_audio_io` | Audio file decoding and encoding, resampling, a sampler |
| `nova_alloc_check` | The debug-build allocator that aborts on allocation in real-time code |
| `nova_speakers` | Speaker positions and ambisonic formats, and their VST3 speaker arrangements and AU channel layouts. The plugin backends and the plugin host share this table |

Plugin runtime:

| Crate | Role |
| --- | --- |
| `nova_plugin` | The authoring API (`Dsp`, `Block`, presets, signals, the editor bridge) and the processor that turns host events into sample-accurate sub-blocks |
| `nova` | The facade: the crates above and below behind features, re-exported as modules |
| `nova_plugin_api` | The format-neutral core: entry, instance and processor traits, capability traits, events, buffers, transport, layouts |
| `nova_format_runtime` | What every format and device backend shares at its foreign boundary: the panic guard and fault latch, the entry's process-wide runtime, the limits on what crosses the boundary, parameter gesture pairing, the sequence that attaches an editor, the host clock |
| `nova_host_context` | Which host and format an instance runs in, for host quirks |
| `nova_log` | Logging that is safe from the audio thread |
| `nova_clap_host` | The in-process CLAP host a plugin's tests run it in (`nova_plugin`'s `testing` feature) |

Format backends:

| Crate | Role |
| --- | --- |
| `nova_clap_adapter` | CLAP. Exports `clap_entry`, which clap-wrapper also loads for the wrapper builds |
| `nova_vst3` | Native VST3 |
| `nova_auv2`, `nova_auv3`, `nova_au_common` | Native AU v2 (macOS) and AUv3 (macOS, iOS), and what the two share |
| `nova_aax`, `nova_aax_gen` | Native AAX, and the generator that makes its bindings from your AAX SDK at build time |
| `nova_lv2`, `nova_lv2_gen`, `nova_lv2_sys` | Native LV2: the plugin backend, the generator of its Turtle description, and the LV2 types, URIs, atoms and transport it shares with the plugin host |
| `nova_standalone`, `nova_audio_device`, `nova_midi_device` | The native standalone app, and its audio devices and MIDI ports |
| `vendor/clap_wrapper_builder` | clap-wrapper with Nova's patches, its CMake build and C++ regression hosts |

Editors:

| Crate | Role |
| --- | --- |
| `nova_gui_host` | The editor host every editor runs in, with no toolkit: lifecycle, sizes, limits, zoom, host quirks of GUI calls |
| `nova_webview_editor` | The WebView editor on that host |
| `nova_webview` | The WebView layer: the backend trait, the wry backend, the embedded asset server |
| `nova_webview_helper` | Linux: the process the WebView runs in, talking to the plugin over `nova_ipc` |
| `vendor/wxp`, `vendor/wry`, `vendor/host_window` | The patched upstreams the WebView layer builds on |
| `vendor/run_loop`, `vendor/run_loop_timer`, `vendor/run_loop_test_utils` | The main-thread run loop (on Linux, driven by the host's run loop) |

Hosting:

| Crate | Role |
| --- | --- |
| `nova_plugin_host` | Hosting CLAP, VST3, AU and LV2 plugins: scanning, instances, editors, processing |
| `nova_graph` | A processor graph |
| `nova_host_kit` | Building blocks for plugins and apps that host plugins: a catalog, macros, hot-swapping slots, the Dev Rack's runtime |

Build and tools:

| Crate | Role |
| --- | --- |
| `nova_manifest` | The plugin.toml parser and its rules |
| `nova_codegen` | Generated Rust and TypeScript bindings, and `params.lock` |
| `nova_build` | The build-script helper a plugin crate calls |
| `nova_build_ops`, `nova_workflow` | `nova build`, `validate` and `bundle`: the native bundles, the clap-wrapper build, and the task ordering |
| `nova_export` | The DAW exporters behind `nova export` |
| `nova_cli` | The `nova` command |
| `xtask` (at the root) | The repository's own tasks and the CI steps |

A crate with `[package.metadata.docs.rs]` in its manifest is public: the site's API
reference has a page for it, built with the features named there (`cargo xtask api-docs`).
Those are `nova`, every crate it re-exports as a module, and four that are named directly:
`nova_sync`, `nova_log`, `nova_manifest` and `nova_export`. The rest are internal.

## The packages

The editor's TypeScript side. Each is a directory of `packages/` and the package
`@freqlab/<name>` unless a path is given, and builds on the ones above it.

| Package | Role |
| --- | --- |
| `vendor/webview-bridge` | `@novonotes/webview-bridge`, the patched upstream bridge between a page and the WebView's native side |
| `nova-frontend-runtime` | The one package that names the bridge: commands, channels, logging, key routing, the cursor and resize calls |
| `nova-core` | The editor's client, without React: parameters, gestures, signals, messages, presets, undo, the web engine |
| `nova-theme` | The Freqlab palette, type and glyph; depends on nothing |
| `nova-react` | The provider, the hooks, `mountNovaEditor` and the themed controls, on `nova-core` and `nova-theme` |
| `nova-r3f` | React Three Fiber on `nova-react`: the canvas, quality modes, signal textures and uniforms |
| `nova-host-kit` | React components for plugins that host plugins, on `nova-core` |

## Where things live

| Path | Contents |
| --- | --- |
| `crates/` | every Nova crate, one directory each |
| `packages/` | the editor's TypeScript packages |
| `examples/` | plugins that are also the test subjects: each has `src-plugin/` and, with a web editor, `src-gui/` |
| `templates/` | what `nova new` copies |
| `vendor/` | upstream code Nova patches; [vendor/README.md](vendor/README.md) lists every patch |
| `tests/browser/` | Playwright tests of the editors and the web build |
| `tests/fixtures/` | test data the Rust and TypeScript sides both read |
| `fuzz/` | fuzz targets for the readers that take outside bytes |
| `tools/` | benchmarks, sanitizer runs, the Linux container |
| `licenses/` | the licences of the code Nova carries from other projects ([NOTICE](NOTICE)) |
| `docs/` | the guides |
| `site/` | the documentation site, which renders the guides |

## Rules the code keeps

- **The audio thread doesn't allocate, lock or log.** Debug builds abort on an allocation
  in `process` (`nova_alloc_check`). What the audio thread shares with other threads goes
  through `nova_sync`, which Miri, loom and shuttle check.
- **Backends reach a plugin only through `nova_plugin_api`.** The core names no format,
  and nothing below it names `nova_plugin`. Something a backend needs that isn't on a
  trait goes on a trait.
- **Backends don't depend on each other.** What two of them need lives in
  `nova_plugin_api`, `nova_format_runtime` or `nova_au_common`, not in one backend.
- **Each format is its own build.** A plugin binary for one format carries one backend
  and exports only that format's entry point.
- **Host quirks are named.** Each one is an entry in its crate's `quirks` module, with the
  host, the reason and a test, not a host check where the symptom showed.
- **Parameter IDs are permanent.** `params.lock` records every key's host ID, and codegen
  fails before it would reuse one.
- **Vendored code stays close to upstream.** Nova's changes are marked `[Freqlab Nova]`
  and listed in `vendor/README.md`.
