//! Generation input, protocol provenance, context validation and replay isolation.
use crate::{
    CodecError, DecodedRequest,
    failure::CarrierReason,
    semantic::{
        context::{ConversationContext, DeliveryIntent, ExecutionHints, ServicePolicy},
        value::Presence,
    },
};
#[derive(Clone, Debug, PartialEq)]
pub struct GenerationRequestEnvelope {
    pub task: DecodedRequest,
    pub model: String,
    pub context: ExecutionHints,
    pub service_policy: Option<ServicePolicy>,
    pub delivery: DeliveryIntent,
    pub conversation: Option<ConversationContext>,
    pub inferred_affinity: Option<crate::cache::InferredAffinity>,
    pub cache_session: Option<crate::cache::CacheSession>,
    pub source: Option<ClientProtocol>,
    pub n: Presence<u64>,
    /// Ignored client request field names, for diagnostics only; never encoded.
    pub ignored_fields: Vec<String>,
}
impl GenerationRequestEnvelope {
    /// Pure typed entry; model is a public label, not an origin or runtime target.
    pub fn from_generation(task: crate::DecodedRequest, model: &str) -> Result<Self, CodecError> {
        task.semantic.validate()?;
        if model.is_empty()
            || model.len() > 256
            || model.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(CodecError::invalid());
        }
        Ok(Self {
            task,
            model: model.into(),
            context: Default::default(),
            service_policy: None,
            delivery: Default::default(),
            conversation: None,
            cache_session: None,
            inferred_affinity: None,
            ignored_fields: vec![],
            source: None,
            n: Presence::Absent,
        })
    }
    pub fn check_grouping(&self) -> Result<(), CodecError> {
        if self.conversation.is_some() && self.cache_session.is_some() {
            return Err(CodecError::invalid());
        }
        Ok(())
    }
}
impl GenerationRequestEnvelope {
    /// Extend visible-history transfer with the selected codec's carrier policy.
    /// Dependency checks and alias pruning apply equally to same-issuer omissions.
    pub fn without_uncarried_reasoning(
        &self,
        target: Option<&crate::semantic::value::ReplayOrigin>,
        responses_reasoning_target: Option<&crate::semantic::value::ReplayOrigin>,
        uncarried: impl Fn(
            &crate::semantic::task::generation::ReasoningItem,
            Option<&crate::semantic::task::generation::Item>,
        ) -> Result<bool, CodecError>,
    ) -> Result<Option<GenerationRequestEnvelope>, CodecError> {
        use crate::semantic::task::generation::{Item, ItemLifecycle, MessageRole, ReplayFormat};
        use std::collections::BTreeSet;
        let fidelity = &self.task.fidelity;
        let items = self.task.semantic.items();
        fidelity.check_target_replay(&self.task.semantic, target)?;
        if responses_reasoning_target.is_some() && responses_reasoning_target != target {
            fidelity.check_target_replay(&self.task.semantic, responses_reasoning_target)?;
        }
        // Compaction replaces context; losing a foreign value is not a safe projection.
        for (id, item) in items {
            if let Item::Compaction(value) = item
                && !fidelity.compaction_matches(*id, value, target)
            {
                return Err(CodecError::Unsupported(CarrierReason::Replay));
            }
        }
        // Scoped IDs are unique. Affected reasoning is omitted; affected calls
        // and messages lose only their foreign attachments, not their content.
        let mut affected = BTreeSet::new();
        let mut partial = false;
        // Select backwards so shape checks see the next retained owner.
        let mut following = None;
        for (id, item) in items.iter().rev() {
            if let Item::Reasoning(reasoning) = item {
                let origin = match reasoning.replay.as_ref().map(|value| value.format()) {
                    Some(ReplayFormat::ResponsesEncrypted) => responses_reasoning_target.or(target),
                    _ => target,
                };
                let foreign = reasoning.replay.is_some()
                    && (origin.is_none() || fidelity.replay_origin(*id) != origin);
                if foreign || uncarried(reasoning, following)? {
                    affected.insert(*id);
                    partial |= reasoning
                        .replay
                        .as_ref()
                        .is_some_and(|v| v.replay_token().is_none());
                    continue;
                }
            }
            following = Some(item);
        }
        let omitted = affected.len();
        let mut foreign_parts = BTreeSet::new();
        for (id, item) in items {
            match item {
                Item::Message(message) => {
                    for part in &message.parts {
                        if let Some(value) = &part.replay {
                            let origin = fidelity
                                .part_replay_origin(*id, part.id)
                                .ok_or(CodecError::invalid())?;
                            if Some(origin) != target {
                                if message.status != ItemLifecycle::Completed
                                    || value.replay_token().is_none()
                                {
                                    return Err(CodecError::Unsupported(CarrierReason::Replay));
                                }
                                affected.insert(*id);
                                foreign_parts.insert((*id, part.id));
                            }
                        }
                    }
                }
                Item::ToolCall(call) => {
                    if let Some(value) = &call.replay {
                        let origin = fidelity.replay_origin(*id).ok_or(CodecError::invalid())?;
                        if Some(origin) != target {
                            if call.status != ItemLifecycle::Completed
                                || value.replay_token().is_none()
                            {
                                return Err(CodecError::Unsupported(CarrierReason::Replay));
                            }
                            affected.insert(*id);
                        }
                    }
                }
                _ => {}
            }
        }
        if affected.is_empty() {
            return Ok(None);
        }
        if partial
            || omitted != 0 && self.task.semantic.reasoning().read_history.as_ref() == Some(&true)
        {
            return Err(CodecError::Unsupported(CarrierReason::Reasoning));
        }
        let mut copy = self.clone();
        // Responses item IDs can be paired with discarded reasoning. Forget only
        // call wire aliases in affected assistant runs; semantic call IDs and links
        // stay unchanged. Part/call replay is removed without deleting its visible owner.
        let assistant = |item: &Item| match item {
            Item::Reasoning(_) | Item::ToolCall(_) | Item::CustomCall(_) => true,
            Item::Message(message) => message.role == MessageRole::Assistant,
            _ => false,
        };
        for run in items.chunk_by(|a, b| assistant(&a.1) && assistant(&b.1)) {
            if run.iter().any(|(id, _)| affected.contains(id)) {
                if run.iter().any(|(id, item)| {
                    !affected.contains(id)
                        && matches!(item, Item::Reasoning(reasoning) if reasoning.replay.is_some())
                }) && run.iter().any(|(id, item)| {
                    matches!(item, Item::ToolCall(_) | Item::CustomCall(_))
                        && fidelity.response_item_id(*id).is_some()
                }) {
                    return Err(CodecError::Unsupported(CarrierReason::Replay));
                }
                for (id, item) in run {
                    if matches!(item, Item::ToolCall(_) | Item::CustomCall(_)) {
                        copy.task.fidelity.remove_response_item_id(*id);
                    }
                }
            }
        }
        let mut retained = Vec::with_capacity(items.len() - omitted);
        for (id, item) in items {
            if !affected.contains(id) {
                retained.push((*id, item.clone()));
                continue;
            }
            match item {
                Item::Reasoning(_) => continue,
                Item::Message(message) => {
                    let mut message = message.clone();
                    for part in &mut message.parts {
                        if foreign_parts.contains(&(*id, part.id)) {
                            part.replay = None;
                            copy.task.fidelity.remove_part_replay(*id, part.id);
                        }
                    }
                    retained.push((*id, Item::Message(message)));
                }
                Item::ToolCall(call) => {
                    let mut call = call.clone();
                    call.replay = None;
                    copy.task.fidelity.remove_replay(*id);
                    retained.push((*id, Item::ToolCall(call)));
                }
                _ => unreachable!("only reasoning and replay attachment owners are affected"),
            }
        }
        copy.task.semantic = copy.task.semantic.with_items(retained)?;
        copy.task.fidelity.retain_owners(copy.task.semantic.items());
        Ok(Some(copy))
    }
}

/// Downstream wire identity, independent of the selected upstream endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ClientProtocol {
    Chat,
    Responses,
    Messages,
    Interactions,
}
impl ClientProtocol {
    /// Every public Generation client protocol.
    pub const ALL: [Self; 4] = [
        Self::Chat,
        Self::Responses,
        Self::Messages,
        Self::Interactions,
    ];
}
impl From<crate::openai::GenerationApi> for ClientProtocol {
    fn from(profile: crate::openai::GenerationApi) -> Self {
        match profile {
            crate::openai::GenerationApi::Chat => Self::Chat,
            crate::openai::GenerationApi::Responses => Self::Responses,
        }
    }
}
