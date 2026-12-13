//! Target-only assembly, never inferred native ownership.
use crate::lowering::disposition::Rule;
use crate::{
    conversion::generation::{Conversion, ConversionBoundary},
    openai::{GenerationApi, lowering::RepresentationError},
    semantic::task::generation::*,
};
use std::collections::{BTreeMap, BTreeSet};

/// Chat history has parallel content and call fields, not an interleaved block
/// list. Only a contiguous, explicit assistant turn authorizes moving text.
pub(crate) fn regroup_post_call_text(
    request: &GenerationRequest,
) -> Result<Option<GenerationRequest>, GenerationError> {
    let mut groups = std::borrow::Cow::Borrowed(request.message_envelopes());
    let turns: BTreeMap<_, _> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| g.role() == MessageEnvelopeRole::Assistant && g.members().len() > 1)
        .map(|(index, g)| (g.members()[0], index))
        .collect();
    if turns.is_empty() {
        return Ok(None);
    }
    let source = request.items();
    let mut items = Vec::new();
    let mut cursor = 0;
    for (start, (id, _)) in source.iter().enumerate() {
        let Some(&index) = turns.get(id) else {
            continue;
        };
        let group = &groups[index];
        let end = start + group.members().len();
        let Some(turn) = source.get(start..end) else {
            continue;
        };
        if !turn.iter().map(|(id, _)| id).eq(group.members()) {
            continue;
        }
        let Some((owner, message)) = post_call_message(turn) else {
            continue;
        };
        items.extend_from_slice(&source[cursor..start]);
        let first = items.len();
        items.push((owner, Item::Message(message)));
        items.extend(
            turn.iter()
                .filter(|(_, item)| !matches!(item, Item::Message(_)))
                .cloned(),
        );
        let members = items[first..].iter().map(|(id, _)| *id).collect();
        groups.to_mut()[index] = MessageEnvelope::new(group.id(), group.role(), members)?;
        cursor = end;
    }
    if cursor == 0 {
        return Ok(None);
    }
    items.extend_from_slice(&source[cursor..]);
    request
        .clone()
        .with_items_and_envelopes(items, groups.into_owned())
        .map(Some)
}

fn post_call_message(turn: &[(ItemId, Item)]) -> Option<(ItemId, Message)> {
    // Ordinary text followed by calls needs neither a copy nor a loss receipt.
    if !turn.windows(2).any(|pair| {
        matches!(pair[0].1, Item::ToolCall(_) | Item::CustomCall(_))
            && matches!(pair[1].1, Item::Message(_))
    }) {
        return None;
    }
    let mut merged: Option<(ItemId, Message)> = None;
    for (id, item) in turn {
        if item.has_replay_attachment()
            || item.cache_boundaries().next().is_some()
            || item
                .lifecycle()
                .is_some_and(|s| s != ItemLifecycle::Completed)
        {
            return None;
        }
        match item {
            Item::ToolCall(call) if call.context.is_direct() => {}
            Item::CustomCall(call) if call.context.is_direct() => {}
            Item::Message(m)
                if m.participant.is_none()
                    && m.phase.is_none()
                    && !m.parts.is_empty()
                    && m.parts.iter().all(
                        |part| matches!(&part.content, ContentPart::Text(t) if t.is_plain()),
                    ) =>
            {
                if let Some((_, message)) = &mut merged {
                    message.parts.extend_from_slice(&m.parts);
                } else {
                    merged = Some((*id, m.clone()));
                }
            }
            _ => return None,
        }
    }
    merged
}

