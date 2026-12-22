//! Dependency-ordered task plans for the `nova` CLI: a graph of tasks, run in a stable
//! order, with dry runs, a failure policy, and a summary of what ran.
//!
//! The crate knows nothing about plugins or build targets: the caller owns the task
//! type, each task's label and what running it does.

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    reason = "the plan, each task's progress and the summary are the CLI's output"
)]

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::fmt;

use petgraph::Direction;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;

/// A task in a [`TaskGraph`], for naming it as a dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskNode(NodeIndex);

/// Why [`execute_plan`] didn't finish a plan. `E` is the error a task fails with.
#[derive(Debug)]
#[non_exhaustive]
pub enum PlanError<E> {
    /// The tasks depend on each other in a circle, so no order runs them.
    Cycle,
    /// Tasks failed: each with its own error, in the order they ran. Displays as one
    /// `task-id: error` line per failure.
    Failed(Vec<TaskFailure<E>>),
}

/// One failed task of a [`PlanError::Failed`].
#[derive(Debug)]
pub struct TaskFailure<E> {
    /// The task that failed.
    pub task: TaskId,
    /// What it failed with.
    pub error: E,
}

impl<E> PlanError<E> {
    /// The failed tasks, in the order they ran.
    pub fn failures(&self) -> &[TaskFailure<E>] {
        match self {
            Self::Cycle => &[],
            Self::Failed(failures) => failures,
        }
    }
}

impl<E: fmt::Display> fmt::Display for PlanError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cycle => formatter.write_str("the task plan has a dependency cycle"),
            Self::Failed(failures) => {
                for (index, failure) in failures.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str("\n")?;
                    }
                    write!(formatter, "{}: {}", failure.task, failure.error)?;
                }
                Ok(())
            }
        }
    }
}

impl<E: Error + 'static> Error for PlanError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.failures()
            .first()
            .map(|failure| &failure.error as &(dyn Error + 'static))
    }
}

/// The task graph has a dependency cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DependencyCycle;

/// What [`execute_plan`] does after a task fails. Either way, the tasks that depend on
/// the failed one don't run.
#[derive(Debug, Clone, Copy)]
pub enum FailurePolicy {
    /// Stop at the first failure.
    FailFast,
    /// Run every task that doesn't depend on a failed one.
    Continue,
}

/// The policy a `--continue-on-error` flag asks for.
pub fn failure_policy(continue_on_error: bool) -> FailurePolicy {
    if continue_on_error {
        FailurePolicy::Continue
    } else {
        FailurePolicy::FailFast
    }
}

/// How a task that ran without an error ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    /// It did its work.
    Completed,
    /// It found nothing to do. Tasks that depend on it still run.
    Skipped {
        /// Why, as the output shows it.
        reason: String,
    },
}

impl TaskOutcome {
    /// [`TaskOutcome::Skipped`] with this reason.
    pub fn skipped(reason: impl Into<String>) -> Self {
        Self::Skipped {
            reason: reason.into(),
        }
    }
}

/// A task's name in the plan, the progress output and errors. The caller chooses it, so
/// the output doesn't change with the order the graph was built in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskId(String);

impl TaskId {
    /// An ID with this text.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone)]
struct Task<K> {
    id: TaskId,
    kind: K,
}

/// Where a task of a running plan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TaskStatus {
    Planned,
    Succeeded,
    Failed,
    Skipped,
    /// Not run, because a task it depends on failed or was itself blocked.
    Blocked,
}

impl TaskStatus {
    /// The word the progress output and the summary use for a task that ended this way.
    fn label(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Succeeded => "ok",
            Self::Failed => "FAIL",
            Self::Skipped => "skip",
            Self::Blocked => "blocked",
        }
    }
}

/// Tasks and which of them each one needs first. `K` is the caller's task type.
#[derive(Debug)]
pub struct TaskGraph<K> {
    graph: DiGraph<Task<K>, ()>,
    nodes: HashMap<TaskId, NodeIndex>,
}

impl<K> TaskGraph<K> {
    /// An empty graph.
    pub fn new() -> Self {
        Self {
            graph: DiGraph::new(),
            nodes: HashMap::new(),
        }
    }

