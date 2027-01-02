# Modules: what to depend on

Your project depends on one crate, `nova`, and turns on the features it needs. Each
feature brings in one part of Nova. [ARCHITECTURE.md](../ARCHITECTURE.md) describes the
crates underneath.

## A plugin

`nova new` sets this up for you. The feature depends on the editor you picked with `--ui`:

| `--ui` | `nova` feature | Editor |
| --- | --- | --- |
| `dom` (default), `r3f-hybrid`, `r3f-full` | `editor` | A web editor in `src-gui/` |
| `native` | `native-editor` | Your own native view in `src-plugin/src/editor/` |
| `none` | `plugin` | None. Hosts show their generic controls |

```toml
# src-plugin/Cargo.toml
[dependencies]
nova = { workspace = true, features = ["editor"] }    # or "native-editor", or "plugin"

[dev-dependencies]
nova = { workspace = true, features = ["testing"] }   # the CLAP test host

[build-dependencies]
nova = { workspace = true, features = ["build"] }     # plugin.toml to Rust, in build.rs
```

The workspace's entry is
`nova = { path = "<nova>/crates/nova", default-features = false }`. Keep
`default-features = false` there: a workspace member can't turn off defaults that the
workspace entry turns on, and the build script only needs the `build` feature.

## Features

| Feature | Module | What it's for |
| --- | --- | --- |
| `plugin` (default) | `nova::plugin`, `nova::prelude` | A plugin with no editor |
| `editor` | | The web editor |
| `native-editor` | | A native editor view |
| `testing` | `nova::plugin::testing` | Testing a plugin through its CLAP entry |
| `build` | `nova::build` | A plugin's `build.rs` |
| `dsp` | `nova::dsp` | Filters, oversampling, delays and other building blocks |
| `midi` | `nova::midi` | MIDI messages, MIDI files and MIDI 2.0 packets |
| `params` | `nova::params` | Parameter values, tapers and value text |
| `signal` | `nova::signal` | Sending meter, scope and spectrum data to an editor |
| `osc` | `nova::osc` | OSC over UDP |
| `audio-io` | `nova::audio_io` | Reading and writing audio files |
| `audio-io-opus`, `audio-io-vorbis-encoder`, `audio-io-mp3-encoder` | | One lossy codec each. `audio-io-codecs` turns on all three |
| `graph` | `nova::graph` | Processor graphs |
| `hosting` | `nova::hosting` | Hosting CLAP, AU and LV2 plugins |
| `hosting-vst3` | | Hosting VST3 plugins too. Needs the vst3sdk submodule |
| `host-kit`, `rack` | `nova::host_kit` | Building a plugin host. `rack` adds the rack runtime |
| `plugin-api` | `nova::plugin_api` | The core under `Dsp`, for a plugin with its own entry point |
| `alloc-check` | `nova::alloc_check` | The audio-thread allocation checker |
| `full` | | Everything except `testing` and `build` |

`nova build` turns on `standalone`, `standalone-asio` and `aax` itself when it needs them.
Don't list them in your crate.

## Without a plugin

The libraries work in any Rust program:

```toml
[dependencies]
nova = { path = "<nova>/crates/nova", default-features = false, features = ["dsp"] }
```

You can also depend on a single crate directly, such as
`nova_dsp = { path = "<nova>/crates/nova_dsp" }`. The lock-free queues in `nova_sync`
are only available this way. `examples/widener` is a plugin written against
`nova_plugin` and `nova_build` directly.

## Editor packages

- `@freqlab/nova-core`: parameters, gestures, signals and host calls, without React.
- `@freqlab/nova-react`: the provider, hooks and controls for React.
- `@freqlab/nova-r3f`: React Three Fiber parts. three and R3F are peer dependencies.
