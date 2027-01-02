#![allow(deprecated)] // Constructs GraphEvent with legacy trace_id/attempt fields during migration

use crate::checkpoint::Checkpoint;
use crate::checkpoint_store::{CheckpointStore, RunStatus, RunSummary};
use crate::command::{Navigation, NodeOutput, SendOp};
use crate::config::GraphConfig;
use crate::edge::EdgeType;
use crate::error::{AgentGraphError, CheckpointStoreOperation, Result};
use crate::event_sink::{EventSink, GraphEvent, NodeOutcomeKind};
use crate::graph::{AgentGraph, END, START};
use crate::interrupt::{ExecutionResult, InterruptCheckpoint};
use crate::retry::RetryPolicy;
use crate::router::RouterOutput;
use crate::state::AgentState;
use crate::stream::StreamEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

fn checkpoint_store_error(
    operation: CheckpointStoreOperation,
    error: AgentGraphError,
) -> AgentGraphError {
    AgentGraphError::CheckpointStore {
        operation,
        message: error.to_string(),
    }
}

/// State key that holds the steps a paused run still has to do, if a
/// [`Navigation::Send`] gave any of them input of its own. Resuming takes it out.
const PENDING_SENDS: &str = "__pending_sends__";

/// A step of the next round.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlannedStep {
    node: String,
    /// Values that only this step sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<HashMap<String, Value>>,
}

impl From<String> for PlannedStep {
    fn from(node: String) -> Self {
        Self { node, input: None }
    }
}

impl From<SendOp> for PlannedStep {
    fn from(op: SendOp) -> Self {
        Self {
            node: op.node,
            input: Some(op.state),
        }
    }
}

fn step_names(steps: &[PlannedStep]) -> Vec<String> {
    steps.iter().map(|step| step.node.clone()).collect()
}

/// Where a run begins.
enum RunStart {
    Node(String),
    Paused(InterruptCheckpoint),
}

/// Where a run paused.
struct PausePoint {
    /// The step that the pause is about.
    step: String,
    /// Whether that step still has to run.
    before: bool,
    iteration: usize,
    /// The steps to go on with.
    steps: Vec<String>,
}

/// What a finished parallel branch hands back.
struct BranchResult {
    index: usize,
    name: String,
    /// The branch's state as its step found it.
    before: HashMap<String, Value>,
    state: AgentState,
    output: NodeOutput,
}

/// Execution-related methods on AgentGraph.
impl AgentGraph {
    fn unstarted_run_summary(&self, trace_ctx: stack_ids::TraceCtx) -> RunSummary {
        let now = chrono::Utc::now();
        RunSummary {
            // An empty ID is reserved for a run that was never persisted.
            run_id: String::new(),
            graph_name: self
                .graph_name
                .clone()
                .unwrap_or_else(|| "unnamed".to_string()),
            status: RunStatus::Failed,
            total_nodes_executed: 0,
            total_attempts: 0,
            failed_attempts: 0,
            trace_id: Some(trace_ctx.to_legacy_trace_id().to_string()),
            trace_ctx: Some(trace_ctx),
            started_at: now,
            finished_at: Some(now),
        }
    }

    /// Execute the graph starting from a specific node.
    pub async fn execute(&self, start_node: &str, state: AgentState) -> Result<AgentState> {
        self.execute_with_config(start_node, state, GraphConfig::default())
            .await
    }

    /// Execute the graph and return a structured run summary alongside the result.
    pub async fn execute_with_summary(
        &self,
        start_node: &str,
        state: AgentState,
        config: GraphConfig,
    ) -> (Result<AgentState>, RunSummary) {
        let start = RunStart::Node(start_node.to_string());
        let (result, summary, _) = self.run_from(start, state, config).await;
        (result, summary)
    }

    async fn run_from(
        &self,
        start: RunStart,
        state: AgentState,
        config: GraphConfig,
    ) -> (Result<AgentState>, RunSummary, Option<PausePoint>) {
        self.register_reducers_on_state(&state).await;
        let trace_ctx = config.resolve_trace_ctx();
        let run_id = match self.create_run_id().await {
            Ok(run_id) => run_id,
            Err(error) => return (Err(error), self.unstarted_run_summary(trace_ctx), None),
        };
        let event_sink = self.resolve_event_sink(None);
        let cancel = Arc::new(AtomicBool::new(false));

        let executor = GraphExecutor {
            graph: self,
            state,
            config,
            iteration: 0,
            event_sink,
            run_id,
            trace_ctx,
            cancel_flag: cancel,
            started_at: chrono::Utc::now(),
            total_attempts: 0,
            failed_attempts: 0,
            executed_nodes: HashSet::new(),
            paused: None,
        };

        executor.execute(start).await
    }

    /// Execute the graph with a runtime config.
    pub async fn execute_with_config(
        &self,
        start_node: &str,
        state: AgentState,
        config: GraphConfig,
    ) -> Result<AgentState> {
        let (result, _summary) = self.execute_with_summary(start_node, state, config).await;
        result
    }

    /// Execute the graph with interrupt support.
    pub async fn execute_with_interrupt(
        &self,
        start_node: &str,
        state: AgentState,
        config: GraphConfig,
    ) -> ExecutionResult {
        self.run_interruptible(RunStart::Node(start_node.to_string()), state, config)
            .await
    }

    /// Resume from an interrupt without checking the graph's topology.
    pub(crate) async fn resume_run(
        &self,
        state: AgentState,
        config: GraphConfig,
        checkpoint: InterruptCheckpoint,
    ) -> Result<AgentState> {
        let (result, _summary, _) = self
            .run_from(RunStart::Paused(checkpoint), state, config)
            .await;
        result
    }

