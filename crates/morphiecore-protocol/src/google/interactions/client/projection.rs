//! Downstream Interactions delivery projection, usage conversion, and metadata rules.
use crate::{
    CodecError, DecodedResponse, ResponseMetadata,
    conversion::generation::{Change, ConversionBoundary, Effect, Field, Owner, RuleId},
    failure::{CarrierReason, ShapeReason},
    semantic::{
        context::{ExecutionHints, ServiceClass},
        task::generation::*,
    },
};
use serde_json::{Map, Value, json};

pub const OMIT_INTERACTIONS_REPORTED_SERVICE_CLASS_RULE: &str =
    "interactions.omit-reported-service-class.v1";
pub const OMIT_INTERACTIONS_COMPLETION_CAUSE_RULE: &str = "interactions.omit-completion-cause.v1";
pub const OMIT_INTERACTIONS_REFUSAL_DETAILS_RULE: &str = "interactions.omit-refusal-details.v1";
pub const INTERACTIONS_USAGE_PROJECTION_RULE: &str = "interactions.usage-projection.v1";

pub fn service_tier_wire(class: ServiceClass) -> Option<&'static str> {
    match class {
        ServiceClass::StandardProcessing => Some("standard"),
        ServiceClass::FlexibleProcessing => Some("flex"),
        ServiceClass::PriorityProcessing => Some("priority"),
        _ => None,
    }
}

pub fn validate_metadata(metadata: &ResponseMetadata) -> Result<(), CodecError> {
    metadata.context.validate()?;
    if metadata
        .context
        .reports
        .iter()
        .any(|r| r.settings.as_ref().is_some_and(|s| !s.safety.is_empty()))
    {
        return Err(CodecError::Unsupported(CarrierReason::Safety));
    }
    Ok(())
}

pub fn project_metadata(metadata: &mut ResponseMetadata) -> Result<(), CodecError> {
    validate_metadata(metadata)?;
    for report in metadata.context.reports.iter_mut() {
        if report
            .service_class
            .as_ref()
            .is_some_and(|class| service_tier_wire(*class).is_none())
        {
            report.service_class = None;
        }
    }
    crate::reports::single_view(&mut metadata.context.reports)?;
    Ok(())
}

pub fn metadata_losses(metadata: &ResponseMetadata) -> Vec<Effect> {
    let mut losses = vec![];
    if metadata.context.reports.iter().any(|r| {
        r.service_class
            .as_ref()
            .is_some_and(|class| service_tier_wire(*class).is_none())
    }) {
        losses.push(Effect::Field {
            rule: RuleId::new(OMIT_INTERACTIONS_REPORTED_SERVICE_CLASS_RULE),
            field: Field::ServiceClass,
            boundary: ConversionBoundary::ResponseProject,
            change: Change::Omit,
            owner: Owner::Root,
        });
    }
    losses
}

pub(crate) fn terminal_losses(
    details: &TerminalDetails,
    boundary: ConversionBoundary,
) -> Vec<Effect> {
    let mut losses = vec![];
    if details.completion.is_some() {
        losses.push(Effect::Field {
            rule: RuleId::new(OMIT_INTERACTIONS_COMPLETION_CAUSE_RULE),
            field: Field::Completion,
            boundary,
            change: Change::Omit,
            owner: Owner::Root,
        });
    }
    if details.refusal.is_some() {
        losses.push(Effect::Field {
            rule: RuleId::new(OMIT_INTERACTIONS_REFUSAL_DETAILS_RULE),
            field: Field::Refusal,
            boundary,
            change: Change::Omit,
            owner: Owner::Root,
        });
    }
    losses
}

/// Convert Unix epoch seconds to ISO-8601 UTC (`YYYY-MM-DDThh:mm:ssZ`).
/// Input is supplied by Runtime envelope metadata, never read from a system clock here.
pub fn format_iso8601_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm over the proleptic Gregorian calendar.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };

    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub fn timestamp_iso8601(metadata: &ResponseMetadata) -> Result<String, CodecError> {
    let secs = metadata
        .created
        .as_ref()
        .and_then(|n| n.as_u64())
        .ok_or(CodecError::Invalid(ShapeReason::Metadata))?;
    Ok(format_iso8601_utc(secs))
}

pub fn status_wire(outcome: Outcome, has_calls: bool) -> Result<&'static str, CodecError> {
    match outcome {
        Outcome::Completed if has_calls => Ok("requires_action"),
        Outcome::Completed => Ok("completed"),
        Outcome::Incomplete => Ok("incomplete"),
        Outcome::Failed | Outcome::Cancelled => {
            Err(CodecError::Unsupported(CarrierReason::Terminal))
        }
    }
}

