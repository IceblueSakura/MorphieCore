//! Final carrier constraints used by OpenAI request and response encoders.
//! Callers retain their original validation stages after target projection.
use crate::{
    failure::CarrierReason,
    openai::{CodecError, GenerationApi},
    semantic::task::generation::*,
};

pub(in crate::openai) fn check_response_carriers(
    response: &GenerationResponse,
) -> Result<(), CodecError> {
    if response.usage().is_some_and(|usage| {
        usage.output_relation != OutputTokenRelation::IncludesReasoning
            || usage.total_relation != TotalTokenRelation::InputAndOutput
            || usage.input_relation != InputTokenRelation::IncludesCache
            || usage.input_tokens.is_none()
            || usage.output_tokens.is_none()
            || usage.total_tokens.is_none()
    }) {
        return Err(CodecError::Unsupported(CarrierReason::Usage));
    }
    if response.progress() != InteractionProgress::Unreported {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    Ok(())
}

pub(in crate::openai) fn check_item_carriers(items: &[(ItemId, Item)]) -> Result<(), CodecError> {
    if items
        .iter()
        .any(|(_, item)| matches!(item, Item::ProviderTool(_)))
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if items.iter().any(|(_, item)| match item {
        Item::ToolCall(call) => call.context.alias_domain.is_some(),
        Item::CustomCall(call) => call.context.alias_domain.is_some(),
        Item::ToolResult(result) | Item::CustomResult(result) => {
            result.context.alias_domain.is_some()
        }
        _ => false,
    }) {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    let foreign_replay = |item: &Item| match item {
        Item::Reasoning(r) => r
            .replay
            .as_ref()
            .is_some_and(|value| value.format() != ReplayFormat::ResponsesEncrypted),
        _ => false,
    };
    if items.iter().any(|(_, item)| foreign_replay(item)) {
        return Err(CodecError::Unsupported(CarrierReason::Replay));
    }
    if items
        .iter()
        .any(|(_, item)| matches!(item, Item::Compaction(value) if value.replay_token().is_none()))
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if items.iter().any(|(_, item)| {
        matches!(item, Item::ToolCall(call) if !matches!(call.arguments, ToolArguments::Raw(_)))
    }) {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    let unrepresentable_result = |item: &Item| match item {
        Item::ToolResult(r) => {
            r.execution.is_some()
                || r.is_error.is_some()
                || matches!(r.output, ToolOutput::Structured(_))
        }
        Item::CustomResult(r) => {
            r.execution.is_some()
                || r.is_error.is_some()
                || matches!(r.output, ToolOutput::Structured(_))
                || r.call_id.is_none()
                || r.name.is_some()
        }
        _ => false,
    };
    if items.iter().any(|(_, item)| unrepresentable_result(item)) {
        return Err(CodecError::Unsupported(CarrierReason::Tools));
    }
    Ok(())
}
pub(in crate::openai) fn check_message_carriers(
    items: &[(ItemId, Item)],
    groups: &[MessageEnvelope],
    profile: GenerationApi,
) -> Result<std::collections::BTreeSet<ItemId>, CodecError> {
    if profile != GenerationApi::Chat && items.iter().any(|(_, i)| i.participant().is_some()) {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if items.iter().any(|(_, item)| {
        item.cache_boundaries().any(|cache| {
            profile == GenerationApi::Chat || matches!(cache, PrefixCacheBoundary::Ttl(_))
        })
    }) {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if profile == GenerationApi::Chat
        && items
            .iter()
            .any(|(_, item)| matches!(item, Item::Compaction(_)))
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if profile == GenerationApi::Responses && !groups.is_empty() {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    crate::openai::chat::owners::contiguous(items, groups)
        .filter(|ownership| !ownership.foreign_groups)
        .map(|ownership| ownership.calls)
        .ok_or(CodecError::Unsupported(CarrierReason::Unavailable))
}
