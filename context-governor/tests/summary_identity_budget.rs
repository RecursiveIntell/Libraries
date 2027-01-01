use context_governor::{
    compact_context, BudgetMode, CompactRequest, CompactionPolicy, ContextGovernorError, Message,
};
use serde_json::Value;

const PREFIX: &str = "[CONTEXT COMPACTION — RECEIPT-BACKED REFERENCE ONLY]";

fn message(role: &str, content: String) -> Message {
    Message {
        id: None,
        role: role.to_string(),
        content,
        name: None,
        metadata: Default::default(),
    }
}

fn inherited_summary(role: &str) -> Message {
    let mut inherited = message(
        role,
        format!("{PREFIX}\n{}", "retained prior detail. ".repeat(24)),
    );
    inherited.id = Some("summary_ctxp_previous".to_string());
    inherited.name = Some("context_governor".to_string());
    inherited
        .metadata
        .insert("compressed_summary".to_string(), Value::Bool(true));
    inherited
}

#[test]
fn an_earlier_summary_is_taken_over_by_the_new_one() {
    for role in ["assistant", "user"] {
        let inherited = inherited_summary(role);
        let latest = message("user", "Latest exact request.".to_string());
        let response = compact_context(CompactRequest {
            hmac_key_path: None,
            session_id: format!("budget-identity-{role}"),
            messages: vec![
                message("system", "System".to_string()),
                inherited.clone(),
                message("tool", "ordinary archived output. ".repeat(600)),
                latest.clone(),
            ],
            policy: CompactionPolicy {
                target_tokens: 400,
                protect_first_n: 2,
                protect_last_n: 1,
                summary_max_chars: 8000,
                budget_mode: BudgetMode::HardCascade,
                ..Default::default()
            },
            focus: None,
        })
        .expect("the earlier summary is no reason to refuse");

        // Keeping each summary word for word made every pass start with one
        // more, until nothing else fitted.
        let summaries = response
            .compacted_messages
            .iter()
            .filter(|msg| msg.metadata.contains_key("compressed_summary"))
            .collect::<Vec<_>>();
        assert_eq!(summaries.len(), 1);
        let generated_id = format!("summary_{}", response.allocation_plan.plan_id);
        assert_eq!(summaries[0].id.as_deref(), Some(generated_id.as_str()));
        assert!(summaries[0].content.contains("retained prior detail."));
        assert!(response.receipt.compacted_approx_tokens <= 400);
        assert_eq!(
            response.compacted_messages.last().unwrap().content,
            latest.content
        );
        for exact in [inherited.content.as_str(), "ordinary archived output."] {
            assert!(response
                .exact_store
                .iter()
                .any(|stored| stored.content.contains(exact)));
        }
    }
}

#[test]
fn hard_cascade_refuses_when_the_request_itself_exceeds_the_budget() {
    for role in ["assistant", "user"] {
        let result = compact_context(CompactRequest {
            hmac_key_path: None,
            session_id: format!("budget-floor-{role}"),
            messages: vec![
                message("system", "System".to_string()),
                inherited_summary(role),
                message("tool", "ordinary archived output. ".repeat(600)),
                message("user", "Latest exact request. ".repeat(12)),
            ],
            policy: CompactionPolicy {
                target_tokens: 50,
                protect_first_n: 2,
                protect_last_n: 1,
                budget_mode: BudgetMode::HardCascade,
                ..Default::default()
            },
            focus: None,
        });
        assert!(matches!(
            result,
            Err(ContextGovernorError::CannotMeetTarget { .. })
        ));
    }
}