pub fn call_arguments_object(call: &ToolCall) -> Result<Value, CodecError> {
    if !call.context.is_direct() || call.context.alias_domain.is_some() {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    let parsed = match &call.arguments {
        ToolArguments::Structured(value) => value.clone(),
        ToolArguments::Raw(raw) if raw.is_empty() => StructuredValue::new(json!({}))?,
        ToolArguments::Raw(raw) => StructuredValue::from_bytes(raw.as_bytes())?,
        ToolArguments::StructuredPartial(_) => {
            return Err(CodecError::Unsupported(CarrierReason::Tools));
        }
    };
    if !parsed.value().is_object() {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    Ok(parsed.value().clone())
}

/// Validate finished tool call arguments before committing response JSON or SSE terminal.
pub fn validate_tool_calls(response: &DecodedResponse) -> Result<(), CodecError> {
    for (_, item) in response.semantic.items() {
        if let Item::ToolCall(call) = item {
            if call.call_id.as_str().is_empty() || call.name.as_str().is_empty() {
                return Err(CodecError::Invalid(ShapeReason::InvalidValue));
            }
            if matches!(call.arguments, ToolArguments::StructuredPartial(_))
                && call.status == ItemLifecycle::Incomplete
                && response.semantic.outcome() == Outcome::Incomplete
                && response.semantic.details().incomplete == Some(IncompleteReason::MaxOutputTokens)
                && call.context.is_direct()
                && call.context.alias_domain.is_none()
            {
                continue;
            }
            call_arguments_object(call)?;
        }
    }
    Ok(())
}

fn modality_label(modality: TokenModality) -> Option<&'static str> {
    match modality {
        TokenModality::Text => Some("text"),
        TokenModality::Image => Some("image"),
        TokenModality::Audio => Some("audio"),
        TokenModality::Video => Some("video"),
        TokenModality::Document => Some("document"),
        TokenModality::Unspecified => None,
    }
}

fn grounding_kind_label(kind: ToolUsageKind) -> Option<&'static str> {
    match kind {
        ToolUsageKind::WebSearch => Some("google_search"),
        ToolUsageKind::MapSearch => Some("google_maps"),
        ToolUsageKind::Retrieval => Some("retrieval"),
        ToolUsageKind::WebFetch | ToolUsageKind::Unreported => None,
    }
}

fn encode_modalities(entries: &[&ModalityTokens]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            let mut o = Map::new();
            if let Some(modality) = entry.modality.and_then(modality_label) {
                o.insert("modality".into(), json!(modality));
            }
            if let Some(tokens) = entry.tokens {
                o.insert("tokens".into(), json!(tokens));
            }
            Value::Object(o)
        })
        .collect()
}

/// Encode Interactions usage in `OutputTokenRelation::ExcludesReasoning` convention.
/// Never double-counts `total_thought_tokens` into `total_output_tokens`.
pub fn encode_usage(
    reports: &UsageReports,
    delivery_usage: Option<&Usage>,
) -> Result<Option<Value>, CodecError> {
    let report = reports.operation();
    let reported = report.map(UsageReport::reported_usage);
    let Some(base) = delivery_usage.or(reported.as_ref()) else {
        return Ok(None);
    };
    base.validate()?;

    let mut out = Map::new();
    let input = base.input_tokens;
    let mut output = base.output_tokens;
    let thoughts = base.reasoning_tokens;
    let cached = base.cached_input_tokens;
    let mut total = base.total_tokens;

    if let Some(n) = output
        && base.output_relation == OutputTokenRelation::IncludesReasoning
        && let Some(r) = thoughts
    {
        output = Some(
            n.checked_sub(r)
                .ok_or(CodecError::Invalid(ShapeReason::Usage))?,
        );
    }

    if total.is_none()
        && let (Some(i), Some(o)) = (input, output)
    {
        total = i
            .checked_add(o)
            .and_then(|s| s.checked_add(thoughts.unwrap_or(0)));
    }

    if let Some(v) = input {
        out.insert("total_input_tokens".into(), json!(v));
    }
    if let Some(v) = output {
        out.insert("total_output_tokens".into(), json!(v));
    }
    if let Some(v) = thoughts {
        out.insert("total_thought_tokens".into(), json!(v));
    }
    if let Some(v) = cached {
        out.insert("total_cached_tokens".into(), json!(v));
    }
    if let Some(report) = report {
        if let UsageAccounting::SplitGeneration {
            tool_input_tokens: Some(tool_tokens),
            ..
        } = report.accounting
        {
            out.insert("total_tool_use_tokens".into(), json!(tool_tokens));
        }
        // Only emit detailed modality arrays when they come from a compatible Interactions/neutral breakdown.
        if report.counts.input_relation == InputTokenRelation::IncludesCache
            && report.counts.output_relation == OutputTokenRelation::ExcludesReasoning
        {
            for (bucket, field) in [
                (UsageBucket::Input, "input_tokens_by_modality"),
                (UsageBucket::ToolInput, "tool_use_tokens_by_modality"),
                (UsageBucket::Output, "output_tokens_by_modality"),
                (UsageBucket::CacheRead, "cached_tokens_by_modality"),
            ] {
                let list: Vec<_> = report
                    .details
                    .modalities
                    .iter()
                    .filter(|entry| entry.bucket == bucket)
                    .collect();
                if !list.is_empty() {
                    out.insert(field.into(), Value::Array(encode_modalities(&list)));
                }
            }
            if !report.details.tool_requests.is_empty() {
                let grounding: Vec<_> = report
                    .details
                    .tool_requests
                    .iter()
                    .map(|entry| {
                        let mut o = Map::new();
                        if let Some(kind) = grounding_kind_label(entry.kind) {
                            o.insert("type".into(), json!(kind));
                        }
                        if let Some(count) = entry.count {
                            o.insert("count".into(), json!(count));
                        }
                        Value::Object(o)
                    })
                    .collect();
                out.insert("grounding_tool_count".into(), Value::Array(grounding));
            }
        }
    }
    if let Some(v) = total {
        out.insert("total_tokens".into(), json!(v));
    }

    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(out)))
    }
}

pub(crate) fn check_context_empty(metadata: &ResponseMetadata) -> Result<(), CodecError> {
    if metadata.context.execution != ExecutionHints::default() {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    crate::reports::validate_single(&metadata.context.reports)
}
