//! Carrying earlier summaries over into the next one.
//!
//! A chat that is shortened many times would otherwise collect one summary per
//! pass. Each new summary takes over what the last one listed, so there is only
//! ever one, and its oldest lines are the first to go when it gets too long.

use crate::{
    compact_preview, high_roi::reads_like_an_instruction, latest_user_index,
    lineage::is_compaction_projection, push_unique_indexed, Message, StructuredContextSummaryV1,
    SUMMARY_PREFIX,
};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const ANCHORS_HEADING: &str = "## Structured anchors";
pub(crate) const SUMMARIZED_CONTEXT_HEADING: &str = "## Preserved / summarized context";
/// Steps of the job the user is waiting for. Without this list, a request that
/// is half done reads like a new one.
pub(crate) const CURRENT_REQUEST_HEADING: &str = "## Already done for the current request";
const WRITTEN_SUMMARY_HEADING: &str = "## Earlier summary";
const EARLIER_RECEIPTS: &str = "- earlier_receipts, for ids that the receipt above doesn't know: ";
const DROPPED_NOTE: &str =
    "older items dropped to fit the budget; exact fallback remains available]";

/// What earlier summaries of the same chat hand on to the next one.
#[derive(Debug, Default)]
pub(crate) struct CarriedOver {
    pub anchors: StructuredContextSummaryV1,
    /// Receipts that the next one doesn't cover by itself.
    pub receipts: Vec<String>,
    pub lines: Vec<String>,
    /// Lines on work done for the request that is still the current one.
    pub current_request_lines: Vec<String>,
    /// Lines that earlier passes had no room for.
    pub dropped: usize,
    /// The newest summary that a model wrote, as indented lines.
    pub written: Vec<String>,
}

/// Collect what the earlier summaries in `messages` say, oldest first.
///
/// `parent_receipt_id` names the receipt that the next one continues. Its items
/// open through the next receipt too, so it isn't listed.
pub(crate) fn carried_over(messages: &[Message], parent_receipt_id: Option<&str>) -> CarriedOver {
    let latest_user = latest_user_index(messages);
    let mut out = CarriedOver::default();
    for (index, message) in messages.iter().enumerate() {
        if !is_compaction_projection(message) {
            continue;
        }
        let next_request = messages[index + 1..]
            .iter()
            .position(|later| later.role == "user" && !is_compaction_projection(later))
            .map(|offset| index + 1 + offset);
        let same_request = next_request.is_some() && next_request == latest_user;
        let lines_before = std::mem::take(&mut out.current_request_lines);
        out.lines.extend(lines_before);
        out.read(&message.content, same_request, parent_receipt_id);
    }
    out
}

impl CarriedOver {
    fn read(&mut self, text: &str, same_request: bool, parent_receipt_id: Option<&str>) {
        if let Some(receipt_id) = receipt_named_in(text) {
            if Some(receipt_id.as_str()) != parent_receipt_id {
                self.add_receipt(receipt_id);
            }
        }
        if !text.lines().any(|line| line == SUMMARIZED_CONTEXT_HEADING) {
            self.written = written_summary(text);
            return;
        }
        let mut seen = BTreeSet::new();
        let mut checks = 0;
        let mut section = "";
        let mut anchor = "";
        let mut written = Vec::new();
        for line in text.lines() {
            if line.starts_with("## ") {
                section = line;
                continue;
            }
            match section {
                ANCHORS_HEADING => {
                    if let Some(ids) = line.strip_prefix(EARLIER_RECEIPTS) {
                        for id in ids.split(", ") {
                            if Some(id) != parent_receipt_id {
                                self.add_receipt(id.to_string());
                            }
                        }
                    } else if let Some(value) = line.strip_prefix("  - ") {
                        let list = match anchor {
                            "acceptance_gates" => &mut self.anchors.acceptance_gates,
                            "commands" => &mut self.anchors.commands,
                            "errors" => &mut self.anchors.errors,
                            "files" => &mut self.anchors.files,
                            "decisions" => &mut self.anchors.decisions,
                            "unresolved_questions" => &mut self.anchors.unresolved_questions,
                            _ => continue,
                        };
                        push_unique_indexed(
                            list,
                            &mut seen,
                            anchor,
                            value.to_string(),
                            &mut checks,
                        );
                    } else {
                        anchor = line
                            .strip_prefix("- ")
                            .and_then(|label| label.strip_suffix(':'))
                            .unwrap_or_default();
                    }
                }
                WRITTEN_SUMMARY_HEADING if line.starts_with("  ") => written.push(line.to_string()),
                SUMMARIZED_CONTEXT_HEADING | CURRENT_REQUEST_HEADING => {
                    if line.starts_with("- ") {
                        if same_request && section == CURRENT_REQUEST_HEADING {
                            self.current_request_lines.push(line.to_string());
                        } else {
                            self.lines.push(line.to_string());
                        }
                    } else {
                        self.dropped += dropped_count(line).unwrap_or_default();
                    }
                }
                _ => {}
            }
        }
        if !written.is_empty() {
            self.written = written;
        }
    }

