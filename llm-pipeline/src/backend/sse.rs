//! SSE (Server-Sent Events) stream decoder for OpenAI-compatible APIs.
//!
//! Handles the `data: ` prefix, `[DONE]` termination, line buffering across
//! TCP chunk boundaries, and empty keep-alive lines.

use serde_json::Value;

/// SSE stream decoder for OpenAI-compatible APIs.
///
/// Handles the `data: {...}` format with `data: [DONE]` termination.
/// Properly handles multi-line SSE events and empty keep-alive lines.
///
/// # Example
///
/// ```
/// use llm_pipeline::backend::sse::SseDecoder;
///
/// let mut decoder = SseDecoder::new();
/// let data = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: [DONE]\n\n";
/// let values = decoder.decode(data);
/// assert_eq!(values.len(), 1);
/// ```
#[derive(Debug)]
pub struct SseDecoder {
    buffer: String,
}

/// Result of decoding one SSE chunk: parsed JSON payloads plus any malformed data frames.
#[derive(Debug, Default)]
pub struct SseDecodeBatch {
    /// Successfully parsed JSON values.
    pub values: Vec<Value>,
    /// Raw `data:` payloads that were not valid JSON (bounded to the frame text).
    pub malformed: Vec<String>,
}

impl SseDecoder {
    /// Create a new empty SSE decoder.
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
        }
    }

    /// Feed raw bytes into the decoder and return parsed JSON payloads.
    ///
    /// Malformed data frames are skipped here for callers that only need values; use
    /// [`SseDecoder::decode_with_diagnostics`] to observe them.
    pub fn decode(&mut self, chunk: &[u8]) -> Vec<Value> {
        self.decode_with_diagnostics(chunk).values
    }

    /// Feed raw bytes and return both parsed payloads and malformed `data:` frames.
    pub fn decode_with_diagnostics(&mut self, chunk: &[u8]) -> SseDecodeBatch {
        let text = String::from_utf8_lossy(chunk);
        self.buffer.push_str(&text);

        let mut batch = SseDecodeBatch::default();
        while let Some(pos) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=pos).collect();
            if let Some((is_data, data)) = parse_sse_line(&line) {
                if is_data {
                    match serde_json::from_str::<Value>(data) {
                        Ok(value) => batch.values.push(value),
                        Err(_) => batch.malformed.push(data.chars().take(256).collect()),
                    }
                }
            }
        }
        batch
    }

    /// Flush remaining buffered content into parsed payloads.
    pub fn flush(&mut self) -> Vec<Value> {
        self.flush_with_diagnostics().values
    }

    /// Flush remaining buffered content, reporting malformed data frames.
    pub fn flush_with_diagnostics(&mut self) -> SseDecodeBatch {
        let remaining = self.buffer.trim().to_string();
        self.buffer.clear();
        let mut batch = SseDecodeBatch::default();
        for line in remaining.lines() {
            if let Some((is_data, data)) = parse_sse_line(line) {
                if is_data {
                    match serde_json::from_str::<Value>(data) {
                        Ok(value) => batch.values.push(value),
                        Err(_) => batch.malformed.push(data.chars().take(256).collect()),
                    }
                }
            }
        }
        batch
    }
}

/// Parse one SSE line into `(is_data, payload)`. Returns `None` for comments, event lines,
/// empty keep-alives and the `[DONE]` terminator.
fn parse_sse_line(line: &str) -> Option<(bool, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(':') || line.starts_with("event:") {
        return None;
    }
    let data = line
        .strip_prefix("data: ")
        .or_else(|| line.strip_prefix("data:"))?;
    let data = data.trim();
    if data == "[DONE]" {
        return None;
    }
    Some((true, data))
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sse_basic_decode() {
        let mut decoder = SseDecoder::new();
        let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n";
        let values = decoder.decode(chunk);
        assert_eq!(values.len(), 1);
        assert!(values[0]["choices"][0]["delta"]["content"]
            .as_str()
            .is_some());
    }

    #[test]
    fn test_sse_done_ignored() {
        let mut decoder = SseDecoder::new();
        let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: [DONE]\n\n";
        let values = decoder.decode(chunk);
        assert_eq!(values.len(), 1);
    }

    #[test]
    fn test_sse_empty_lines_ignored() {
        let mut decoder = SseDecoder::new();
        let chunk = b"\n\n\ndata: {\"x\":1}\n\n\n\n";
        let values = decoder.decode(chunk);
        assert_eq!(values.len(), 1);
        assert_eq!(values[0]["x"], 1);
    }

    #[test]
    fn test_sse_event_lines_ignored() {
        let mut decoder = SseDecoder::new();
        let chunk = b"event: message\ndata: {\"x\":1}\n\n";
        let values = decoder.decode(chunk);
        assert_eq!(values.len(), 1);
    }

    #[test]
    fn test_sse_split_across_chunks() {
        let mut decoder = SseDecoder::new();

        let v1 = decoder.decode(b"data: {\"cho");
        assert!(v1.is_empty());

        let v2 = decoder.decode(b"ices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n");
        assert_eq!(v2.len(), 1);
    }

    #[test]
    fn test_sse_multiple_events() {
        let mut decoder = SseDecoder::new();
        let chunk = b"data: {\"a\":1}\n\ndata: {\"a\":2}\n\ndata: {\"a\":3}\n\ndata: [DONE]\n\n";
        let values = decoder.decode(chunk);
        assert_eq!(values.len(), 3);
    }

    #[test]
    fn malformed_data_frames_are_surfaced_not_dropped() {
        let mut decoder = SseDecoder::new();
        let batch = decoder.decode_with_diagnostics(b"data: {\"ok\":1}\n\ndata: {not-json}\n\n");
        assert_eq!(batch.values.len(), 1);
        assert_eq!(batch.malformed.len(), 1);
        assert!(batch.malformed[0].contains("not-json"));
    }
}