    /// Adds a task.
    ///
    /// # Panics
    ///
    /// If the graph already has a task with this ID: the output and the errors name a
    /// task by its ID alone.
    pub fn task(&mut self, id: TaskId, kind: K) -> TaskNode {
        assert!(
            !self.nodes.contains_key(&id),
            "the plan already has a task named {id}"
        );
        let index = self.graph.add_node(Task {
            id: id.clone(),
            kind,
        });
        self.nodes.insert(id, index);
        TaskNode(index)
    }

    /// Makes `task` wait for `dependency`.
    pub fn depends_on(&mut self, task: TaskNode, dependency: TaskNode) {
        // Edges point from a dependency to its dependents, the order tasks run in.
        self.graph.add_edge(dependency.0, task.0, ());
    }

    fn id(&self, task: NodeIndex) -> &TaskId {
        &self.graph[task].id
    }

    fn kind(&self, task: NodeIndex) -> &K {
        &self.graph[task].kind
    }

    /// The IDs of the tasks `task` waits for that `keep` accepts, sorted.
    fn dependency_ids(&self, task: NodeIndex, keep: impl Fn(NodeIndex) -> bool) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .graph
            .neighbors_directed(task, Direction::Incoming)
            .filter(|dependency| keep(*dependency))
            .map(|dependency| self.graph[dependency].id.0.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }

    /// The tasks with every dependency before its dependents, otherwise in the order
    /// they were added. petgraph's own sort orders peers by its traversal, which would
    /// reorder the printed plan whenever a task definition changed.
    fn ordered(&self) -> Result<Vec<NodeIndex>, DependencyCycle> {
        // Tasks are never removed, so node indices run 0..n in the order tasks were added.
        let mut incoming = self
            .graph
            .node_indices()
            .map(|node| {
                self.graph
                    .neighbors_directed(node, Direction::Incoming)
                    .count()
            })
            .collect::<Vec<_>>();
        let mut ready = self
            .graph
            .node_indices()
            .filter(|node| incoming[node.index()] == 0)
            .collect::<BTreeSet<_>>();

        let mut ordered = Vec::with_capacity(incoming.len());
        while let Some(node) = ready.pop_first() {
            ordered.push(node);
            for edge in self.graph.edges_directed(node, Direction::Outgoing) {
                let dependent = edge.target();
                // A dependent's count reaches zero exactly once.
                let count = &mut incoming[dependent.index()];
                *count -= 1;
                if *count == 0 {
                    ready.insert(dependent);
                }
            }
        }

        if ordered.len() != self.graph.node_count() {
            return Err(DependencyCycle);
        }
        Ok(ordered)
    }
}

impl<K> Default for TaskGraph<K> {
    fn default() -> Self {
        Self::new()
    }
}

/// Prints the plan and, unless `dry_run`, runs each task once its dependencies are done,
/// printing how each ended and a summary. `label_task` names a task for the output and
/// `run_task` does its work.
///
/// # Errors
///
/// [`PlanError::Cycle`] before anything runs, or [`PlanError::Failed`] with every task
/// that failed.
pub fn execute_plan<K, E, Label, Run>(
    graph: TaskGraph<K>,
    dry_run: bool,
    policy: FailurePolicy,
    mut label_task: Label,
    mut run_task: Run,
) -> Result<(), PlanError<E>>
where
    E: fmt::Display,
    Label: FnMut(&K) -> String,
    Run: FnMut(&K) -> Result<TaskOutcome, E>,
{
    let ordered = graph
        .ordered()
        .map_err(|DependencyCycle| PlanError::Cycle)?;
    print_plan(&graph, &ordered, dry_run, &mut label_task);
    if dry_run {
        return Ok(());
    }

    let mut statuses: HashMap<NodeIndex, TaskStatus> = ordered
        .iter()
        .map(|index| (*index, TaskStatus::Planned))
        .collect();
    let mut failures = Vec::new();

    for index in ordered.iter().copied() {
        // A task whose dependency failed or was blocked has nothing to work on. One whose
        // dependency skipped itself runs: that dependency decided there was nothing to do.
        let blocking = graph.dependency_ids(index, |dependency| {
            matches!(
                statuses.get(&dependency),
                Some(TaskStatus::Failed | TaskStatus::Blocked)
            )
        });
        let label = label_task(graph.kind(index));
        println!("== {label} ==\n\n  {}", graph.id(index));
        let (status, detail) = if blocking.is_empty() {
            match run_task(graph.kind(index)) {
                Ok(TaskOutcome::Completed) => (TaskStatus::Succeeded, None),
                Ok(TaskOutcome::Skipped { reason }) => {
                    (TaskStatus::Skipped, Some(format!("Reason: {reason}")))
                }
                Err(error) => {
                    let detail = format!("Error: {error}");
                    failures.push(TaskFailure {
                        task: graph.id(index).clone(),
                        error,
                    });
                    (TaskStatus::Failed, Some(detail))
                }
            }
        } else {
            let reason = format!(
                "Reason: dependency failed or was blocked ({})",
                blocking.join(", ")
            );
            (TaskStatus::Blocked, Some(reason))
        };
        println!("  {}: {label}", status.label());
        if let Some(detail) = detail {
            println!("  {detail}");
        }
        statuses.insert(index, status);
        if status == TaskStatus::Failed && matches!(policy, FailurePolicy::FailFast) {
            break;
        }
        println!();
    }

    print_summary(&graph, &ordered, &statuses);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(PlanError::Failed(failures))
    }
}