    /// Resume execution from an interrupt checkpoint, with interrupt support.
    ///
    /// Like [`resume`](Self::resume), for a graph that may pause again: the next
    /// pause comes back as [`ExecutionResult::Interrupted`], with a checkpoint to
    /// resume from.
    pub async fn resume_with_interrupt(
        &self,
        state: AgentState,
        config: GraphConfig,
        checkpoint: InterruptCheckpoint,
    ) -> ExecutionResult {
        if let Err(error) = self.check_same_graph(&checkpoint) {
            return ExecutionResult::Failed { error, state };
        }
        self.run_interruptible(RunStart::Paused(checkpoint), state, config)
            .await
    }

    async fn run_interruptible(
        &self,
        start: RunStart,
        state: AgentState,
        config: GraphConfig,
    ) -> ExecutionResult {
        let state_clone = state.clone();
        let (result, _summary, paused) = self.run_from(start, state, config).await;
        match result {
            Ok(final_state) => ExecutionResult::Complete(final_state),
            Err(AgentGraphError::InterruptError {
                ref node,
                ref value,
            }) => ExecutionResult::Interrupted {
                state: state_clone,
                node: node.clone(),
                interrupt_value: value.clone(),
                checkpoint_data: paused.map(|paused| InterruptCheckpoint {
                    resume_node: paused.step,
                    resume_before: paused.before,
                    iteration: paused.iteration,
                    active_nodes: paused.steps,
                    graph_hash: Some(self.compute_graph_hash()),
                }),
            },
            // AG-001: Preserve ordinary errors as Failed, not Complete.
            // Only InterruptError maps to Interrupted; everything else
            // is a real failure that must not be silently erased.
            Err(e) => ExecutionResult::Failed {
                error: e,
                state: state_clone,
            },
        }
    }

    /// Execute with cancellation support using an Arc-wrapped graph.
    pub fn execute_cancellable(
        self: Arc<Self>,
        start_node: &str,
        state: AgentState,
        config: GraphConfig,
    ) -> (tokio::task::JoinHandle<Result<AgentState>>, Arc<AtomicBool>) {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = cancel.clone();
        let start = start_node.to_string();
        let graph = self;

        let handle = tokio::spawn(async move {
            graph.register_reducers_on_state(&state).await;
            let trace_ctx = config.resolve_trace_ctx();
            let run_id = graph.create_run_id().await?;
            let event_sink = graph.resolve_event_sink(None);

            let executor = GraphExecutor {
                graph: &graph,
                state,
                config,
                iteration: 0,
                event_sink,
                run_id,
                trace_ctx,
                cancel_flag: cancel_clone,
                started_at: chrono::Utc::now(),
                total_attempts: 0,
                failed_attempts: 0,
                executed_nodes: HashSet::new(),
                paused: None,
            };

            let (result, _, _) = executor.execute(RunStart::Node(start)).await;
            result
        });

        (handle, cancel)
    }

    /// Execute with streaming using Arc-wrapped graph.
    /// Returns a join handle for the result and a receiver for events.
    pub fn stream(
        self: Arc<Self>,
        start_node: &str,
        state: AgentState,
        config: GraphConfig,
    ) -> (
        tokio::task::JoinHandle<Result<AgentState>>,
        mpsc::Receiver<StreamEvent>,
    ) {
        let (tx, rx) = mpsc::channel(256);
        let start = start_node.to_string();
        let graph = self;

        let handle = tokio::spawn(async move {
            graph.register_reducers_on_state(&state).await;
            let trace_ctx = config.resolve_trace_ctx();
            let run_id = graph.create_run_id().await?;
            let event_sink = graph.resolve_event_sink(Some(tx));
            let cancel = Arc::new(AtomicBool::new(false));

            let executor = GraphExecutor {
                graph: &graph,
                state,
                config,
                iteration: 0,
                event_sink,
                run_id,
                trace_ctx,
                cancel_flag: cancel,
                started_at: chrono::Utc::now(),
                total_attempts: 0,
                failed_attempts: 0,
                executed_nodes: HashSet::new(),
                paused: None,
            };

            let (result, _, _) = executor.execute(RunStart::Node(start)).await;
            result
        });

        (handle, rx)
    }
}

/// Internal executor that runs the graph using superstep-based execution.
struct GraphExecutor<'a> {
    graph: &'a AgentGraph,
    state: AgentState,
    config: GraphConfig,
    iteration: usize,
    event_sink: Arc<dyn EventSink>,
    run_id: String,
    /// Canonical trace context resolved from config at execution start.
    /// The legacy `trace_id: String` is derived on demand via
    /// `self.trace_ctx.to_legacy_trace_id().to_string()` at event emission sites.
    trace_ctx: stack_ids::TraceCtx,
    cancel_flag: Arc<AtomicBool>,
    started_at: chrono::DateTime<chrono::Utc>,
    total_attempts: usize,
    failed_attempts: usize,
    executed_nodes: HashSet<String>,
    paused: Option<PausePoint>,
}

impl<'a> GraphExecutor<'a> {
    /// Derive the legacy trace_id string from the canonical TraceCtx.
    fn legacy_trace_id(&self) -> String {
        self.trace_ctx.to_legacy_trace_id().to_string()
    }

