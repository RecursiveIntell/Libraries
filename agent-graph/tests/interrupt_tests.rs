use agent_graph::prelude::*;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn test_interrupt_before() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("step1_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("step1", "step2")
        .with_interrupt_before(vec!["step2".to_string()])
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("step1", state).await;

    // Should be interrupted before step2
    assert!(result.is_err());
    match result.unwrap_err() {
        AgentGraphError::InterruptError { node, .. } => {
            assert_eq!(node, "step2");
        }
        other => panic!("Expected InterruptError, got: {:?}", other),
    }
}

#[tokio::test]
async fn test_interrupt_after() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("step1_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("step1", "step2")
        .with_interrupt_after(vec!["step1".to_string()])
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("step1", state).await;

    // Should be interrupted after step1
    assert!(result.is_err());
    match result.unwrap_err() {
        AgentGraphError::InterruptError { node, .. } => {
            assert_eq!(node, "step1");
        }
        other => panic!("Expected InterruptError, got: {:?}", other),
    }
}

#[tokio::test]
async fn test_execute_with_interrupt_complete() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("done", true).await?;
                Ok(())
            }),
        )
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph
        .execute_with_interrupt("step1", state, GraphConfig::default())
        .await;

    match result {
        ExecutionResult::Complete(state) => {
            assert!(state.get::<bool>("done").await.unwrap());
        }
        ExecutionResult::Interrupted { .. } => {
            panic!("Should have completed, not interrupted");
        }
        ExecutionResult::Failed { error, .. } => {
            panic!("Should have completed, but failed: {error}");
        }
    }
}

#[tokio::test]
async fn test_execute_with_interrupt_interrupted() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("step1_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("step1", "step2")
        .with_interrupt_before(vec!["step2".to_string()])
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph
        .execute_with_interrupt("step1", state, GraphConfig::default())
        .await;

    match result {
        ExecutionResult::Interrupted {
            node,
            checkpoint_data,
            ..
        } => {
            assert_eq!(node, "step2");
            assert!(checkpoint_data.is_some());
            let cp = checkpoint_data.unwrap();
            assert_eq!(cp.resume_node, "step2");
        }
        ExecutionResult::Complete(_) => {
            panic!("Should have been interrupted, not completed");
        }
        ExecutionResult::Failed { error, .. } => {
            panic!("Should have been interrupted, but failed: {error}");
        }
    }
}

#[tokio::test]
async fn test_resume_after_interrupt() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("step1_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("step1", "step2")
        .with_interrupt_before(vec!["step2".to_string()])
        .build()
        .unwrap();

    // First execution - gets interrupted
    let state = AgentState::new();
    let result = graph.execute("step1", state.clone()).await;
    assert!(result.is_err());

    // Resume from step2 (without interrupt config, step2 would be a standalone builder)
    // For this test, create a graph without the interrupt to resume
    let resume_graph = AgentGraph::builder()
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2_done", true).await?;
                Ok(())
            }),
        )
        .build()
        .unwrap();

    let checkpoint = InterruptCheckpoint {
        resume_node: "step2".to_string(),
        resume_before: true,
        iteration: 1,
        active_nodes: vec!["step2".to_string()],
        graph_hash: None,
    };

    let result = resume_graph
        .resume(state, GraphConfig::default(), checkpoint)
        .await
        .unwrap();

    assert!(result.get::<bool>("step2_done").await.unwrap());
}

#[tokio::test]
async fn test_dynamic_interrupt_from_node() {
    // Node can trigger an interrupt by returning the interrupt error
    let graph = AgentGraph::builder()
        .add_node(
            "review",
            node!(|state| async move {
                let needs_review: bool = state.get_opt("needs_review").await?.unwrap_or(false);
                if needs_review {
                    return Err(agent_graph::error::interrupt(
                        "review",
                        Some(serde_json::json!({"reason": "manual review needed"})),
                    ));
                }
                state.set("reviewed", true).await?;
                Ok(())
            }),
        )
        .build()
        .unwrap();

    // Without needs_review - completes normally
    let state = AgentState::new();
    let result = graph.execute("review", state).await;
    assert!(result.is_ok());

    // With needs_review - triggers interrupt
    let state = AgentState::new();
    state.set("needs_review", true).await.unwrap();
    let result = graph.execute("review", state).await;
    assert!(result.is_err());
    match result.unwrap_err() {
        AgentGraphError::InterruptError { node, value } => {
            assert_eq!(node, "review");
            assert!(value.is_some());
        }
        other => panic!("Expected InterruptError, got: {:?}", other),
    }
}

