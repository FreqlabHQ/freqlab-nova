# nova_build_ops

`nova_build_ops` builds, bundles, installs, launches and validates plugins, and selects
the package a command works on. `nova_cli::tasks` orders these steps into a task graph.

Operations that may have nothing to do, such as a GUI build without a frontend
package or an up-to-date CMake configure, return `TaskOutcome`, so the workflow
prints one result per task, with the reason when it was skipped.

[docs/plugin-toml.md](../../docs/plugin-toml.md) documents `plugin.toml`.

## Validation operations

It runs clap-validator, the VST3 validator, auval, pluginval and the AAX Validator, with
settings the caller passes in.