    async fn execute(
        mut self,
        start: RunStart,
    ) -> (Result<AgentState>, RunSummary, Option<PausePoint>) {
        // Derive legacy trace_id once at the run-level compatibility boundary.
        let run_legacy_tid = self.legacy_trace_id();

        // Emit run start
        self.event_sink.emit(GraphEvent::RunStart {
            run_id: self.run_id.clone(),
            trace_id: run_legacy_tid.clone(),
            trace_ctx: Some(self.trace_ctx.clone()),
            graph_name: self.graph.graph_name.clone(),
        });

        let mut result = self.execute_inner(start).await;

        // A configured checkpoint store is part of the execution contract.
        // Do not report success (or a durable failure) if its terminal state
        // could not be persisted.
        if let Some(ref store) = self.graph.checkpoint_store {
            let terminal_result = match &result {
                Ok(_) => store.complete_run(&self.run_id).await.map_err(|error| {
                    checkpoint_store_error(CheckpointStoreOperation::CompleteRun, error)
                }),
                Err(AgentGraphError::Cancelled) => store
                    .fail_run(&self.run_id, "cancelled")
                    .await
                    .map_err(|error| {
                        checkpoint_store_error(CheckpointStoreOperation::FailRun, error)
                    }),
                Err(error) => store
                    .fail_run(&self.run_id, &error.to_string())
                    .await
                    .map_err(|error| {
                        checkpoint_store_error(CheckpointStoreOperation::FailRun, error)
                    }),
            };
            if let Err(error) = terminal_result {
                result = Err(error);
            }
        }

        let status = match &result {
            Ok(_) => RunStatus::Completed,
            Err(AgentGraphError::Cancelled) => RunStatus::Cancelled,
            Err(AgentGraphError::InterruptError { .. }) => RunStatus::Interrupted,
            Err(_) => RunStatus::Failed,
        };

        let summary = self.build_run_summary(status, run_legacy_tid.clone());

        // Emit run end
        self.event_sink.emit(GraphEvent::RunEnd {
            run_id: self.run_id.clone(),
            trace_id: run_legacy_tid,
            trace_ctx: Some(self.trace_ctx.clone()),
        });

        (result, summary, self.paused)
    }

    /// The first round of a run, and the steps in it whose "before" pause is
    /// already answered.
    async fn first_round(
        &mut self,
        start: RunStart,
    ) -> Result<(Vec<PlannedStep>, HashSet<String>)> {
        let sends = self.state.remove(PENDING_SENDS).await;
        let checkpoint = match start {
            RunStart::Node(node) if node == START => {
                let targets = self.get_edge_targets(START).await?;
                return Ok((
                    targets.into_iter().map(PlannedStep::from).collect(),
                    HashSet::new(),
                ));
            }
            RunStart::Node(node) => return Ok((vec![node.into()], HashSet::new())),
            RunStart::Paused(checkpoint) => checkpoint,
        };

        self.iteration = checkpoint.iteration;
        if checkpoint.active_nodes.is_empty() {
            // Made by an earlier version, which recorded only the step.
            let answered = HashSet::from([checkpoint.resume_node.clone()]);
            return Ok((vec![checkpoint.resume_node.into()], answered));
        }

        // Steps are asked about in order, so those after the paused one haven't
        // been asked about yet.
        let asked = checkpoint
            .active_nodes
            .iter()
            .position(|node| *node == checkpoint.resume_node)
            .filter(|_| checkpoint.resume_before)
            .map_or(0, |index| index + 1);
        let answered = checkpoint.active_nodes[..asked].iter().cloned().collect();

        let sends: Option<Vec<PlannedStep>> = match sends {
            Some(sends) => Some(serde_json::from_value(sends)?),
            None => None,
        };
        let steps = sends
            .filter(|steps| step_names(steps) == checkpoint.active_nodes)
            .unwrap_or_else(|| {
                checkpoint
                    .active_nodes
                    .into_iter()
                    .map(PlannedStep::from)
                    .collect()
            });
        Ok((steps, answered))
    }

    /// Note where this run pauses, so that it can go on from there.
    async fn pause_at(
        &mut self,
        step: &str,
        before: bool,
        mut steps: Vec<PlannedStep>,
    ) -> Result<()> {
        steps.retain(|step| step.node != END);
        if steps.iter().any(|step| step.input.is_some()) {
            self.state
                .set_raw(PENDING_SENDS, serde_json::to_value(&steps)?)
                .await?;
        }
        if steps.is_empty() {
            steps.push(END.to_string().into());
        }
        self.paused = Some(PausePoint {
            step: step.to_string(),
            before,
            iteration: if before {
                self.iteration
            } else {
                self.iteration + 1
            },
            steps: step_names(&steps),
        });
        Ok(())
    }

