# nova_manifest

`nova_manifest` parses and validates a plugin's `plugin.toml` (see the schema in
[src/nova_schema.rs](src/nova_schema.rs)) and converts it to the host-visible
metadata that build scripts and the build tasks read (`PluginManifest` in
[src/lib.rs](src/lib.rs)).

See the [Gain example's manifest](../../examples/gain/src-plugin/plugin.toml); the build
tasks that read it are in [`nova_build_ops`](../nova_build_ops).
