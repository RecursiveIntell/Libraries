//! What stays word for word when a chat is shortened, and for how long.
//!
//! A host shortens the same chat again and again. That only keeps working when
//! recent messages win over old ones, nothing is kept for ever, and what is kept
//! leaves room, so that the next message doesn't call for another pass at once.
//! Everything let go here is listed in the summary and stored with its exact text.

use crate::{
    call_answered_by, estimated_synthetic_reserve_tokens, head_keep_max_tokens,
    is_aggressive_allocator, latest_user_index, lineage::is_compaction_projection, message_tokens,
    AuthorityClass, CompactionPolicy, ContextAllocationPlanV1, ContextItemV1, ItemType, Message,
};
use std::collections::{BTreeMap, BTreeSet};

fn is_instruction(message: &Message) -> bool {
    matches!(message.role.as_str(), "system" | "developer")
}

/// How many of the newest messages stay word for word.
///
/// `protect_last_n` is the most there can be. Half of an agent's messages are
/// tool results, and a few large ones are more than the whole target, so the
/// protected messages may also take no more than half of it. The newest step,
/// a call with its results, may take all the room there is: the agent hasn't
/// read those results yet. The newest message always stays.
pub(crate) fn recent_messages_that_fit(messages: &[Message], policy: &CompactionPolicy) -> usize {
    let limit = policy.protect_last_n.min(messages.len());
    let latest_user = latest_user_index(messages);
    let always_sent = |index: usize| Some(index) == latest_user || is_instruction(&messages[index]);
    let cost = |index: usize| {
        if always_sent(index) || is_compaction_projection(&messages[index]) {
            0
        } else {
            message_tokens(&messages[index], policy)
        }
    };
    let sent_anyway = (0..messages.len())
        .filter(|index| always_sent(*index))
        .map(|index| message_tokens(&messages[index], policy))
        .sum::<usize>();
    let room = policy
        .target_tokens
        .saturating_sub(sent_anyway)
        .saturating_sub(estimated_synthetic_reserve_tokens(policy));
    let share = room.min(policy.target_tokens / 2);
    let newest = messages.len() - 1;
    let newest_step = call_answered_by(messages, newest).unwrap_or(newest);

    let mut used = 0usize;
    let mut fitting = 0usize;
    for index in (messages.len() - limit..messages.len()).rev() {
        used = used.saturating_add(cost(index));
        // A tail that starts with a result brings the call along.
        let with_call = used.saturating_add(call_answered_by(messages, index).map_or(0, cost));
        let allowed = if index >= newest_step { room } else { share };
        if fitting > 0 && with_call > allowed {
            break;
        }
        fitting += 1;
    }
    fitting
}

