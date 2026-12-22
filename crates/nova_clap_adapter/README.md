# nova_clap_adapter

The CLAP backend of Nova's format-neutral plugin core: it drives the `nova_plugin_api` traits from the CLAP ABI, translating CLAP's events, flags and layouts into the core's types. Audio buffers pass through untranslated, since the core's `AudioPortBuffer` has CLAP's layout.

By default the VST3, AU v2, AAX and standalone builds wrap this CLAP plugin with `clap-wrapper`. Each of those formats also has a native backend that drives `nova_plugin_api` directly.

## Thread model

The CLAP headers say which thread may call each function (`[main-thread]`, `[audio-thread]`, `[thread-safe]`). A native CLAP host keeps to them. Behind `clap-wrapper`, a VST3, AU or AAX host may not: a `[main-thread]` query can arrive on a render or worker thread, and lifecycle calls can overlap processing.

The adapter answers correctly either way, without exposing `unsafe` to product code:

- Every callback runs inside a panic guard, so nothing unwinds into the host.
- Queries read capabilities frozen at `plugin.init` and take no lock.
- Lifecycle calls and processing take turns through the instance's own guards.
- Each departure from the CLAP contract that the adapter works around is a named entry in `quirks`.

## Public API

`export_clap_entry!` exports the CLAP entry point. Product implementations use the traits and
related types from `nova_plugin_api`; this crate owns the ABI callbacks, registration storage,
and concrete host proxy implementations.

## Internal boundaries

- `abi`: CLAP callbacks that invoke product implementations. Every plugin extension
  `get_extension` can return is one entry in the table in `abi/plugin_extensions.rs`, with its
  stable and draft IDs and when it is offered.
- `host_proxy`: private concrete proxies used by products to invoke CLAP host callbacks. Each
  host extension is a lazily queried, cached `HostExtension<T>`, and every proxy of an instance
  shares its `HostGate`.
- `convert`: the CLAP encodings of the core's flag sets and ambisonic formats.
- `clap_wrapper_h`, `nova_h`: the Rust mirrors of clap-wrapper's headers and of Nova's
  additions to them, each checked against the vendored header by its tests.
- `quirks`: every host and wrapper behaviour the backend works around, one named entry
  each, with its source, what would remove it and the test that holds it.

## Instance lifecycle

`clap.plugin-factory.create_plugin` creates only the CLAP ABI shell. Product instance construction is deferred until `plugin.init`, where CLAP and clap-wrapper initialize the plugin-facing lifecycle. Capability objects such as ports, parameters, state, GUI, latency, and tail are frozen during `plugin.init` so later host callbacks can answer without taking the product lifecycle lock.

Calls that arrive before capability freeze do not wait for initialization to complete. They return `null`/`false`/`0` or do nothing, as the callback's signature allows. Product-held host extension proxies also remain inert until capability freeze is complete, preventing init-time host callbacks from observing half-initialized plugin capabilities.

Teardown callbacks wait instead: `deactivate` and `destroy` wait for in-flight processing access to finish so the adapter can reclaim processors before the host releases the instance, and `destroy` closes the host gate, waiting for any host call a product thread has in flight. After it, a proxy call does nothing.

## Limitations

The API is Nova's internal contract and changes without backwards-compatibility shims.

- `configurable-audio-ports` and `audio-ports-config`: layouts change only while inactive
- Host callback proxies are thin wrappers and do not marshal calls to a different thread
- Output events go straight to the host's list (sample-accurate ordering is the product's responsibility)