    async fn execute_inner(&mut self, start: RunStart) -> Result<AgentState> {
        let (mut current_superstep, mut answered) = self.first_round(start).await?;

        // The limits count from here, also in a resumed run.
        let first_iteration = self.iteration;
        let mut step_number: usize = self.iteration;
        let max_iter = self.config.recursion_limit.min(self.graph.max_iterations);

        // Derive legacy trace_id once for all superstep-level events in this execution.
        let loop_legacy_tid = self.legacy_trace_id();

        loop {
            current_superstep.retain(|step| step.node != END);

            if current_superstep.is_empty() {
                break;
            }

            // Check cancellation
            if self.cancel_flag.load(Ordering::Relaxed) {
                return Err(AgentGraphError::Cancelled);
            }

            // Check max iterations
            let iterations = self.iteration - first_iteration;
            if iterations >= max_iter {
                return Err(AgentGraphError::MaxIterationsExceeded {
                    current: iterations,
                    max: max_iter,
                });
            }

            // Cycle detection
            if self.graph.enable_cycle_detection && iterations > max_iter * 2 {
                return Err(AgentGraphError::CycleDetected {
                    path: step_names(&current_superstep),
                });
            }

            // Emit superstep start
            self.event_sink.emit(GraphEvent::SuperstepStart {
                run_id: self.run_id.clone(),
                trace_id: loop_legacy_tid.clone(),
                trace_ctx: Some(self.trace_ctx.clone()),
                step: step_number,
                nodes: step_names(&current_superstep),
            });

            // Check interrupt_before
            if let Some(ref interrupt_cfg) = self.graph.interrupt_config {
                for PlannedStep {
                    node: node_name, ..
                } in &current_superstep
                {
                    if interrupt_cfg.should_interrupt_before(node_name)
                        && !answered.contains(node_name)
                    {
                        self.pause_at(node_name, true, current_superstep.clone())
                            .await?;

                        self.event_sink.emit(GraphEvent::InterruptRaised {
                            run_id: self.run_id.clone(),
                            trace_id: loop_legacy_tid.clone(),
                            trace_ctx: Some(self.trace_ctx.clone()),
                            node_id: node_name.clone(),
                            kind: "before".to_string(),
                            payload: Value::Null,
                        });

                        // Save legacy checkpoint
                        if let Some(ref checkpointer) = self.graph.checkpointer {
                            if let Some(ref thread_id) = self.config.thread_id {
                                let cp = Checkpoint {
                                    execution_id: thread_id.clone(),
                                    timestamp: chrono::Utc::now(),
                                    current_node: node_name.clone(),
                                    iteration: self.iteration,
                                    state: self.state.snapshot().await,
                                    step_number,
                                    active_nodes: step_names(&current_superstep),
                                };
                                checkpointer.save(&cp).await.map_err(|error| {
                                    AgentGraphError::CheckpointError(format!(
                                        "legacy checkpoint save failed: {error}"
                                    ))
                                })?;
                            }
                        }

                        // Save state to checkpoint store
                        if let Some(ref store) = self.graph.checkpoint_store {
                            let state_data = self.state.export().await;
                            store
                                .save_state_snapshot(&self.run_id, &state_data)
                                .await
                                .map_err(|error| {
                                    checkpoint_store_error(
                                        CheckpointStoreOperation::SaveStateSnapshot,
                                        error,
                                    )
                                })?;
                        }

                        return Err(AgentGraphError::InterruptError {
                            node: node_name.clone(),
                            value: None,
                        });
                    }
                }
            }

            answered.clear();

            // Execute the superstep
            let mut next_nodes: Vec<PlannedStep> = Vec::new();

            if let [PlannedStep { node, input: None }] = current_superstep.as_slice() {
                let node_name = node.as_str();
                let output = match self.execute_single_node(node_name).await {
                    Ok(output) => output,
                    Err(error) => {
                        if matches!(error, AgentGraphError::InterruptError { .. }) {
                            self.pause_at(node_name, true, current_superstep.clone())
                                .await?;
                        }
                        return Err(error);
                    }
                };
                let targets = self.resolve_output(node_name, output).await?;
                next_nodes.extend(targets);
            } else {
                // Parallel execution
                let mut join_set = tokio::task::JoinSet::new();
                let max_parallelism = self.config.max_parallelism.max(1);
                let mut pending = current_superstep.iter().enumerate();

                for (index, step) in pending.by_ref().take(max_parallelism) {
                    self.spawn_parallel_branch(&mut join_set, index, step)
                        .await?;
                }

                let mut branch_results: Vec<BranchResult> = Vec::new();
                let mut active_branches: BTreeMap<usize, String> = current_superstep
                    .iter()
                    .map(|step| step.node.clone())
                    .enumerate()
                    .take(max_parallelism)
                    .collect();
                while let Some(result) = join_set.join_next().await {
                    let inner = result.map_err(|e| AgentGraphError::ExecutionError(e.to_string()));
                    let branch = match inner {
                        Ok(Ok(branch)) => {
                            active_branches.remove(&branch.index);
                            branch
                        }
                        Ok(Err((index, error))) => {
                            self.failed_attempts += 1;
                            // A branch failure is terminal for this superstep. Abort every
                            // still-running sibling and drain the JoinSet before returning so
                            // no task can continue producing effects after the parent fails.
                            join_set.abort_all();
                            while join_set.join_next().await.is_some() {}
                            for node_id in active_branches.into_values() {
                                self.event_sink.emit(GraphEvent::NodeEnd {
                                    run_id: self.run_id.clone(),
                                    trace_id: self.legacy_trace_id(),
                                    trace_ctx: Some(self.trace_ctx.clone()),
                                    node_id,
                                    outcome: NodeOutcomeKind::Interrupted,
                                    attempt_id: None,
                                    trial_id: None,
                                });
                            }
                            self.event_sink.emit(GraphEvent::ParallelCancellation {
                                run_id: self.run_id.clone(),
                                trace_id: self.legacy_trace_id(),
                                trace_ctx: Some(self.trace_ctx.clone()),
                                external_effects_may_have_escaped: true,
                            });
                            // What the other branches did was not merged, so the
                            // whole round runs again.
                            if matches!(error, AgentGraphError::InterruptError { .. }) {
                                self.pause_at(
                                    &current_superstep[index].node,
                                    true,
                                    current_superstep.clone(),
                                )
                                .await?;
                            }
                            return Err(error);
                        }
                        Err(error) => {
                            self.failed_attempts += 1;
                            join_set.abort_all();
                            while join_set.join_next().await.is_some() {}
                            for node_id in active_branches.into_values() {
                                self.event_sink.emit(GraphEvent::NodeEnd {
                                    run_id: self.run_id.clone(),
                                    trace_id: self.legacy_trace_id(),
                                    trace_ctx: Some(self.trace_ctx.clone()),
                                    node_id,
                                    outcome: NodeOutcomeKind::Interrupted,
                                    attempt_id: None,
                                    trial_id: None,
                                });
                            }
                            self.event_sink.emit(GraphEvent::ParallelCancellation {
                                run_id: self.run_id.clone(),
                                trace_id: self.legacy_trace_id(),
                                trace_ctx: Some(self.trace_ctx.clone()),
                                external_effects_may_have_escaped: true,
                            });
                            return Err(error);
                        }
                    };
                    branch_results.push(branch);

                    if let Some((index, step)) = pending.next() {
                        active_branches.insert(index, step.node.clone());
                        self.spawn_parallel_branch(&mut join_set, index, step)
                            .await?;
                    }
                }

                branch_results.sort_by_key(|branch| branch.index);

                for branch in &branch_results {
                    self.state
                        .merge_branch(&branch.before, &branch.state)
                        .await?;
                }

                for branch in branch_results {
                    let targets = self.resolve_output(&branch.name, branch.output).await?;
                    next_nodes.extend(targets);
                }
            }

            // Two branches that lead to the same step run it once. A step with
            // input of its own is never the same as another.
            let mut seen = HashSet::new();
            next_nodes.retain(|step| step.input.is_some() || seen.insert(step.node.clone()));

            // Check interrupt_after
            if let Some(ref interrupt_cfg) = self.graph.interrupt_config {
                for PlannedStep {
                    node: node_name, ..
                } in &current_superstep
                {
                    if interrupt_cfg.should_interrupt_after(node_name) {
                        self.pause_at(node_name, false, next_nodes.clone()).await?;

                        if let Some(ref checkpointer) = self.graph.checkpointer {
                            if let Some(ref thread_id) = self.config.thread_id {
                                let cp = Checkpoint {
                                    execution_id: thread_id.clone(),
                                    timestamp: chrono::Utc::now(),
                                    current_node: node_name.clone(),
                                    iteration: self.iteration,
                                    state: self.state.snapshot().await,
                                    step_number,
                                    active_nodes: step_names(&next_nodes),
                                };
                                checkpointer.save(&cp).await.map_err(|error| {
                                    AgentGraphError::CheckpointError(format!(
                                        "legacy checkpoint save failed: {error}"
                                    ))
                                })?;
                            }
                        }

                        if let Some(ref store) = self.graph.checkpoint_store {
                            let state_data = self.state.export().await;
                            store
                                .save_state_snapshot(&self.run_id, &state_data)
                                .await
                                .map_err(|error| {
                                    checkpoint_store_error(
                                        CheckpointStoreOperation::SaveStateSnapshot,
                                        error,
                                    )
                                })?;
                        }

                        return Err(AgentGraphError::InterruptError {
                            node: node_name.clone(),
                            value: None,
                        });
                    }
                }
            }

            // Save checkpoint after superstep
            if let Some(ref checkpointer) = self.graph.checkpointer {
                if let Some(ref thread_id) = self.config.thread_id {
                    let current = current_superstep
                        .first()
                        .map(|step| step.node.clone())
                        .unwrap_or_default();
                    let cp = Checkpoint {
                        execution_id: thread_id.clone(),
                        timestamp: chrono::Utc::now(),
                        current_node: current,
                        iteration: self.iteration,
                        state: self.state.snapshot().await,
                        step_number,
                        active_nodes: step_names(&next_nodes),
                    };
                    checkpointer.save(&cp).await.map_err(|error| {
                        AgentGraphError::CheckpointError(format!(
                            "legacy checkpoint save failed: {error}"
                        ))
                    })?;
                }
            }

            // Save state snapshot to new checkpoint store
            if let Some(ref store) = self.graph.checkpoint_store {
                let state_data = self.state.export().await;
                store
                    .save_state_snapshot(&self.run_id, &state_data)
                    .await
                    .map_err(|error| {
                        checkpoint_store_error(CheckpointStoreOperation::SaveStateSnapshot, error)
                    })?;
            }

            // Emit superstep end
            self.event_sink.emit(GraphEvent::SuperstepEnd {
                run_id: self.run_id.clone(),
                trace_id: loop_legacy_tid.clone(),
                trace_ctx: Some(self.trace_ctx.clone()),
                step: step_number,
            });

            self.iteration += 1;
            step_number += 1;
            current_superstep = next_nodes;
        }

        Ok(self.state.clone())
    }