#[tokio::test]
async fn test_interrupt_config_builder() {
    let config = InterruptConfig::new()
        .before("step1")
        .before("step2")
        .after("step3");

    assert!(config.should_interrupt_before("step1"));
    assert!(config.should_interrupt_before("step2"));
    assert!(!config.should_interrupt_before("step3"));
    assert!(config.should_interrupt_after("step3"));
    assert!(!config.should_interrupt_after("step1"));
    assert!(!config.is_empty());
}

/// Notes that it ran. Asks for a pause first if `asks` is set and the state has
/// no answer yet.
struct Step {
    name: &'static str,
    ran: Arc<Mutex<Vec<&'static str>>>,
    asks: bool,
}

#[async_trait::async_trait]
impl Node for Step {
    async fn execute(&self, state: &AgentState, _: &GraphConfig) -> Result<NodeOutput> {
        if self.asks && !state.contains("answer").await {
            // A label of the node's own, not its name in the graph.
            return Err(agent_graph::error::interrupt("human", None));
        }
        self.ran.lock().unwrap().push(self.name);
        Ok(NodeOutput::Done)
    }
}

type Ran = Arc<Mutex<Vec<&'static str>>>;

fn steps(names: &[&'static str], asks: &str) -> (AgentGraphBuilder, Ran) {
    let ran = Ran::default();
    let builder = names.iter().fold(AgentGraph::builder(), |builder, name| {
        builder.add_node(
            *name,
            Box::new(Step {
                name,
                ran: ran.clone(),
                asks: *name == asks,
            }),
        )
    });
    (builder, ran)
}

/// Run from `start` and say yes to every pause. Returns where it paused, and
/// what had run by then.
async fn approve_all(
    graph: &AgentGraph,
    start: &str,
    ran: &Ran,
) -> Vec<(String, Vec<&'static str>)> {
    let mut pauses = Vec::new();
    let mut result = graph
        .execute_with_interrupt(start, AgentState::new(), GraphConfig::new())
        .await;
    loop {
        match result {
            ExecutionResult::Interrupted {
                state,
                node,
                checkpoint_data,
                ..
            } => {
                pauses.push((node, ran.lock().unwrap().clone()));
                assert!(pauses.len() < 10, "never gets past {pauses:?}");
                // A checkpoint may be stored while it waits for a person.
                let stored = serde_json::to_string(&checkpoint_data.unwrap()).unwrap();
                let checkpoint = serde_json::from_str(&stored).unwrap();
                state.set("answer", "yes").await.unwrap();
                result = graph
                    .resume_with_interrupt(state, GraphConfig::new(), checkpoint)
                    .await;
            }
            ExecutionResult::Complete(_) => return pauses,
            ExecutionResult::Failed { error, .. } => panic!("{error}"),
        }
    }
}

fn pause(node: &str, ran: &[&'static str]) -> (String, Vec<&'static str>) {
    (node.to_string(), ran.to_vec())
}

#[tokio::test]
async fn resume_goes_on_after_a_pause_before_a_step() {
    let (builder, ran) = steps(&["write", "send", "log"], "");
    let graph = builder
        .add_edge("write", "send")
        .add_edge("send", "log")
        .with_interrupt_before(vec!["send".into()])
        .build()
        .unwrap();

    let pauses = approve_all(&graph, "write", &ran).await;

    assert_eq!(pauses, [pause("send", &["write"])]);
    assert_eq!(*ran.lock().unwrap(), ["write", "send", "log"]);
}

#[tokio::test]
async fn resume_goes_on_after_a_pause_after_a_step() {
    let (builder, ran) = steps(&["send", "log"], "");
    let graph = builder
        .add_edge("send", "log")
        .with_interrupt_after(vec!["send".into(), "log".into()])
        .build()
        .unwrap();

    let pauses = approve_all(&graph, "send", &ran).await;

    assert_eq!(
        pauses,
        [pause("send", &["send"]), pause("log", &["send", "log"])]
    );
    assert_eq!(*ran.lock().unwrap(), ["send", "log"]);
}

#[tokio::test]
async fn resume_runs_a_step_that_paused_itself_again() {
    let (builder, ran) = steps(&["write", "review", "log"], "review");
    let graph = builder
        .add_edge("write", "review")
        .add_edge("review", "log")
        .build()
        .unwrap();

    let pauses = approve_all(&graph, "write", &ran).await;

    assert_eq!(pauses, [pause("human", &["write"])]);
    assert_eq!(*ran.lock().unwrap(), ["write", "review", "log"]);
}

#[tokio::test]
async fn each_parallel_step_gets_its_own_approval() {
    let (builder, ran) = steps(&["start", "mail", "delete", "end"], "");
    let graph = builder
        .add_edge("start", "mail")
        .add_edge("start", "delete")
        .add_edge("mail", "end")
        .add_edge("delete", "end")
        .with_interrupt_before(vec!["mail".into(), "delete".into()])
        .build()
        .unwrap();

    let pauses = approve_all(&graph, "start", &ran).await;

    assert_eq!(
        pauses,
        [pause("mail", &["start"]), pause("delete", &["start"])]
    );
    let mut ran = ran.lock().unwrap().clone();
    ran[1..3].sort();
    assert_eq!(ran, ["start", "delete", "mail", "end"]);
}

#[tokio::test]
async fn a_loop_pauses_again_in_its_next_round() {
    let (builder, ran) = steps(&["act"], "");
    let rounds = ran.clone();
    let graph = builder
        .add_conditional_edge(
            "act",
            Box::new(FnRouter::new(move |_: &AgentState, _: &GraphConfig| {
                let go_on = rounds.lock().unwrap().len() < 3;
                Box::pin(async move { Ok(RouterOutput::Next(go_on.then(|| "act".to_string()))) })
            })),
        )
        .with_interrupt_before(vec!["act".into()])
        // Counted per call, so that approving doesn't use up the limit.
        .with_max_iterations(2)
        .build()
        .unwrap();

    let pauses = approve_all(&graph, "act", &ran).await;

    assert_eq!(pauses.len(), 3);
    assert_eq!(ran.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_checkpoint_says_where_to_go_on() {
    let (builder, _) = steps(&["one", "two", "three"], "three");
    let graph = builder
        .add_edge("one", "two")
        .add_edge("two", "three")
        .with_interrupt_after(vec!["one".into()])
        .with_interrupt_before(vec!["three".into()])
        .build()
        .unwrap();
    let mut seen = Vec::new();
    let mut result = graph
        .execute_with_interrupt("one", AgentState::new(), GraphConfig::new())
        .await;
    while let ExecutionResult::Interrupted {
        state,
        checkpoint_data: Some(checkpoint),
        ..
    } = result
    {
        seen.push((
            checkpoint.resume_node.clone(),
            checkpoint.resume_before,
            checkpoint.iteration,
            checkpoint.active_nodes.join(","),
        ));
        if seen.len() == 3 {
            break;
        }
        result = graph
            .resume_with_interrupt(state, GraphConfig::new(), checkpoint)
            .await;
    }

    assert_eq!(
        seen,
        [
            ("one".to_string(), false, 1, "two".to_string()),
            ("three".to_string(), true, 2, "three".to_string()),
            ("three".to_string(), true, 2, "three".to_string()),
        ]
    );
}

#[tokio::test]
async fn a_checkpoint_of_an_earlier_version_still_resumes() {
    let (builder, ran) = steps(&["write", "send", "log"], "");
    let graph = builder
        .add_edge("write", "send")
        .add_edge("send", "log")
        .with_interrupt_before(vec!["send".into()])
        .build()
        .unwrap();
    let checkpoint = serde_json::from_value(serde_json::json!({
        "resume_node": "send", "resume_before": false, "iteration": 0, "active_nodes": []
    }))
    .unwrap();

    graph
        .resume(AgentState::new(), GraphConfig::new(), checkpoint)
        .await
        .unwrap();

    assert_eq!(*ran.lock().unwrap(), ["send", "log"]);
}
