//! What a tight budget cuts from the summary: the oldest summarized items first.

use context_governor::{
    compact_context, BudgetMode, CompactRequest, CompactResponse, CompactionPolicy, Message,
};
use std::collections::BTreeMap;

fn message(role: &str, content: &str) -> Message {
    Message {
        id: None,
        role: role.to_string(),
        content: content.to_string(),
        name: None,
        metadata: BTreeMap::new(),
    }
}

fn request(messages: Vec<Message>, policy: CompactionPolicy) -> CompactRequest {
    CompactRequest {
        session_id: "budget-truncation".to_string(),
        messages,
        policy,
        focus: None,
        hmac_key_path: None,
    }
}

fn sixty_notes() -> Vec<Message> {
    let mut messages = (0..60)
        .map(|i| message("assistant", &format!("note {i:02} {}", "x ".repeat(110))))
        .collect::<Vec<_>>();
    messages.push(message("user", "go"));
    messages
}

fn notes_kept(response: &CompactResponse) -> Vec<usize> {
    let text = response
        .compacted_messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (0..60)
        .filter(|i| text.contains(&format!("note {i:02}")))
        .collect()
}

#[test]
fn a_character_limit_drops_the_oldest_notes() {
    let response = compact_context(request(
        sixty_notes(),
        CompactionPolicy {
            target_tokens: 1_500,
            protect_first_n: 0,
            protect_last_n: 1,
            summary_max_chars: 3_000,
            ..CompactionPolicy::default()
        },
    ))
    .expect("compacts");
    let kept = notes_kept(&response);
    assert!(kept.contains(&59), "the newest note was cut; kept {kept:?}");
    let summary = response
        .compacted_messages
        .iter()
        .find(|message| message.metadata.contains_key("compressed_summary"))
        .expect("summary");
    assert!(summary.content.chars().count() <= 3_000);
    assert!(summary.content.contains("older items dropped"));
}

#[test]
fn a_token_budget_drops_the_oldest_notes() {
    let response = compact_context(request(
        sixty_notes(),
        CompactionPolicy {
            target_tokens: 900,
            protect_first_n: 0,
            protect_last_n: 1,
            summary_max_chars: 100_000,
            budget_mode: BudgetMode::HardCascade,
            ..CompactionPolicy::default()
        },
    ))
    .expect("compacts");
    let kept = notes_kept(&response);
    assert!(kept.contains(&59), "the newest note was cut; kept {kept:?}");
}
