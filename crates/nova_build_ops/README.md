# nova_build_ops

`nova_build_ops` provides typed build, bundle, install, launch and validation
operations, plus the package-selection and per-package task ID helpers. The
task planner in `nova_cli::tasks` builds the task graph from them and decides the
order they run in.

Operations that may have nothing to do, such as a GUI build without a frontend
package or an up-to-date CMake configure, return `TaskOutcome`, so the workflow
prints one result per task, with the reason when it was skipped.

The `plugin.toml` schema is documented in
[`nova_manifest`](../nova_manifest/README.md).

## Validation operations

The crate exposes typed adapters for external format validators such as
clap-validator, the VST3 validator, auval, pluginval and the AAX Validator. The
caller supplies validator configuration.