    /// Execute a single node (sequential path).
    async fn execute_single_node(&mut self, name: &str) -> Result<NodeOutput> {
        self.total_attempts += 1;
        self.executed_nodes.insert(name.to_string());
        let node = self
            .graph
            .nodes
            .get(name)
            .cloned()
            .ok_or_else(|| AgentGraphError::NodeNotFound(name.to_string()))?;

        // AttemptId is stable across the whole retry family (I031).
        let canonical_attempt_id = stack_ids::AttemptId::generate();
        let family_attempt = self.total_attempts as u32;

        // Derive legacy trace_id once at the compatibility boundary for all
        // events emitted during this node execution.
        let legacy_tid = self.legacy_trace_id();
        let trace_ctx = Some(self.trace_ctx.clone());
        let node_name = name.to_string();
        let retry = self.graph.retry_policies.get(name).cloned();

        let before = self.state.export().await;
        let outcome = if let Some(ref executor) = self.graph.executor {
            let executor = executor.clone();
            let state = self.state.clone();
            let config = self.config.clone();
            execute_node_attempt_family(
                move || {
                    let executor = executor.clone();
                    let node = node.clone();
                    let state = state.clone();
                    let config = config.clone();
                    async move { executor.execute_node(node, state, config).await }
                },
                retry,
                self.cancel_flag.clone(),
                self.state.clone(),
                self.event_sink.clone(),
                self.graph.checkpoint_store.clone(),
                self.run_id.clone(),
                node_name.clone(),
                legacy_tid.clone(),
                trace_ctx.clone(),
                family_attempt,
                canonical_attempt_id.clone(),
            )
            .await
        } else {
            let state = self.state.clone();
            let config = self.config.clone();
            execute_node_attempt_family(
                move || {
                    let node = node.clone();
                    let state = state.clone();
                    let config = config.clone();
                    async move { node.execute(&state, &config).await }
                },
                retry,
                self.cancel_flag.clone(),
                self.state.clone(),
                self.event_sink.clone(),
                self.graph.checkpoint_store.clone(),
                self.run_id.clone(),
                node_name.clone(),
                legacy_tid.clone(),
                trace_ctx.clone(),
                family_attempt,
                canonical_attempt_id.clone(),
            )
            .await
        };

        match outcome {
            Ok(outcome) => {
                // Track state updates for events
                let after = self.state.export().await;
                let mut updates = HashMap::new();
                for (key, val) in &after {
                    match before.get(key) {
                        Some(old_val) if old_val != val => {
                            updates.insert(key.clone(), val.clone());
                        }
                        None => {
                            updates.insert(key.clone(), val.clone());
                        }
                        _ => {}
                    }
                }
                if !updates.is_empty() {
                    self.event_sink.emit(GraphEvent::StateUpdate {
                        run_id: self.run_id.clone(),
                        trace_id: legacy_tid.clone(),
                        trace_ctx: trace_ctx.clone(),
                        node_id: node_name.clone(),
                        updates,
                    });
                }

                self.event_sink.emit(GraphEvent::NodeEnd {
                    run_id: self.run_id.clone(),
                    trace_id: legacy_tid.clone(),
                    trace_ctx,
                    node_id: node_name,
                    outcome: NodeOutcomeKind::Success,
                    attempt_id: Some(canonical_attempt_id),
                    trial_id: Some(outcome.trial_id),
                });
                Ok(outcome.output)
            }
            Err(failure) => {
                self.failed_attempts += 1;
                self.event_sink.emit(GraphEvent::NodeEnd {
                    run_id: self.run_id.clone(),
                    trace_id: legacy_tid,
                    trace_ctx,
                    node_id: node_name,
                    outcome: failure.outcome,
                    attempt_id: Some(canonical_attempt_id),
                    trial_id: Some(failure.trial_id),
                });
                Err(failure.error)
            }
        }
    }