pub fn project(
    items: &[(ItemId, Item)],
    groups: &[MessageEnvelope],
    profile: GenerationApi,
) -> Result<Option<Conversion<Vec<MessageEnvelope>>>, RepresentationError> {
    let projection = |value, rule: Option<Rule>| Conversion {
        value,
        evidence: rule
            .map(|rule| rule.effect(ConversionBoundary::RequestProject))
            .into_iter()
            .collect(),
    };
    let index = crate::openai::chat::owners::Index::new(items, groups);
    // Neither target can omit an envelope carrying a foreign replay owner.
    // Reasoning never belongs to a Chat-shaped content + calls envelope.
    let protected = |group: &MessageEnvelope| {
        group.members().iter().any(|id| {
            matches!(index.item(id), Some(Item::Reasoning(r)) if r.replay.as_ref().is_some_and(|v|
            v.format() != ReplayFormat::ResponsesEncrypted))
        })
    };
    if profile == GenerationApi::Responses {
        if groups.is_empty() {
            return Ok(None);
        }
        if groups.iter().any(|group| !index.adjacent(group)) {
            return Err(RepresentationError::MessageGrouping);
        }
        // An unrelated reasoning owner survives envelope omission unchanged.
        // Final lowering still checks its scope and value.
        if groups.iter().any(protected) {
            return Err(RepresentationError::ReplayOrigin);
        }
        return Ok(Some(projection(
            vec![],
            Some(Rule::OMIT_RESPONSES_MESSAGE_ENVELOPES),
        )));
    }
    // Native containers without a Chat spelling lose only their grouping.
    // Protected replay owners must first pass the existing history-transfer path.
    let mut owners = BTreeMap::new();
    let mut retained = Vec::new();
    let mut lossy = false;
    for group in groups {
        if let Some(owner) = index.chat_owner(group) {
            // Include the message itself: even a singleton is a closed container.
            owners.extend(group.members().iter().map(|id| (*id, owner)));
            retained.push(group);
        } else if protected(group) {
            return Err(RepresentationError::ReplayOrigin);
        } else {
            // Singleton user/instruction containers already have one target message.
            lossy |= !matches!(group.members(), [id] if matches!(index.item(id),
                Some(Item::Message(Message { role: MessageRole::User, .. }) | Item::Instruction(_))));
        }
    }
    let mut current = None;
    let mut additions: BTreeMap<ItemId, Vec<ItemId>> = BTreeMap::new();
    for (id, item) in items {
        match item {
            Item::Message(message) if message.role == MessageRole::Assistant => {
                current = (message.participant.is_none() || owners.contains_key(id)).then_some(*id);
            }
            Item::ToolCall(_) | Item::CustomCall(_) => {
                if let Some(owner) = owners.get(id) {
                    if current != Some(*owner) {
                        return Err(RepresentationError::MessageGrouping);
                    }
                } else if let Some(owner) = current {
                    // Do not extend a reported container with an independent item.
                    if !owners.contains_key(&owner) {
                        additions.entry(owner).or_default().push(*id);
                    } else {
                        current = None;
                    }
                }
            }
            _ => current = None,
        }
    }
    if additions.is_empty() && retained.len() == groups.len() {
        return Ok(None);
    }
    let mut projected: Vec<_> = retained.into_iter().cloned().collect();
    if additions.is_empty() {
        return Ok(Some(projection(
            projected,
            lossy.then_some(Rule::REGROUP_CHAT_MESSAGE_ITEMS),
        )));
    }
    // Only ungrouped assistant messages and calls enter additions, never reasoning.
    let mut used: BTreeSet<_> = projected.iter().map(MessageEnvelope::id).collect();
    for (owner, calls) in additions {
        let mut value = owner.get();
        let id = loop {
            let id = GroupId::new(owner.scope(), value);
            if used.insert(id) {
                break id;
            }
            value = value
                .checked_add(1)
                .ok_or(RepresentationError::MessageGrouping)?;
        };
        let mut members = vec![owner];
        members.extend(calls);
        projected.push(MessageEnvelope::new(
            id,
            MessageEnvelopeRole::Assistant,
            members,
        )?);
    }
    Ok(Some(projection(
        projected,
        Some(Rule::REGROUP_CHAT_MESSAGE_ITEMS),
    )))
}
