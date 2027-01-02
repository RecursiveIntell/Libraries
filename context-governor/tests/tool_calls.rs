//! What an agent did through tools survives compaction or can be recovered.
//!
//! Hosts keep a tool call in the message's metadata, and its text is usually
//! empty. These tests use that shape.

use context_governor::{
    compact_context_v2, CompactRequest, CompactResponseV2, CompactionPolicy, FileContextStore,
    Message, SearchScope,
};
use serde_json::json;
use std::collections::BTreeMap;

const KEY: [u8; 32] = [0x42; 32];

fn message(role: &str, content: impl Into<String>) -> Message {
    Message {
        role: role.to_string(),
        content: content.into(),
        ..Message::default()
    }
}

fn call(turn: usize, text: &str) -> Message {
    let arguments = json!({"path": format!("src/mod{turn}.py"), "content": format!("CODE{turn} = 1\n{}", "x = 1\n".repeat(60))});
    Message {
        metadata: BTreeMap::from([(
            "tool_calls".to_string(),
            json!([{"id": format!("call_{turn}"), "type": "function",
                    "function": {"name": "write_file", "arguments": arguments.to_string()}}]),
        )]),
        ..message("assistant", text)
    }
}

fn result(turn: usize, content: impl Into<String>) -> Message {
    Message {
        id: Some(format!("call_{turn}")),
        name: Some("write_file".to_string()),
        metadata: BTreeMap::from([("tool_call_id".to_string(), json!(format!("call_{turn}")))]),
        ..message("tool", content)
    }
}

fn chat(turns: usize, text: &str) -> Vec<Message> {
    (1..=turns)
        .flat_map(|turn| {
            [
                message("user", format!("REQ{turn} write module {turn}")),
                call(turn, text),
                result(turn, format!("OUT{turn} {}", "line ".repeat(300))),
                message("assistant", format!("ANS{turn} done")),
            ]
        })
        .chain([message("user", "go on")])
        .collect()
}

fn request(messages: Vec<Message>, protect_last_n: usize, allocator: &str) -> CompactRequest {
    CompactRequest {
        session_id: "tools".to_string(),
        messages,
        policy: CompactionPolicy {
            target_tokens: 8_000,
            protect_first_n: 0,
            protect_last_n,
            allocator: allocator.to_string(),
            ..CompactionPolicy::default()
        },
        focus: None,
        hmac_key_path: None,
    }
}

fn compact(messages: Vec<Message>, protect_last_n: usize, allocator: &str) -> CompactResponseV2 {
    compact_context_v2(request(messages, protect_last_n, allocator)).expect("compaction succeeds")
}

