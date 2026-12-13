//! Target-only assembly, never inferred native ownership.
use crate::lowering::disposition::Rule;
use crate::{
    conversion::generation::{Conversion, ConversionBoundary},
    openai::{GenerationApi, lowering::RepresentationError},
    semantic::task::generation::*,
};
use std::collections::BTreeMap;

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
    if profile == GenerationApi::Responses {
        if groups.is_empty() {
            return Ok(None);
        }
        for group in groups {
            let positions: Vec<_> = group
                .members()
                .iter()
                .map(|id| {
                    items
                        .iter()
                        .position(|(owner, _)| owner == id)
                        .ok_or(RepresentationError::MessageGrouping)
                })
                .collect::<Result<_, _>>()?;
            if positions.windows(2).any(|w| w[1] != w[0] + 1) {
                return Err(RepresentationError::MessageGrouping);
            }
        }
        // An unrelated reasoning owner survives envelope omission unchanged.
        // Final lowering still checks its scope and value.
        if items.iter().any(|(id, item)| {
            matches!(item, Item::Reasoning(r) if r.replay.as_ref().is_some_and(|v|
                v.format() != ReplayFormat::ResponsesEncrypted)
                && groups.iter().any(|group| group.members().contains(id)))
        }) {
            return Err(RepresentationError::ReplayOrigin);
        }
        return Ok(Some(projection(
            vec![],
            Some(Rule::OMIT_RESPONSES_MESSAGE_ENVELOPES),
        )));
    }
    // Native containers without a Chat spelling lose only their grouping.
    // Protected replay owners must first pass the existing history-transfer path.
    let retained: Vec<_> = groups
        .iter()
        .filter(|group| crate::openai::chat::owners::owner(group, items).is_some())
        .cloned()
        .collect();
    if items.iter().any(|(id, item)| {
        matches!(item, Item::Reasoning(r) if r.replay.as_ref().is_some_and(|v|
            v.format() != ReplayFormat::ResponsesEncrypted)
            && groups.iter().any(|group| group.members().contains(id))
            && !retained.iter().any(|group| group.members().contains(id)))
    }) {
        return Err(RepresentationError::ReplayOrigin);
    }
    let removed = retained.len() != groups.len();
    // A singleton user/instruction already has exactly one target message.
    // Removing its redundant container is an equivalent representation.
    let lossy = groups.iter().any(|group| {
        crate::openai::chat::owners::owner(group, items).is_none()
            && !(group.members().len() == 1
                && items.iter().any(|(id, item)| {
                    id == &group.members()[0]
                        && matches!(
                            item,
                            Item::Message(Message {
                                role: MessageRole::User,
                                ..
                            }) | Item::Instruction(_)
                        )
                }))
    });
    let groups = retained.as_slice();
    let owners = crate::openai::chat::owners::owners(items, groups);
    let mut projected = groups.to_vec();
    let mut current = None;
    let mut additions: BTreeMap<ItemId, Vec<ItemId>> = BTreeMap::new();
    for (id, item) in items {
        match item {
            Item::Message(message) if message.role == MessageRole::Assistant => {
                current = (message.participant.is_none()
                    || groups.iter().any(|group| group.members().contains(id)))
                .then_some(*id);
            }
            Item::ToolCall(_) | Item::CustomCall(_) => {
                if let Some(owner) = owners.get(id) {
                    if current != Some(*owner) {
                        return Err(RepresentationError::MessageGrouping);
                    }
                } else if let Some(owner) = current {
                    // Do not extend a reported container with an independent item.
                    if !groups.iter().any(|g| g.members().contains(&owner)) {
                        additions.entry(owner).or_default().push(*id);
                    } else {
                        current = None;
                    }
                }
            }
            _ => current = None,
        }
    }
    if additions.is_empty() {
        return Ok(removed
            .then(|| projection(projected, lossy.then_some(Rule::REGROUP_CHAT_MESSAGE_ITEMS))));
    }
    if items.iter().any(|(id, item)| {
        matches!(item, Item::Reasoning(r) if r.replay.is_some()
            && additions.iter().any(|(owner, calls)| owner == id || calls.contains(id)))
    }) {
        return Err(RepresentationError::ReplayOrigin);
    }
    for (owner, calls) in additions {
        let mut value = owner.get();
        let id = loop {
            let id = GroupId::new(owner.scope(), value);
            if !projected.iter().any(|g| g.id() == id) {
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