    /// Resolve the output of a node to the steps that come next.
    async fn resolve_output(
        &self,
        node_name: &str,
        output: NodeOutput,
    ) -> Result<Vec<PlannedStep>> {
        let goto = match output {
            NodeOutput::Done => Navigation::Default,
            NodeOutput::Command(cmd) => cmd.goto,
        };
        let names = match goto {
            Navigation::Default => self.get_edge_targets(node_name).await?,
            Navigation::Node(n) => vec![n],
            Navigation::Nodes(ns) => ns,
            Navigation::End => vec![END.to_string()],
            Navigation::Send(ops) => return Ok(ops.into_iter().map(PlannedStep::from).collect()),
        };
        Ok(names.into_iter().map(PlannedStep::from).collect())
    }

    /// Get all edge targets from a node.
    async fn get_edge_targets(&self, node_name: &str) -> Result<Vec<String>> {
        let mut targets = Vec::new();
        if let Some(edge_list) = self.graph.edges.get(node_name) {
            for edge in edge_list {
                match edge {
                    EdgeType::Normal(to) => targets.push(to.clone()),
                    EdgeType::Conditional(router) => {
                        match router.route(&self.state, &self.config).await? {
                            RouterOutput::Next(Some(n)) => targets.push(n),
                            RouterOutput::Next(None) => {}
                            RouterOutput::FanOut(ns) => targets.extend(ns),
                        }
                    }
                }
            }
        }
        Ok(targets)
    }