fn calls_in(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| message.metadata.get("tool_calls"))
        .flat_map(|calls| calls.as_array().unwrap())
        .map(|call| call["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn recent_tool_calls_with_the_same_text_all_survive() {
    for allocator in ["deterministic_v1", "aggressive_v1", "utility_v2"] {
        for text in ["", "Let me do that."] {
            let messages = chat(40, text);
            let recent = messages[messages.len() - 20..].to_vec();
            let response = compact(messages, 20, allocator);
            let out = &response.compacted_messages;
            assert_eq!(
                out[out.len() - recent.len()..],
                recent[..],
                "{allocator}, {text:?}: the newest messages are there, whole and in order"
            );
        }
    }
}

#[test]
fn a_recent_tool_result_keeps_the_call_it_answers() {
    // 19 protected messages start at a tool result.
    let messages = chat(40, "");
    let first = messages.len() - 19;
    assert_eq!(messages[first].role, "tool");
    let response = compact(messages.clone(), 19, "utility_v2");
    let out = &response.compacted_messages;
    assert_eq!(out[out.len() - 20..], messages[first - 1..]);
    assert_eq!(
        calls_in(out).iter().filter(|id| *id == "call_36").count(),
        1
    );
}

#[test]
fn a_result_without_its_call_is_listed_and_not_sent() {
    // Short results used to be planned as kept while their calls were dropped.
    // The host then had to delete them, and nothing said so.
    let messages = (1..=60)
        .flat_map(|turn| {
            [
                message("user", format!("REQ{turn} {}", "detail ".repeat(120))),
                call(turn, ""),
                result(turn, format!("OUT{turn} wrote it")),
                message("assistant", format!("ANS{turn} {}", "detail ".repeat(120))),
            ]
        })
        .chain([message("user", "go on")])
        .collect::<Vec<_>>();
    for allocator in ["deterministic_v1", "aggressive_v1", "utility_v2"] {
        let response = compact(messages.clone(), 8, allocator);
        let called = calls_in(&response.compacted_messages);
        let sent = response
            .compacted_messages
            .iter()
            .filter_map(|message| message.metadata.get("tool_call_id"))
            .map(|id| id.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(sent.iter().all(|id| called.contains(id)), "{allocator}");
        let recoverable = response
            .exact_store
            .iter()
            .map(|item| item.content.as_str())
            .collect::<Vec<_>>();
        for turn in 1..=60 {
            let id = format!("call_{turn}");
            assert!(
                sent.contains(&id) || recoverable.contains(&format!("OUT{turn} wrote it").as_str()),
                "{allocator}: result {turn} is neither sent nor recoverable"
            );
        }
        let plan = &response.allocation_plan;
        assert!(plan.kept_item_ids.iter().all(
            |id| !plan.summarized_item_ids.contains(id) || plan.archived_item_ids.contains(id)
        ));
    }
}

#[test]
fn what_a_call_was_given_counts_towards_keeping_it() {
    // An old call has hardly any text, but keeping it keeps the file it wrote.
    let mut messages = chat(40, "");
    messages[1] = Message {
        metadata: BTreeMap::from([(
            "tool_calls".to_string(),
            json!([{"id": "call_1", "type": "function", "function": {
                "name": "write_file", "arguments": json!({"path": "big.py", "content": "y = 2\n".repeat(20_000)}).to_string()}}]),
        )]),
        ..message("assistant", "")
    };
    let response = compact(messages, 8, "utility_v2");
    assert!(!calls_in(&response.compacted_messages).contains(&"call_1".to_string()));
}

#[test]
fn a_dropped_tool_call_is_named_searchable_and_recoverable() {
    let root = tempfile::tempdir().unwrap();
    let store = FileContextStore::with_hmac_key(root.path(), &KEY);
    let response = store
        .compact_next_v2(request(chat(200, ""), 8, "utility_v2"), None)
        .unwrap();
    store.save_v2(&response).unwrap();
    assert!(!calls_in(&response.compacted_messages).contains(&"call_20".to_string()));

    let summary = response
        .compacted_messages
        .iter()
        .find(|message| message.metadata.contains_key("compressed_summary"))
        .unwrap();
    assert!(summary
        .content
        .contains("[tool call] write_file src/mod190.py"));

    let hits = store.search("CODE20 ", 5, SearchScope::ExactStore).unwrap();
    let hit = hits.first().expect("the written text can be found");
    let item_id = hit.hit.item_id.as_deref().unwrap();
    let receipt_id = &response.receipt.receipt_id;
    let expanded = store.expand_lineage(receipt_id, item_id, 10_000).unwrap();
    assert!(expanded.content.contains("CODE20 = 1"));

    // The transitive source id of the same message opens the same text.
    let source = response
        .source_evidence
        .iter()
        .find(|source| calls_in(std::slice::from_ref(&source.message)) == ["call_20"])
        .unwrap();
    let by_source = store
        .expand_lineage(receipt_id, &source.source_id, 10_000)
        .unwrap();
    assert_eq!(by_source.content, expanded.content);
}

#[test]
fn text_without_tool_calls_is_stored_byte_for_byte() {
    let response = compact(chat(40, ""), 8, "utility_v2");
    let stored = response
        .exact_store
        .iter()
        .find(|item| item.content.starts_with("OUT20 "))
        .unwrap();
    assert_eq!(stored.content, format!("OUT20 {}", "line ".repeat(300)));
}

#[test]
fn an_id_stored_again_by_a_later_compaction_still_opens() {
    let root = tempfile::tempdir().unwrap();
    let store = FileContextStore::with_hmac_key(root.path(), &KEY);
    // One old message gives way to the summary, so the recent ones keep their
    // places and are stored under the same ids by both compactions.
    let mut messages = vec![message("assistant", "an old account ".repeat(4_000))];
    messages.extend(chat(5, "Writing it now."));
    let first = store
        .compact_next_v2(request(messages, 20, "utility_v2"), None)
        .unwrap();
    store.save_v2(&first).unwrap();
    let mut messages = first.compacted_messages.clone();
    messages.extend(chat(4, "Writing it now."));
    let second = store
        .compact_next_v2(request(messages, 8, "utility_v2"), None)
        .unwrap();
    store.save_v2(&second).unwrap();

    let shared = second
        .exact_store
        .iter()
        .filter(|item| {
            first
                .exact_store
                .iter()
                .any(|older| older.item_id == item.item_id)
        })
        .collect::<Vec<_>>();
    assert!(!shared.is_empty(), "the case this test is about");
    for item in shared {
        let expanded = store
            .expand_lineage(&second.receipt.receipt_id, &item.item_id, 100_000)
            .unwrap();
        assert_eq!(expanded.content, item.content);
    }
}
