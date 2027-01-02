use agent_graph::prelude::*;

#[tokio::test]
async fn test_parallel_failure_cancels_delayed_side_effect_branch() {
    let graph = AgentGraph::builder()
        .add_node("start", node!(|_state| async move { Ok(()) }))
        .add_node(
            "fail",
            node!(|_state| async move {
                tokio::task::yield_now().await;
                Err::<(), _>(AgentGraphError::ExecutionError("first failure".into()))
            }),
        )
        .add_node(
            "delayed",
            node!(|state| async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                state.set("post_failure_effect", true).await?;
                Ok(())
            }),
        )
        .add_edge("start", "fail")
        .add_edge("start", "delayed")
        .build()
        .unwrap();

    let started = std::time::Instant::now();
    let result = graph.execute("start", AgentState::new()).await;
    assert!(
        matches!(result, Err(AgentGraphError::ExecutionError(message)) if message == "first failure")
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[tokio::test]
async fn test_fan_out_parallel_execution() {
    // A -> B, A -> C (fan-out), both B and C should execute
    let graph = AgentGraph::builder()
        .add_node(
            "a",
            node!(|state| async move {
                state.set("a_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "b",
            node!(|state| async move {
                state.set("b_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "c",
            node!(|state| async move {
                state.set("c_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("a", "b")
        .add_edge("a", "c")
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("a", state).await.unwrap();

    assert!(result.get::<bool>("a_done").await.unwrap());
    assert!(result.get::<bool>("b_done").await.unwrap());
    assert!(result.get::<bool>("c_done").await.unwrap());
}

#[tokio::test]
async fn test_fan_out_fan_in() {
    // A -> B, A -> C, B -> D, C -> D
    // D should execute after both B and C
    let graph = AgentGraph::builder()
        .add_node(
            "a",
            node!(|state| async move {
                state.set("value", 10i32).await?;
                Ok(())
            }),
        )
        .add_node(
            "b",
            node!(|state| async move {
                state.set("b_result", "from_b").await?;
                Ok(())
            }),
        )
        .add_node(
            "c",
            node!(|state| async move {
                state.set("c_result", "from_c").await?;
                Ok(())
            }),
        )
        .add_node(
            "d",
            node!(|state| async move {
                // D should see results from both B and C
                let b: String = state.get("b_result").await?;
                let c: String = state.get("c_result").await?;
                state.set("combined", format!("{} + {}", b, c)).await?;
                Ok(())
            }),
        )
        .add_edge("a", "b")
        .add_edge("a", "c")
        .add_edge("b", "d")
        .add_edge("c", "d")
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("a", state).await.unwrap();

    let combined: String = result.get("combined").await.unwrap();
    assert_eq!(combined, "from_b + from_c");
}

#[tokio::test]
async fn test_parallel_execution_actually_parallel() {
    // Verify that parallel branches actually run concurrently
    let graph = AgentGraph::builder()
        .add_node(
            "start",
            node!(|state| async move {
                state.set("started", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "branch_a",
            node!(|state| async move {
                // Simulate some work
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                state.set("a_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "branch_b",
            node!(|state| async move {
                // Simulate some work
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                state.set("b_done", true).await?;
                Ok(())
            }),
        )
        .add_edge("start", "branch_a")
        .add_edge("start", "branch_b")
        .build()
        .unwrap();

    let state = AgentState::new();
    let start = std::time::Instant::now();
    let result = graph.execute("start", state).await.unwrap();
    let elapsed = start.elapsed();

    // If truly parallel, both branches should complete in ~50ms, not ~100ms
    assert!(
        elapsed.as_millis() < 100,
        "Parallel branches took too long: {:?}",
        elapsed
    );

    assert!(result.get::<bool>("a_done").await.unwrap());
    assert!(result.get::<bool>("b_done").await.unwrap());
}

#[tokio::test]
async fn test_parallel_state_with_reducer() {
    // Two parallel branches both increment a counter
    // Without a reducer, last-write-wins; with AddReducer, both are added
    let graph = AgentGraph::builder()
        .add_node(
            "start",
            node!(|state| async move {
                state.set("count", 10i64).await?;
                Ok(())
            }),
        )
        .add_node(
            "add_one",
            node!(|state| async move {
                state.set("count", 1i64).await?;
                Ok(())
            }),
        )
        .add_node(
            "add_two",
            node!(|state| async move {
                state.set("count", 2i64).await?;
                Ok(())
            }),
        )
        .add_edge("start", "add_one")
        .add_edge("start", "add_two")
        .with_reducer("count", AddReducer)
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("start", state).await.unwrap();

    // 10 from before the branches, and each branch's own share once.
    let count: f64 = result.get("count").await.unwrap();
    assert_eq!(count, 13.0);
}

#[tokio::test]
async fn test_parallel_state_with_append_reducer() {
    let graph = AgentGraph::builder()
        .add_node(
            "start",
            node!(|state| async move {
                state.set("items", vec!["bread"]).await?;
                Ok(())
            }),
        )
        .add_node(
            "add_fruits",
            node!(|state| async move {
                state
                    .set("items", vec!["apple".to_string(), "banana".to_string()])
                    .await?;
                Ok(())
            }),
        )
        .add_node(
            "add_vegs",
            node!(|state| async move {
                state
                    .set("items", vec!["carrot".to_string(), "daikon".to_string()])
                    .await?;
                Ok(())
            }),
        )
        .add_edge("start", "add_fruits")
        .add_edge("start", "add_vegs")
        .with_reducer("items", AppendReducer)
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("start", state).await.unwrap();

    let items: Vec<String> = result.get("items").await.unwrap();
    // What was there stays once, then each branch's items in branch order.
    assert_eq!(items, ["bread", "apple", "banana", "carrot", "daikon"]);
}

#[tokio::test]
async fn test_start_end_constants() {
    let graph = AgentGraph::builder()
        .add_node(
            "step1",
            node!(|state| async move {
                state.set("step1", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "step2",
            node!(|state| async move {
                state.set("step2", true).await?;
                Ok(())
            }),
        )
        .set_entry_point("step1")
        .add_edge("step1", "step2")
        .set_finish_point("step2")
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute(START, state).await.unwrap();

    assert!(result.get::<bool>("step1").await.unwrap());
    assert!(result.get::<bool>("step2").await.unwrap());
}

#[tokio::test]
async fn test_command_goto() {
    let graph = AgentGraph::builder()
        .add_node(
            "a",
            node!(|state| async move {
                state.set("visited_a", true).await?;
                // Use command to skip to 'c', bypassing normal edges
                Ok(NodeOutput::goto("c"))
            }),
        )
        .add_node(
            "b",
            node!(|state| async move {
                state.set("visited_b", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "c",
            node!(|state| async move {
                state.set("visited_c", true).await?;
                Ok(())
            }),
        )
        .add_edge("a", "b") // Normal edge would go to b
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("a", state).await.unwrap();

    assert!(result.get::<bool>("visited_a").await.unwrap());
    // b should NOT have been visited (command overrides edge)
    assert!(result.get_opt::<bool>("visited_b").await.unwrap().is_none());
    assert!(result.get::<bool>("visited_c").await.unwrap());
}

#[tokio::test]
async fn test_command_end() {
    let graph = AgentGraph::builder()
        .add_node(
            "a",
            node!(|state| async move {
                state.set("visited_a", true).await?;
                Ok(NodeOutput::end())
            }),
        )
        .add_node(
            "b",
            node!(|state| async move {
                state.set("visited_b", true).await?;
                Ok(())
            }),
        )
        .add_edge("a", "b")
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("a", state).await.unwrap();

    assert!(result.get::<bool>("visited_a").await.unwrap());
    assert!(result.get_opt::<bool>("visited_b").await.unwrap().is_none());
}

#[tokio::test]
async fn test_config_access_in_node() {
    let graph = AgentGraph::builder()
        .add_node(
            "read_config",
            node!(|state, config| async move {
                if let Some(thread_id) = &config.thread_id {
                    state.set("thread_id", thread_id.clone()).await?;
                }
                state
                    .set("recursion_limit", config.recursion_limit as i64)
                    .await?;
                Ok(())
            }),
        )
        .build()
        .unwrap();

    let state = AgentState::new();
    let config = GraphConfig::new()
        .with_thread_id("test-thread-42")
        .with_recursion_limit(50);
    let result = graph
        .execute_with_config("read_config", state, config)
        .await
        .unwrap();

    let thread_id: String = result.get("thread_id").await.unwrap();
    assert_eq!(thread_id, "test-thread-42");

    let limit: i64 = result.get("recursion_limit").await.unwrap();
    assert_eq!(limit, 50);
}

#[tokio::test]
async fn test_conditional_fan_out() {
    // Router returns multiple nodes for fan-out
    let graph = AgentGraph::builder()
        .add_node(
            "start",
            node!(|state| async move {
                state.set("started", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "branch_a",
            node!(|state| async move {
                state.set("a_done", true).await?;
                Ok(())
            }),
        )
        .add_node(
            "branch_b",
            node!(|state| async move {
                state.set("b_done", true).await?;
                Ok(())
            }),
        )
        .add_conditional_edge(
            "start",
            router!(|_state| async move {
                Ok(RouterOutput::FanOut(vec![
                    "branch_a".to_string(),
                    "branch_b".to_string(),
                ]))
            }),
        )
        .build()
        .unwrap();

    let state = AgentState::new();
    let result = graph.execute("start", state).await.unwrap();

    assert!(result.get::<bool>("a_done").await.unwrap());
    assert!(result.get::<bool>("b_done").await.unwrap());
}

/// `start`, then `a` and `b` at the same time, with `add` and `append` reducers.
fn two_branches(a: Box<dyn Node>, b: Box<dyn Node>) -> AgentGraph {
    AgentGraph::builder()
        .add_node(
            "start",
            node!(|state| async move {
                state.set("messages", vec!["hello"]).await?;
                state.set("cost", 10.0).await?;
                state.set("facts", serde_json::json!({"seen": 0})).await?;
                Ok(())
            }),
        )
        .add_node("a", a)
        .add_node("b", b)
        .add_edge("start", "a")
        .add_edge("start", "b")
        .with_reducer("messages", AppendReducer)
        .with_reducer("cost", AddReducer)
        .with_reducer("facts", MergeReducer)
        .build()
        .unwrap()
}

#[tokio::test]
async fn several_updates_of_one_branch_are_each_merged_once() {
    let graph = two_branches(
        node!(|state| async move {
            state.set("messages", vec!["a1"]).await?;
            let transaction = state.transaction().await;
            transaction.set("messages", vec!["a2"]).await?;
            transaction.set("cost", 1.0).await?;
            transaction.commit().await?;
            Ok(())
        }),
        node!(|state| async move {
            state.set("messages", "b1").await?;
            state.set("cost", 2.0).await?;
            Ok(())
        }),
    );

    let result = graph.execute("start", AgentState::new()).await.unwrap();

    let messages: Vec<String> = result.get("messages").await.unwrap();
    assert_eq!(messages, ["hello", "a1", "a2", "b1"]);
    assert_eq!(result.get::<f64>("cost").await.unwrap(), 13.0);
}

#[tokio::test]
async fn values_changed_in_place_in_branches_are_merged_once() {
    let graph = two_branches(
        node!(|state| async move {
            state
                .update("messages", |mut all: Vec<String>| {
                    all.push("a".into());
                    all
                })
                .await?;
            state.update("cost", |cost: f64| cost + 1.0).await?;
            state
                .update("facts", |mut facts: serde_json::Value| {
                    facts["seen"] = 1.into();
                    facts
                })
                .await?;
            Ok(())
        }),
        node!(|state| async move {
            state
                .update("messages", |mut all: Vec<String>| {
                    all.push("b".into());
                    all
                })
                .await?;
            state.update("cost", |cost: f64| cost + 2.0).await?;
            state
                .update("facts", |mut facts: serde_json::Value| {
                    facts["size"] = 7.into();
                    facts
                })
                .await?;
            Ok(())
        }),
    );

    let result = graph.execute("start", AgentState::new()).await.unwrap();

    let messages: Vec<String> = result.get("messages").await.unwrap();
    assert_eq!(messages, ["hello", "a", "b"]);
    assert_eq!(result.get::<f64>("cost").await.unwrap(), 13.0);
    assert_eq!(
        result.get::<serde_json::Value>("facts").await.unwrap(),
        serde_json::json!({"seen": 1, "size": 7})
    );
}

#[tokio::test]
async fn raw_branch_values_still_go_through_the_reducer() {
    let graph = two_branches(
        node!(|state| async move {
            state.set_raw("messages", "a".into()).await?;
            state.set_raw("outputs", "a".into()).await?;
            Ok(())
        }),
        node!(|state| async move {
            state.set_raw("outputs", "b".into()).await?;
            // Writing back what is there already is no change.
            let messages = state.get("messages").await?;
            state.set_raw("messages", messages).await?;
            Ok(())
        }),
    );

    let result = graph.execute("start", AgentState::new()).await.unwrap();

    let messages: Vec<String> = result.get("messages").await.unwrap();
    assert_eq!(messages, ["hello", "a"]);
    assert_eq!(result.get::<String>("outputs").await.unwrap(), "b");
}

/// Sends each item to a `worker` of its own.
struct Split(Vec<&'static str>);

#[async_trait::async_trait]
impl Node for Split {
    async fn execute(&self, _: &AgentState, _: &GraphConfig) -> Result<NodeOutput> {
        let ops = self
            .0
            .iter()
            .map(|file| SendOp {
                node: "worker".into(),
                state: [("file".to_string(), serde_json::json!(file))].into(),
            })
            .collect();
        Ok(NodeOutput::Command(Command {
            update: None,
            goto: Navigation::Send(ops),
        }))
    }
}

fn map_reduce(items: Vec<&'static str>) -> AgentGraphBuilder {
    AgentGraph::builder()
        .add_node("split", Box::new(Split(items)))
        .add_node(
            "worker",
            node!(|state| async move {
                let file = state.get_opt::<String>("file").await?;
                state
                    .set("done", vec![file.unwrap_or("nothing".into())])
                    .await?;
                Ok(())
            }),
        )
        .add_node(
            "collect",
            node!(|state| async move {
                let done: Vec<String> = state.get("done").await?;
                state.set("rounds", vec![done.len()]).await?;
                Ok(())
            }),
        )
        .add_edge("worker", "collect")
        .with_reducer("done", AppendReducer)
        .with_reducer("rounds", AppendReducer)
}

#[tokio::test]
async fn send_gives_each_branch_its_own_input() {
    for items in [vec!["one", "three", "two"], vec!["one"]] {
        let graph = map_reduce(items.clone()).build().unwrap();

        let result = graph.execute("split", AgentState::new()).await.unwrap();

        let done: Vec<String> = result.get("done").await.unwrap();
        assert_eq!(done, items);
        // The branches meet again in one step,
        let rounds: Vec<usize> = result.get("rounds").await.unwrap();
        assert_eq!(rounds, [items.len()]);
        // and a branch's input stays with that branch.
        assert!(!result.contains("file").await);
    }
}

#[tokio::test]
async fn sent_input_survives_a_pause() {
    // (pause, whether the workers have run by then)
    for pause in ["split", "worker"] {
        let builder = map_reduce(vec!["one", "two"]);
        let graph = if pause == "split" {
            builder.with_interrupt_after(vec![pause.into()])
        } else {
            builder.with_interrupt_before(vec![pause.into()])
        }
        .build()
        .unwrap();

        let paused = graph
            .execute_with_interrupt("split", AgentState::new(), GraphConfig::new())
            .await;
        let ExecutionResult::Interrupted {
            state,
            checkpoint_data: Some(checkpoint),
            ..
        } = paused
        else {
            panic!("expected a pause at {pause}");
        };
        assert!(!state.contains("done").await);

        // As if the program had been restarted in between.
        let restored = AgentState::with_data(state.export().await);
        let result = graph
            .resume(restored, GraphConfig::new(), checkpoint)
            .await
            .unwrap();

        let done: Vec<String> = result.get("done").await.unwrap();
        assert_eq!(done, ["one", "two"], "paused at {pause}");
        let mut keys = result.keys().await;
        keys.sort();
        assert_eq!(keys, ["done", "rounds"]);
    }
}
