# nova_workflow

Dependency-ordered task plans for the `nova` CLI.

The crate knows nothing about plugins, formats or build commands. The caller defines the
task type, labels, executor and dependency graph. The crate orders the tasks, rejects
cycles, applies the failure policy, blocks tasks whose dependencies failed, and prints a
dry run and a summary.

The executor takes label and run closures; they are not stored in graph nodes, so what
a task means stays visible in the caller's task type.

Run closures return `TaskOutcome`. `Completed` means work ran; `Skipped { reason }`
means there was nothing to do. A skipped task still satisfies its
dependents. A task that cannot run because a dependency failed is reported as `Blocked`.
