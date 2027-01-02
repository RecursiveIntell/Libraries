//! Parsing utilities for LLM responses.
//!
//! Defensive extraction of JSON, thinking blocks, and typed output from
//! potentially messy LLM text. These utilities are the core of what makes
//! LLM output reliable enough for structured workflows.

use crate::error::Result;
use crate::PipelineError;
use llm_output_parser::extract::{extract_code_block, extract_code_block_for, find_bracketed};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Extract `<think>...</think>` blocks from a response (DeepSeek R1 style).
///
/// Returns `(thinking_content, cleaned_text)` where `cleaned_text` has every
/// thinking block removed and is trimmed.
///
/// Chat templates often supply the opening tag themselves, so a response whose
/// first tag is a closing one is taken to start inside a thinking block.
pub fn extract_thinking(text: &str) -> (Option<String>, String) {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";

    let mut thoughts: Vec<&str> = Vec::new();
    let mut cleaned = String::new();
    let mut rest = text;

    if let Some(end) = text.find(CLOSE) {
        if !text[..end].contains(OPEN) {
            thoughts.push(&text[..end]);
            rest = &text[end + CLOSE.len()..];
        }
    }
    // A block that is never closed stays in the text.
    while let Some(start) = rest.find(OPEN) {
        let block = &rest[start + OPEN.len()..];
        let Some(end) = block.find(CLOSE) else {
            break;
        };
        thoughts.push(&block[..end]);
        cleaned.push_str(&rest[..start]);
        rest = &block[end + CLOSE.len()..];
    }

    if thoughts.is_empty() {
        return (None, text.to_string());
    }
    cleaned.push_str(rest);

    let thinking = thoughts
        .into_iter()
        .map(str::trim)
        .filter(|thought| !thought.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (
        (!thinking.is_empty()).then_some(thinking),
        cleaned.trim().to_string(),
    )
}

/// Extract JSON content from markdown fenced code blocks.
///
/// Recognizes `` ```json ``, `` ```JSON ``, and plain `` ``` `` fences.
pub fn extract_json_block(text: &str) -> Option<String> {
    let trimmed = text.trim();
    extract_code_block_for(trimmed, "json")
        .map(str::to_string)
        .or_else(|| extract_code_block(trimmed).map(|(_, content)| content.to_string()))
}

/// Try to locate and extract a JSON object or array from text that may
/// contain surrounding prose.
///
/// Tries, in order:
/// 1. Markdown code block extraction
/// 2. First `{` or `[` with matching closer
pub fn extract_json_candidate(text: &str) -> Option<String> {
    let trimmed = text.trim();

    // Try markdown block first
    if let Some(block) = extract_json_block(trimmed) {
        return Some(block);
    }

    find_bracketed(trimmed, '{', '}')
        .map(str::to_string)
        .or_else(|| find_bracketed(trimmed, '[', ']').map(str::to_string))
}

/// Parse text into a `serde_json::Value` losslessly.
///
/// Tries defensive JSON extraction. If no valid JSON is found, wraps
/// the text as `Value::String`. This function never fails.
pub fn parse_value_lossy(text: &str) -> Value {
    let trimmed = text.trim();

    llm_output_parser::parse_json_value(trimmed)
        .unwrap_or_else(|_| Value::String(trimmed.to_string()))
}

/// Parse text into a `serde_json::Value`, requiring valid JSON.
///
/// Tries defensive extraction but returns an error if no valid JSON is found.
pub fn parse_value_defensively(text: &str) -> Result<Value> {
    llm_output_parser::parse_json_value(text.trim()).map_err(|source| PipelineError::Parse {
        strategy: "json",
        source,
    })
}

/// Parse text into a typed `T` with defensive JSON extraction.
///
/// Tries direct parse, markdown block extraction, and embedded JSON detection.
/// This is the typed equivalent of [`parse_value_defensively`].
pub fn parse_as<T: DeserializeOwned>(text: &str) -> Result<T> {
    llm_output_parser::parse_json(text.trim()).map_err(|source| PipelineError::Parse {
        strategy: "json",
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_thinking_present() {
        let text = "Before <think>my reasoning here</think> after";
        let (thinking, cleaned) = extract_thinking(text);
        assert_eq!(thinking, Some("my reasoning here".to_string()));
        assert_eq!(cleaned, "Before  after");
    }

    #[test]
    fn test_extract_thinking_absent() {
        let text = "no thinking tags here";
        let (thinking, cleaned) = extract_thinking(text);
        assert!(thinking.is_none());
        assert_eq!(cleaned, "no thinking tags here");
    }

    #[test]
    fn test_extract_thinking_empty() {
        let text = "<think>  </think>actual content";
        let (thinking, cleaned) = extract_thinking(text);
        assert!(thinking.is_none());
        assert_eq!(cleaned, "actual content");
    }

    #[test]
    fn test_extract_thinking_without_opening_tag() {
        let (thinking, cleaned) = extract_thinking("The plan is set.</think>\nAnswer: 42");
        assert_eq!(thinking.as_deref(), Some("The plan is set."));
        assert_eq!(cleaned, "Answer: 42");

        // The answer may talk about the tag.
        let (thinking, cleaned) =
            extract_thinking("The plan is set.</think>\nAnswer: wrap it in <think> tags.");
        assert_eq!(thinking.as_deref(), Some("The plan is set."));
        assert_eq!(cleaned, "Answer: wrap it in <think> tags.");
    }

    #[test]
    fn test_extract_thinking_several_blocks() {
        let (thinking, cleaned) =
            extract_thinking("first</think> one <think>second</think> two <think></think>");
        assert_eq!(thinking.as_deref(), Some("first\n\nsecond"));
        assert_eq!(cleaned, "one  two");
    }

    #[test]
    fn test_extract_thinking_never_closed() {
        let text = " <think>cut off in the middle";
        assert_eq!(extract_thinking(text), (None, text.to_string()));
    }

    #[test]
    fn test_extract_json_block() {
        let text = "text\n```json\n{\"a\":1}\n```\nmore";
        assert_eq!(extract_json_block(text), Some("{\"a\":1}".to_string()));
    }

    #[test]
    fn test_extract_json_block_none() {
        assert_eq!(extract_json_block("no code block"), None);
    }

    #[test]
    fn test_extract_json_candidate_from_block() {
        let text = "```json\n{\"x\":1}\n```";
        assert_eq!(extract_json_candidate(text), Some("{\"x\":1}".to_string()));
    }

    #[test]
    fn test_extract_json_candidate_embedded() {
        let text = "Here is the result: {\"name\": \"test\"} done.";
        let candidate = extract_json_candidate(text);
        assert!(candidate.is_some());
        let val: Value = serde_json::from_str(&candidate.unwrap()).unwrap();
        assert_eq!(val["name"], "test");
    }

    #[test]
    fn test_parse_value_lossy_json() {
        let val = parse_value_lossy(r#"{"key": "value"}"#);
        assert_eq!(val["key"], "value");
    }

    #[test]
    fn test_parse_value_lossy_string() {
        let val = parse_value_lossy("just plain text");
        assert_eq!(val, Value::String("just plain text".to_string()));
    }

    #[test]
    fn test_parse_value_defensively_ok() {
        let val = parse_value_defensively(r#"{"a": 1}"#).unwrap();
        assert_eq!(val["a"], 1);
    }

    #[test]
    fn test_parse_value_defensively_err() {
        let result = parse_value_defensively("not json");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_as_direct() {
        #[derive(Debug, serde::Deserialize, PartialEq)]
        struct T {
            value: String,
        }
        let result: T = parse_as(r#"{"value": "hello"}"#).unwrap();
        assert_eq!(result.value, "hello");
    }

    #[test]
    fn test_parse_as_markdown_block() {
        #[derive(Debug, serde::Deserialize, PartialEq)]
        struct T {
            x: i32,
        }
        let text = "Here:\n```json\n{\"x\": 42}\n```\nDone.";
        let result: T = parse_as(text).unwrap();
        assert_eq!(result.x, 42);
    }

    #[test]
    fn test_parse_as_embedded() {
        #[derive(Debug, serde::Deserialize, PartialEq)]
        struct T {
            name: String,
        }
        let text = "Sure! {\"name\": \"test\"} hope that helps.";
        let result: T = parse_as(text).unwrap();
        assert_eq!(result.name, "test");
    }

    #[test]
    fn test_parse_as_failure() {
        #[derive(Debug, serde::Deserialize)]
        struct T {
            _x: i32,
        }
        let result = parse_as::<T>("not json at all");
        assert!(result.is_err());
    }
}
