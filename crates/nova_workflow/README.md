# nova_workflow

Dependency-ordered task plans for the `nova` CLI.

The crate knows nothing about plugins, formats or build commands. The caller defines
its own task type, labels, executor and dependency graph, and gets stable topological
ordering, cycle detection, task IDs and statuses, a failure policy, dry-run output,
blocking of tasks whose dependencies failed, and a result summary.

The executor takes label and run closures; they are not stored in graph nodes, so what
a task means stays visible in the caller's task type.

Run closures return `TaskOutcome`. `Completed` records work that ran; `Skipped { reason }`
records a successful decision that none was needed. A skipped task still satisfies its
dependents. A task that cannot run because a dependency failed is reported as `Blocked`.
