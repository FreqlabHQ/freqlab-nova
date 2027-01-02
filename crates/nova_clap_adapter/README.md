# nova_clap_adapter

The CLAP backend of Nova's format-neutral plugin core. It drives the `nova_plugin_api`
traits from the CLAP ABI, translating CLAP's events, flags and layouts into the core's
types. Audio buffers pass through untranslated, since the core's `AudioPortBuffer` has
CLAP's layout.

By default the VST3, AU v2, AAX and standalone builds wrap this CLAP plugin with
`clap-wrapper`. Each of those formats also has a native backend that drives
`nova_plugin_api` directly.

## Thread model

The CLAP headers say which thread may call each function (`[main-thread]`,
`[audio-thread]`, `[thread-safe]`). A native CLAP host keeps to them. Behind
`clap-wrapper`, a VST3, AU or AAX host may not: a `[main-thread]` query can arrive on a
render or worker thread, and lifecycle calls can overlap processing.

Either way, the adapter keeps `unsafe` out of plugin code and:

- runs every callback inside a panic guard, so nothing unwinds into the host;
- answers queries from capabilities frozen at `plugin.init`, without a lock;
- makes lifecycle calls and processing take turns through the instance's own guards.

## Exports

`export_clap_entry!` exports the CLAP entry point. A plugin implements the traits of
`nova_plugin_api` and uses its types; this crate owns the ABI callbacks, registration
storage and the host proxies. This API is internal to Nova and changes between releases.

## Internal boundaries

- `abi`: CLAP callbacks that call the plugin's implementations. Every plugin extension
  `get_extension` can return is one entry in the table in `abi/plugin_extensions.rs`, with
  its stable and draft IDs and when it is offered.
- `host_proxy`: the proxies the plugin calls CLAP host callbacks through. Each host
  extension is a lazily queried, cached `HostExtension<T>`, and every proxy of an instance
  shares its `HostGate`.
- `convert`: the CLAP encodings of the core's flag sets and ambisonic formats.
- `clap_wrapper_h`, `nova_h`: the Rust mirrors of clap-wrapper's headers and of Nova's
  additions to them, each checked against the vendored header by its tests.
- `quirks`: every host and wrapper behaviour the backend works around, one named entry
  each, with its source, what would remove it and the test that holds it.

## Nova's extensions for clap-wrapper

clap-wrapper's VST3, AU and AAX builds read these `com.freqlab.nova.*` extensions
(`clapwrapper/nova.h`, mirrored in `nova_h`) where their format wants what CLAP can't
carry, so a wrapper build reports what Nova's native backend for that format does. Each is
offered only when the plugin has something for it.

| Extension | What the wrapper does with it | Answered in |
| --- | --- | --- |
| `param-short-names/1` | VST3 short titles, AU `ParameterIDName`, AAX short names | `abi/nova_param_extensions.rs` |
| `param-roles/1` | VST3 `IParameterFunctionName` | `abi/nova_param_extensions.rs` |
| `param-info/1` | AU meta and expert-mode flags, AAX orientation | `abi/nova_param_extensions.rs` |
| `response-curve/1` | AAX curve data | `abi/nova_param_extensions.rs` |
| `vst3-param-remap/1` | VST3 `IRemapParamID` | `abi/nova_param_extensions.rs` |
| `param-at-point/1` | VST3 `IParameterFinder` | `abi/nova_param_extensions.rs` |
| `automation-state/1` | VST3 `IAutomationState` | `abi/automation_state_extension.rs` |
| `audio-ports-default-active/1` | VST3 `kDefaultActive` | `abi/audio_ports_config_extension.rs` |
| `param-release-order/1` | the AU parameter list in release order, placeholders for retired IDs | `abi/nova_au_extensions.rs` |
| `au-param-unit/1` | AU units, display curves, custom unit names | `abi/nova_au_extensions.rs` |
| `midnam/1` | AU `MIDIXMLNames` | `abi/nova_au_extensions.rs` |
| `user-preset-file/1` | `.aupreset` files that name a user preset | `abi/nova_au_extensions.rs` |
| `audio-workgroup/1` | AU `RenderContextObserver` | `abi/nova_au_extensions.rs` |
| `midi-mapping/1`, `midi-learn/1` | VST3 `IMidiMapping` and `IMidiLearn`, AU parameter MIDI mappings | `abi/nova_midi_extensions.rs` |
| `keyswitches/1` | VST3 `IKeyswitchController` | `abi/nova_midi_extensions.rs` |
| `transport-context/1` | the VST3 chord, scale, timecode, system time and MIDI clock | `abi/transport_context_extension.rs` |

The wrappers offer two host extensions back: `host-param-control-click/1` (AAX) and
`host-midi-mapping/1` (VST3 and AU re-read the MIDI mapping), used by `host_proxy`.

## Instance lifecycle

`clap.plugin-factory.create_plugin` creates only the CLAP ABI shell. The plugin's own
instance is built at `plugin.init`, where CLAP and clap-wrapper initialize the plugin. Its
capabilities (ports, parameters, state, GUI, latency and tail) are frozen there, so later
host callbacks can answer without taking the plugin's lifecycle lock.

A call that arrives before then doesn't wait. It returns `null`, `false` or `0`, or does
nothing, as its signature allows. The host extension proxies the plugin holds also do
nothing until `plugin.init` has frozen the capabilities, so a host callback made during
init never sees a half-built plugin.

Teardown waits instead. `deactivate` and `destroy` wait for processing in flight to finish,
so the adapter can reclaim the processors before the host releases the instance, and
`destroy` closes the host gate, waiting for any host call a plugin thread has in flight.
After it, a proxy call does nothing.

## Limitations

- Layouts (`configurable-audio-ports`, `audio-ports-config`) change only while the plugin
  is inactive.
- Host proxies don't move calls to another thread.
- Output events go straight to the host's list; the plugin keeps them in sample order.