    async fn spawn_parallel_branch(
        &mut self,
        join_set: &mut tokio::task::JoinSet<
            std::result::Result<BranchResult, (usize, AgentGraphError)>,
        >,
        index: usize,
        step: &PlannedStep,
    ) -> Result<()> {
        let node_name = step.node.as_str();
        self.total_attempts += 1;
        self.executed_nodes.insert(node_name.to_string());

        let forked_state = self.state.fork_branch(step.input.as_ref()).await?;
        let node = self
            .graph
            .nodes
            .get(node_name)
            .cloned()
            .ok_or_else(|| AgentGraphError::NodeNotFound(node_name.to_string()))?;
        let config = self.config.clone();
        let name = node_name.to_string();
        let retry_policy = self.graph.retry_policies.get(node_name).cloned();
        let event_sink = self.event_sink.clone();
        let run_id = self.run_id.clone();
        let trace_id = self.legacy_trace_id();
        let trace_ctx = Some(self.trace_ctx.clone());
        let checkpoint_store = self.graph.checkpoint_store.clone();
        let node_attempt_count = self.total_attempts as u32;
        let cancel_flag = self.cancel_flag.clone();

        if let Some(ref executor) = self.graph.executor {
            let exec = executor.clone();
            join_set.spawn(async move {
                // AttemptId is stable across the retry family (I031).
                let canonical_attempt_id = stack_ids::AttemptId::generate();

                let before = forked_state.export().await;
                let execution_state = forked_state.clone();
                let outcome = execute_node_attempt_family(
                    move || {
                        let exec = exec.clone();
                        let node = node.clone();
                        let forked_state = execution_state.clone();
                        let config = config.clone();
                        async move { exec.execute_node(node, forked_state, config).await }
                    },
                    retry_policy,
                    cancel_flag.clone(),
                    forked_state.clone(),
                    event_sink.clone(),
                    checkpoint_store.clone(),
                    run_id.clone(),
                    name.clone(),
                    trace_id.clone(),
                    trace_ctx.clone(),
                    node_attempt_count,
                    canonical_attempt_id.clone(),
                )
                .await;

                match outcome {
                    Ok(outcome) => {
                        let after = forked_state.export().await;
                        let mut updates = HashMap::new();
                        for (key, val) in &after {
                            match before.get(key) {
                                Some(old_val) if old_val != val => {
                                    updates.insert(key.clone(), val.clone());
                                }
                                None => {
                                    updates.insert(key.clone(), val.clone());
                                }
                                _ => {}
                            }
                        }
                        if !updates.is_empty() {
                            event_sink.emit(GraphEvent::StateUpdate {
                                run_id: run_id.clone(),
                                trace_id: trace_id.clone(),
                                trace_ctx: trace_ctx.clone(),
                                node_id: name.clone(),
                                updates,
                            });
                        }

                        event_sink.emit(GraphEvent::NodeEnd {
                            run_id: run_id.clone(),
                            trace_id: trace_id.clone(),
                            trace_ctx: trace_ctx.clone(),
                            node_id: name.clone(),
                            outcome: NodeOutcomeKind::Success,
                            attempt_id: Some(canonical_attempt_id),
                            trial_id: Some(outcome.trial_id),
                        });

                        Ok(BranchResult {
                            index,
                            name,
                            before,
                            state: forked_state,
                            output: outcome.output,
                        })
                    }
                    Err(failure) => {
                        event_sink.emit(GraphEvent::NodeEnd {
                            run_id: run_id.clone(),
                            trace_id: trace_id.clone(),
                            trace_ctx: trace_ctx.clone(),
                            node_id: name.clone(),
                            outcome: failure.outcome,
                            attempt_id: Some(canonical_attempt_id),
                            trial_id: Some(failure.trial_id),
                        });
                        Err((index, failure.error))
                    }
                }
            });
        } else {
            join_set.spawn(async move {
                // AttemptId is stable across the retry family (I031).
                let canonical_attempt_id = stack_ids::AttemptId::generate();

                let before = forked_state.export().await;
                let execution_state = forked_state.clone();
                let outcome = execute_node_attempt_family(
                    move || {
                        let node = node.clone();
                        let forked_state = execution_state.clone();
                        let config = config.clone();
                        async move { node.execute(&forked_state, &config).await }
                    },
                    retry_policy,
                    cancel_flag.clone(),
                    forked_state.clone(),
                    event_sink.clone(),
                    checkpoint_store.clone(),
                    run_id.clone(),
                    name.clone(),
                    trace_id.clone(),
                    trace_ctx.clone(),
                    node_attempt_count,
                    canonical_attempt_id.clone(),
                )
                .await;

                match outcome {
                    Ok(outcome) => {
                        let after = forked_state.export().await;
                        let mut updates = HashMap::new();
                        for (key, val) in &after {
                            match before.get(key) {
                                Some(old_val) if old_val != val => {
                                    updates.insert(key.clone(), val.clone());
                                }
                                None => {
                                    updates.insert(key.clone(), val.clone());
                                }
                                _ => {}
                            }
                        }
                        if !updates.is_empty() {
                            event_sink.emit(GraphEvent::StateUpdate {
                                run_id: run_id.clone(),
                                trace_id: trace_id.clone(),
                                trace_ctx: trace_ctx.clone(),
                                node_id: name.clone(),
                                updates,
                            });
                        }

                        event_sink.emit(GraphEvent::NodeEnd {
                            run_id: run_id.clone(),
                            trace_id: trace_id.clone(),
                            trace_ctx: trace_ctx.clone(),
                            node_id: name.clone(),
                            outcome: NodeOutcomeKind::Success,
                            attempt_id: Some(canonical_attempt_id),
                            trial_id: Some(outcome.trial_id),
                        });

                        Ok(BranchResult {
                            index,
                            name,
                            before,
                            state: forked_state,
                            output: outcome.output,
                        })
                    }
                    Err(failure) => {
                        event_sink.emit(GraphEvent::NodeEnd {
                            run_id: run_id.clone(),
                            trace_id: trace_id.clone(),
                            trace_ctx: trace_ctx.clone(),
                            node_id: name.clone(),
                            outcome: failure.outcome,
                            attempt_id: Some(canonical_attempt_id),
                            trial_id: Some(failure.trial_id),
                        });
                        Err((index, failure.error))
                    }
                }
            });
        }

        Ok(())
    }

    /// Build the run summary. `legacy_tid` is the pre-derived legacy trace ID
    /// from the run-level compatibility boundary.
    fn build_run_summary(&self, status: RunStatus, legacy_tid: String) -> RunSummary {
        RunSummary {
            run_id: self.run_id.clone(),
            graph_name: self
                .graph
                .graph_name
                .clone()
                .unwrap_or_else(|| "unnamed".to_string()),
            status,
            total_nodes_executed: self.executed_nodes.len(),
            total_attempts: self.total_attempts,
            failed_attempts: self.failed_attempts,
            trace_id: Some(legacy_tid),
            trace_ctx: Some(self.trace_ctx.clone()),
            started_at: self.started_at,
            finished_at: Some(chrono::Utc::now()),
        }
    }
}

/// Successful execution outcome for a retry family.
struct AttemptFamilySuccess {
    output: NodeOutput,
    trial_id: stack_ids::TrialId,
}

/// Final failure for a retry family after the last concrete trial ends.
struct AttemptFamilyFailure {
    error: AgentGraphError,
    outcome: NodeOutcomeKind,
    trial_id: stack_ids::TrialId,
}