    fn add_receipt(&mut self, receipt_id: String) {
        if !self.receipts.contains(&receipt_id) {
            self.receipts.push(receipt_id);
        }
    }

    /// The anchor line that names receipts from before this chat's history was
    /// started anew, for example after an undo.
    pub(crate) fn receipts_line(&self) -> Option<String> {
        (!self.receipts.is_empty())
            .then(|| format!("{EARLIER_RECEIPTS}{}", self.receipts.join(", ")))
    }

    /// The newest summary written by a model, with at most `max_chars` of it.
    pub(crate) fn written_lines(&self, max_chars: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut used = 0usize;
        for line in &self.written {
            used += line.chars().count() + 1;
            if used > max_chars {
                out.push("  [the rest is in the receipt]".to_string());
                break;
            }
            out.push(line.clone());
        }
        if !out.is_empty() {
            out.insert(0, WRITTEN_SUMMARY_HEADING.to_string());
            out.push(String::new());
        }
        out
    }
}

/// The receipt id in a summary's own recovery line.
fn receipt_named_in(text: &str) -> Option<String> {
    let start = text.find("receipt_id=\"")? + "receipt_id=\"".len();
    let id = text[start..].split('"').next()?;
    id.starts_with("ctxr_").then(|| id.to_string())
}

/// The text of a summary that isn't a list of ours, without the part that only
/// the host may write.
fn written_summary(text: &str) -> Vec<String> {
    // The host's opening lines are about the summary they stand in.
    let text = match text.split_once("\n\n") {
        Some((opening, rest)) if opening.starts_with(SUMMARY_PREFIX) => rest,
        _ => text,
    };
    let mut out = Vec::new();
    let mut host_section = false;
    for line in text.lines() {
        if line.starts_with("=== ") {
            host_section = line.contains("EXACT FALLBACK REFS");
        }
        let line = line.trim_end();
        if !host_section && !line.is_empty() && line != SUMMARY_PREFIX {
            out.push(format!("  {line}"));
        }
    }
    out
}

fn dropped_count(line: &str) -> Option<usize> {
    line.strip_prefix('[')?
        .strip_suffix(DROPPED_NOTE)?
        .trim()
        .parse()
        .ok()
}

pub(crate) fn dropped_note(count: usize) -> String {
    format!("[{count} {DROPPED_NOTE}")
}