fn print_plan<K, Label>(
    graph: &TaskGraph<K>,
    ordered: &[NodeIndex],
    dry_run: bool,
    label_task: &mut Label,
) where
    Label: FnMut(&K) -> String,
{
    println!("== Plan ==\n");
    for (position, index) in ordered.iter().enumerate() {
        println!(
            "{}. {}  {}",
            position + 1,
            graph.id(*index),
            label_task(graph.kind(*index))
        );
    }
    let dependencies: Vec<_> = ordered
        .iter()
        .map(|index| (index, graph.dependency_ids(*index, |_| true)))
        .filter(|(_, dependencies)| !dependencies.is_empty())
        .collect();
    if !dependencies.is_empty() {
        println!("\n== Dependencies ==\n");
    }
    for (index, dependencies) in dependencies {
        println!("{} <- {}", graph.id(*index), dependencies.join(", "));
    }
    if dry_run {
        println!("\nNothing was executed because --dry-run was set.");
    } else {
        println!("\n== Execution ==\n");
    }
}

fn print_summary<K>(
    graph: &TaskGraph<K>,
    ordered: &[NodeIndex],
    statuses: &HashMap<NodeIndex, TaskStatus>,
) {
    println!(
        "== Result ==\n\n{}",
        summary_line(statuses.values().copied())
    );
    for index in ordered {
        if let Some(status @ (TaskStatus::Failed | TaskStatus::Skipped | TaskStatus::Blocked)) =
            statuses.get(index)
        {
            println!("{}: {}", status.label(), graph.id(*index));
        }
    }
}