#[allow(clippy::too_many_arguments)]
async fn execute_node_attempt_family<ExecOnce, ExecFut>(
    mut exec_once: ExecOnce,
    retry: Option<RetryPolicy>,
    cancel_flag: Arc<AtomicBool>,
    state: AgentState,
    event_sink: Arc<dyn EventSink>,
    checkpoint_store: Option<Arc<dyn CheckpointStore>>,
    run_id: String,
    node_id: String,
    legacy_trace_id: String,
    trace_ctx: Option<stack_ids::TraceCtx>,
    family_attempt: u32,
    canonical_attempt_id: stack_ids::AttemptId,
) -> std::result::Result<AttemptFamilySuccess, AttemptFamilyFailure>
where
    ExecOnce: FnMut() -> ExecFut,
    ExecFut: Future<Output = Result<NodeOutput>>,
{
    let max_attempts = retry
        .as_ref()
        .map_or(1, |policy| policy.max_attempts.max(1));
    let fail = |error| AttemptFamilyFailure {
        error,
        outcome: NodeOutcomeKind::Failed,
        trial_id: stack_ids::TrialId::generate(),
    };
    let untried = match max_attempts {
        1 => None,
        _ => Some(state.retry_mark().await.map_err(fail)?),
    };

    for attempt_index in 0..max_attempts {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(AttemptFamilyFailure {
                error: AgentGraphError::Cancelled,
                outcome: NodeOutcomeKind::Interrupted,
                trial_id: stack_ids::TrialId::generate(),
            });
        }
        let trial_id = stack_ids::TrialId::generate();
        event_sink.emit(GraphEvent::NodeStart {
            run_id: run_id.clone(),
            trace_id: legacy_trace_id.clone(),
            trace_ctx: trace_ctx.clone(),
            node_id: node_id.clone(),
            attempt: family_attempt,
            attempt_id: Some(canonical_attempt_id.clone()),
            trial_id: Some(trial_id.clone()),
        });

        let checkpoint_attempt_id = if let Some(ref store) = checkpoint_store {
            let state_val = serde_json::to_value(&state.export().await).unwrap_or(Value::Null);
            match store
                .record_attempt(&run_id, &node_id, attempt_index as u32, &state_val)
                .await
            {
                Ok(attempt_id) => Some(attempt_id),
                Err(error) => {
                    return Err(AttemptFamilyFailure {
                        error: checkpoint_store_error(
                            CheckpointStoreOperation::RecordAttempt,
                            error,
                        ),
                        outcome: NodeOutcomeKind::Failed,
                        trial_id,
                    });
                }
            }
        } else {
            None
        };

        match exec_once().await {
            Ok(output) => {
                if let NodeOutput::Command(ref cmd) = output {
                    if let Some(ref updates) = cmd.update {
                        for (key, value) in updates {
                            if let Err(error) = state.set(key, value.clone()).await {
                                if let Some(ref store) = checkpoint_store {
                                    if let Some(ref attempt_id) = checkpoint_attempt_id {
                                        if let Err(store_error) =
                                            store.fail_attempt(attempt_id, &error.to_string()).await
                                        {
                                            return Err(AttemptFamilyFailure {
                                                error: checkpoint_store_error(
                                                    CheckpointStoreOperation::FailAttempt,
                                                    store_error,
                                                ),
                                                outcome: NodeOutcomeKind::Failed,
                                                trial_id: trial_id.clone(),
                                            });
                                        }
                                    }
                                }
                                return Err(AttemptFamilyFailure {
                                    error,
                                    outcome: NodeOutcomeKind::Failed,
                                    trial_id: trial_id.clone(),
                                });
                            }
                        }
                    }
                }

                if let Some(ref store) = checkpoint_store {
                    if let Some(ref attempt_id) = checkpoint_attempt_id {
                        let mut meta = HashMap::new();
                        meta.insert(
                            "trace_id".to_string(),
                            Value::String(legacy_trace_id.clone()),
                        );
                        let state_val =
                            serde_json::to_value(&state.export().await).unwrap_or(Value::Null);
                        if let Err(error) =
                            store.complete_attempt(attempt_id, &state_val, &meta).await
                        {
                            return Err(AttemptFamilyFailure {
                                error: checkpoint_store_error(
                                    CheckpointStoreOperation::CompleteAttempt,
                                    error,
                                ),
                                outcome: NodeOutcomeKind::Failed,
                                trial_id: trial_id.clone(),
                            });
                        }
                    }
                }

                return Ok(AttemptFamilySuccess { output, trial_id });
            }
            Err(error) => {
                if let Some(ref store) = checkpoint_store {
                    if let Some(ref attempt_id) = checkpoint_attempt_id {
                        if let Err(store_error) =
                            store.fail_attempt(attempt_id, &error.to_string()).await
                        {
                            return Err(AttemptFamilyFailure {
                                error: checkpoint_store_error(
                                    CheckpointStoreOperation::FailAttempt,
                                    store_error,
                                ),
                                outcome: NodeOutcomeKind::Failed,
                                trial_id,
                            });
                        }
                    }
                }

                let outcome = if matches!(&error, AgentGraphError::InterruptError { .. }) {
                    NodeOutcomeKind::Interrupted
                } else {
                    NodeOutcomeKind::Failed
                };

                // A step that asks for a pause has not failed.
                let should_retry = !matches!(outcome, NodeOutcomeKind::Interrupted)
                    && retry.as_ref().is_some_and(|policy| {
                        attempt_index + 1 < max_attempts && policy.should_retry(&error)
                    });

                if should_retry {
                    event_sink.emit(GraphEvent::NodeEnd {
                        run_id: run_id.clone(),
                        trace_id: legacy_trace_id.clone(),
                        trace_ctx: trace_ctx.clone(),
                        node_id: node_id.clone(),
                        outcome: outcome.clone(),
                        attempt_id: Some(canonical_attempt_id.clone()),
                        trial_id: Some(trial_id.clone()),
                    });
                    let Some(policy) = retry.as_ref() else {
                        return Err(AttemptFamilyFailure {
                            error,
                            outcome,
                            trial_id,
                        });
                    };
                    let delay = policy.delay_for_attempt(attempt_index);
                    let mut remaining = delay;
                    loop {
                        if cancel_flag.load(Ordering::SeqCst) {
                            return Err(AttemptFamilyFailure {
                                error: AgentGraphError::Cancelled,
                                outcome: NodeOutcomeKind::Interrupted,
                                trial_id,
                            });
                        }
                        let tick = std::time::Duration::from_millis(10).min(remaining);
                        tokio::time::sleep(tick).await;
                        if remaining <= tick {
                            break;
                        }
                        remaining -= tick;
                    }
                    if let Some(untried) = &untried {
                        state.undo_additions(untried).await.map_err(fail)?;
                    }
                } else {
                    return Err(AttemptFamilyFailure {
                        error,
                        outcome,
                        trial_id,
                    });
                }
            }
        }
    }

    Err(AttemptFamilyFailure {
        error: AgentGraphError::ExecutionError("Retry exhausted with no error".to_string()),
        outcome: NodeOutcomeKind::Failed,
        trial_id: stack_ids::TrialId::generate(),
    })
}