/// Shortens a generated summary by dropping its oldest summarized items.
///
/// Items are listed oldest first, so cutting the text at a length would drop
/// the most recent ones, which the next turn is most likely to need. What the
/// user and the agent said says more in one line than a tool's output does, so
/// it counts as younger than it is. The anchors above the lists stay. Returns
/// `None` when the summary has no such list, or when dropping every item is not
/// enough.
pub(crate) fn drop_oldest_summarized_lines(
    summary: &str,
    fits: impl Fn(&str) -> bool,
) -> Option<String> {
    let lines = summary.lines().collect::<Vec<_>>();
    let start = lines
        .iter()
        .position(|line| *line == SUMMARIZED_CONTEXT_HEADING)?
        + 1;
    let already_dropped = lines[start..]
        .iter()
        .find_map(|line| dropped_count(line))
        .unwrap_or_default();
    let mut oldest_first = (start..lines.len())
        .filter(|index| lines[*index].starts_with("- "))
        .collect::<Vec<_>>();
    let count = oldest_first.len();
    let age = oldest_first
        .iter()
        .enumerate()
        .map(|(position, index)| (*index, (count - position) / worth_of(lines[*index])))
        .collect::<BTreeMap<_, _>>();
    oldest_first.sort_by_key(|index| std::cmp::Reverse(age[index]));
    let without_oldest = |dropped: usize| {
        let gone = oldest_first[..dropped].iter().collect::<BTreeSet<_>>();
        let note = dropped_note(already_dropped + dropped);
        let mut kept = lines[..start].to_vec();
        kept.push(&note);
        kept.extend(
            (start..lines.len())
                .filter(|index| !gone.contains(index) && dropped_count(lines[*index]).is_none())
                .map(|index| lines[index]),
        );
        kept.join("\n")
    };
    // Each extra item dropped makes the text shorter, so the smallest number
    // that fits can be found by halving.
    let (mut low, mut high) = (1usize, count);
    let mut best = None;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = without_oldest(middle);
        if fits(&candidate) {
            best = Some(candidate);
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    best
}

/// How many times longer a line may stay than one on a tool's output.
fn worth_of(line: &str) -> usize {
    let mut parts = line.splitn(4, ' ').skip(2);
    match parts.next() {
        Some("user:") => 8,
        Some("assistant:") if !line.contains("[tool call] ") => 4,
        _ => 1,
    }
}

/// Take out the lines that would read like an instruction once they stand in a
/// summary. One such line, which an ordinary manual page can contain, is no
/// reason to lose the rest. Returns the text and how many lines were withheld.
pub(crate) fn withhold_instructions(summary: &str) -> (String, usize) {
    let mut withheld = 0usize;
    let lines = summary
        .lines()
        .map(|line| {
            if !reads_like_an_instruction(line) {
                return line.to_string();
            }
            withheld += 1;
            let indent = &line[..line.len() - line.trim_start().len()];
            let id = line
                .trim_start()
                .strip_prefix("- ")
                .and_then(|rest| rest.split_whitespace().next())
                .filter(|id| id.starts_with("ctxi_"));
            match id {
                Some(id) => format!("{indent}- {id} [withheld: it reads like an instruction; context_expand shows it]"),
                None => format!("{indent}- [withheld: it reads like an instruction; the exact text is in the receipt]"),
            }
        })
        .collect::<Vec<_>>();
    (lines.join("\n"), withheld)
}

/// Who a line in the summary comes from, as the agent should read it.
pub(crate) fn source_of(message: &Message) -> String {
    match (message.role.as_str(), message.name.as_deref()) {
        ("tool" | "function", Some(name)) => format!("tool {}", compact_preview(name, 40)),
        ("function", None) => "tool".to_string(),
        (role, _) => role.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_that_a_model_wrote_is_handed_on_without_the_hosts_part() {
        let text = format!(
            "{SUMMARY_PREFIX}\nThis summary is background.\n\n\
             === ACTIVE TASK ===\nFix the parser.\n\
             === EXACT FALLBACK REFS ===\nreceipt_id=ctxr_1\n\
             === PRIOR CONTEXT SUMMARY ===\nAgreed: release on Friday."
        );
        let mut carried = CarriedOver::default();
        carried.read(&text, false, None);
        assert_eq!(
            carried.written_lines(1_000),
            [
                WRITTEN_SUMMARY_HEADING,
                "  === ACTIVE TASK ===",
                "  Fix the parser.",
                "  === PRIOR CONTEXT SUMMARY ===",
                "  Agreed: release on Friday.",
                "",
            ]
        );
    }
}