/// How many tasks ended each way. A task still planned (after a fail-fast stop) is in
/// none of the counts.
fn summary_line(statuses: impl Iterator<Item = TaskStatus>) -> String {
    let mut counts = HashMap::<TaskStatus, usize>::new();
    for status in statuses {
        *counts.entry(status).or_default() += 1;
    }
    [
        TaskStatus::Succeeded,
        TaskStatus::Failed,
        TaskStatus::Skipped,
        TaskStatus::Blocked,
    ]
    .map(|status| {
        let count = counts.get(&status).copied().unwrap_or(0);
        format!("{} {count}", status.label())
    })
    .join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestTask {
        Root,
        Dependent,
        Independent,
    }

    #[test]
    fn ordered_returns_dependencies_before_dependents() {
        let mut graph = TaskGraph::new();
        let dependent = graph.task(TaskId::new("dependent"), TestTask::Dependent);
        let root = graph.task(TaskId::new("root"), TestTask::Root);
        graph.depends_on(dependent, root);

        let ordered = graph.ordered().unwrap();
        let ids = ordered
            .iter()
            .map(|node| graph.id(*node).to_string())
            .collect::<Vec<_>>();

        assert_eq!(ids, ["root", "dependent"]);
    }

    #[test]
    fn ordered_rejects_cycles() {
        let mut graph = TaskGraph::new();
        let first = graph.task(TaskId::new("first"), TestTask::Root);
        let second = graph.task(TaskId::new("second"), TestTask::Dependent);
        graph.depends_on(first, second);
        graph.depends_on(second, first);

        assert_eq!(graph.ordered(), Err(DependencyCycle));
        let error = execute_plan(
            graph,
            false,
            FailurePolicy::FailFast,
            |task| format!("{task:?}"),
            |_| Ok::<_, String>(TaskOutcome::Completed),
        )
        .unwrap_err();
        assert!(matches!(error, PlanError::Cycle));
        assert_eq!(error.to_string(), "the task plan has a dependency cycle");
    }

    #[test]
    fn execute_plan_blocks_dependents_after_failed_dependencies() {
        let mut graph = TaskGraph::new();
        let root = graph.task(TaskId::new("root"), TestTask::Root);
        let dependent = graph.task(TaskId::new("dependent"), TestTask::Dependent);
        let _independent = graph.task(TaskId::new("independent"), TestTask::Independent);
        graph.depends_on(dependent, root);

        let mut executed = Vec::new();
        let result = execute_plan(
            graph,
            false,
            FailurePolicy::Continue,
            |task| format!("{task:?}"),
            |task| {
                executed.push(*task);
                match task {
                    TestTask::Root => Err("root failed".to_string()),
                    TestTask::Dependent | TestTask::Independent => Ok(TaskOutcome::Completed),
                }
            },
        );

        assert_eq!(result.unwrap_err().to_string(), "root: root failed");
        assert_eq!(executed, [TestTask::Root, TestTask::Independent]);
    }

    #[test]
    fn execute_plan_keeps_each_failed_tasks_error() {
        #[derive(Debug, PartialEq)]
        enum Failure {
            Plain,
            Marker,
        }
        impl fmt::Display for Failure {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(match self {
                    Self::Plain => "plain failure",
                    Self::Marker => "marker failed",
                })
            }
        }

        let mut graph = TaskGraph::new();
        graph.task(TaskId::new("pkg:first"), TestTask::Root);
        graph.task(TaskId::new("pkg:second"), TestTask::Independent);
        let error = execute_plan(
            graph,
            false,
            FailurePolicy::Continue,
            |task| format!("{task:?}"),
            |task| match task {
                TestTask::Root => Err(Failure::Plain),
                _ => Err(Failure::Marker),
            },
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "pkg:first: plain failure\npkg:second: marker failed"
        );
        let failures = error.failures();
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].task, TaskId::new("pkg:first"));
        assert_eq!(failures[1].error, Failure::Marker);
    }

    #[test]
    fn execute_plan_runs_dependents_after_deliberately_skipped_dependencies() {
        let mut graph = TaskGraph::new();
        let root = graph.task(TaskId::new("root"), TestTask::Root);
        let dependent = graph.task(TaskId::new("dependent"), TestTask::Dependent);
        graph.depends_on(dependent, root);

        let mut executed = Vec::new();
        let result = execute_plan(
            graph,
            false,
            FailurePolicy::Continue,
            |task| format!("{task:?}"),
            |task| {
                executed.push(*task);
                Ok::<_, String>(match task {
                    TestTask::Root => TaskOutcome::skipped("nothing to build"),
                    TestTask::Dependent | TestTask::Independent => TaskOutcome::Completed,
                })
            },
        );

        assert!(result.is_ok());
        assert_eq!(executed, [TestTask::Root, TestTask::Dependent]);
    }

    #[test]
    fn the_summary_counts_each_outcome_in_plain_words() {
        let statuses = [
            TaskStatus::Succeeded,
            TaskStatus::Succeeded,
            TaskStatus::Failed,
            TaskStatus::Blocked,
            TaskStatus::Planned,
        ];
        let line = summary_line(statuses.into_iter());
        assert_eq!(line, "ok 2 / FAIL 1 / skip 0 / blocked 1");
        assert!(line.is_ascii());
    }

    #[test]
    #[should_panic(expected = "the plan already has a task named root")]
    fn a_second_task_with_one_id_is_refused() {
        let mut graph = TaskGraph::new();
        graph.task(TaskId::new("root"), TestTask::Root);
        graph.task(TaskId::new("root"), TestTask::Dependent);
    }
}