/// Let kept messages go, oldest first, until what is sent leaves room.
///
/// Allocators keep whole kinds of messages whatever their age: errors, file
/// paths, evidence, rules. In a chat that is shortened again and again those
/// pile up until nothing fits. Ordinary ones go first, until a quarter of the
/// target is free. The protected beginning and then the user's own rules go
/// only when it can't be met otherwise. The instructions, the latest request
/// and the protected recent messages are never touched here.
///
/// Earlier summaries are never kept: the new summary takes over what they list.
pub(crate) fn let_oldest_go(
    messages: &[Message],
    plan: &mut ContextAllocationPlanV1,
    policy: &CompactionPolicy,
    target_binds: bool,
) {
    keep_rules_in_the_beginning(plan, policy);
    let tail_start = messages.len().saturating_sub(policy.protect_last_n);
    let tail_call = call_answered_by(messages, tail_start);
    let latest_user = latest_user_index(messages);
    let stays = |index: usize| {
        index >= tail_start
            || Some(index) == tail_call
            || Some(index) == latest_user
            || is_instruction(&messages[index])
    };
    let sent = plan
        .items
        .iter()
        .filter(|item| {
            stays(item.start_index) && !is_compaction_projection(&messages[item.start_index])
        })
        .map(|item| item.item_id.clone())
        .collect::<BTreeSet<_>>();
    for list in [
        &mut plan.summarized_item_ids,
        &mut plan.archived_item_ids,
        &mut plan.omitted_item_ids,
    ] {
        list.retain(|id| !sent.contains(id));
    }
    // A large result may be planned as stored only. While it is one of the
    // recent messages it is sent all the same, so the summary mustn't list it.
    let planned = plan
        .kept_item_ids
        .iter()
        .chain(&plan.quarantined_item_ids)
        .cloned()
        .collect::<BTreeSet<_>>();
    plan.kept_item_ids
        .extend(sent.into_iter().filter(|id| !planned.contains(id)));
    let kept = plan.kept_item_ids.iter().collect::<BTreeSet<_>>();
    let mut let_go = BTreeSet::new();
    let mut used = 0usize;
    let mut candidates = Vec::new();
    for item in &plan.items {
        let index = item.start_index;
        if is_compaction_projection(&messages[index]) {
            let_go.insert(item.item_id.clone());
            continue;
        }
        let cost = message_tokens(&messages[index], policy);
        if stays(index) {
            used = used.saturating_add(cost);
        } else if kept.contains(&item.item_id) {
            used = used.saturating_add(cost);
            candidates.push((worth_keeping(item, policy), index, cost, item));
        }
    }
    candidates.sort_by_key(|(worth, index, ..)| (*worth, *index));
    let most = policy
        .target_tokens
        .saturating_sub(estimated_synthetic_reserve_tokens(policy));
    for (worth, _, cost, item) in candidates {
        let limit = if worth == 0 {
            most.min(policy.target_tokens / 4 * 3)
        } else {
            most
        };
        if !target_binds || used <= limit {
            continue;
        }
        used = used.saturating_sub(cost);
        let_go.insert(item.item_id.clone());
    }
    if let_go.is_empty() {
        return;
    }
    for list in [
        &mut plan.kept_item_ids,
        &mut plan.summarized_item_ids,
        &mut plan.archived_item_ids,
        &mut plan.omitted_item_ids,
        &mut plan.quarantined_item_ids,
    ] {
        list.retain(|id| !let_go.contains(id));
    }
    plan.summarized_item_ids.extend(let_go);
}

fn worth_keeping(item: &ContextItemV1, policy: &CompactionPolicy) -> u8 {
    if matches!(item.item_type, ItemType::AcceptanceGate) {
        2
    } else {
        u8::from(item.start_index < policy.protect_first_n)
    }
}

/// A rule of the user's among the first messages is kept even where the
/// allocator would only store it.
fn keep_rules_in_the_beginning(plan: &mut ContextAllocationPlanV1, policy: &CompactionPolicy) {
    let limit = is_aggressive_allocator(policy).then(|| head_keep_max_tokens(policy));
    let rules = plan
        .items
        .iter()
        .filter(|item| {
            item.start_index < policy.protect_first_n
                && matches!(
                    item.authority_class,
                    AuthorityClass::MustPreserveExact | AuthorityClass::ActiveTask
                )
                && limit.map_or(true, |limit| item.approx_tokens <= limit)
                && !plan.kept_item_ids.contains(&item.item_id)
        })
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    plan.summarized_item_ids.retain(|id| !rules.contains(id));
    plan.omitted_item_ids.retain(|id| !rules.contains(id));
    plan.kept_item_ids.extend(rules);
}

/// Put every list of the plan in the order of the chat.
pub(crate) fn sort_by_message(plan: &mut ContextAllocationPlanV1) {
    let position = plan
        .items
        .iter()
        .map(|item| (item.item_id.clone(), item.start_index))
        .collect::<BTreeMap<_, _>>();
    for list in [
        &mut plan.kept_item_ids,
        &mut plan.summarized_item_ids,
        &mut plan.archived_item_ids,
        &mut plan.omitted_item_ids,
        &mut plan.quarantined_item_ids,
    ] {
        list.sort_by_key(|id| position.get(id).copied());
    }
}
