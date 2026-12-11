//! Non-streaming Interactions JSON response rendering over the shared delivery projection.
use super::projection::{
    call_arguments_object, check_context_empty, encode_usage, service_tier_wire, status_wire,
    timestamp_iso8601, validate_metadata, validate_tool_calls,
};
use crate::{CodecError, DecodedResponse, failure::CarrierReason, semantic::task::generation::*};
use serde_json::{Map, Value, json};

pub fn encode_client_response(
    response: &DecodedResponse,
    model: &str,
) -> Result<Value, CodecError> {
    response.metadata.validate()?;
    validate_metadata(&response.metadata)?;
    check_context_empty(&response.metadata)?;
    let semantic = &response.semantic;
    if semantic
        .items()
        .iter()
        .any(|(_, item)| item.has_replay_attachment())
    {
        return Err(CodecError::Unsupported(CarrierReason::Replay));
    }
    if !semantic.safety_reports().is_empty() {
        return Err(CodecError::Unsupported(CarrierReason::Safety));
    }
    validate_tool_calls(response)?;

    let mut steps = Vec::new();
    let mut has_calls = false;

    for (_, item) in semantic.items() {
        match item {
            Item::Reasoning(reasoning) => {
                let mut summary = Vec::new();
                for (_, part) in &reasoning.parts {
                    let (ReasoningContent::Summary(text) | ReasoningContent::Text(text)) = part;
                    if !text.as_str().is_empty() {
                        summary.push(json!({"type": "text", "text": text.as_str()}));
                    }
                }
                let signature = reasoning
                    .replay
                    .as_ref()
                    .map(ReplayValue::as_str)
                    .filter(|s| !s.is_empty());
                if summary.is_empty() && signature.is_none() {
                    continue;
                }
                let mut step = Map::new();
                step.insert("type".into(), json!("thought"));
                if !summary.is_empty() {
                    step.insert("summary".into(), Value::Array(summary));
                }
                if let Some(sig) = signature {
                    step.insert("signature".into(), json!(sig));
                }
                steps.push(Value::Object(step));
            }
            Item::Message(message) if message.role == MessageRole::Assistant => {
                if message.phase.is_some() {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                let mut content = Vec::new();
                for part in &message.parts {
                    match &part.content {
                        ContentPart::Text(text) => {
                            if text.logprobs().as_ref().is_some_and(|p| !p.is_empty())
                                || !text.annotations().is_empty()
                            {
                                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                            }
                            if !text.as_str().is_empty() {
                                content.push(json!({"type": "text", "text": text.as_str()}));
                            }
                        }
                        ContentPart::Refusal(refusal) => {
                            if refusal.logprobs().as_ref().is_some_and(|p| !p.is_empty()) {
                                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                            }
                            if !refusal.as_str().is_empty() {
                                content.push(json!({"type": "text", "text": refusal.as_str()}));
                            }
                        }
                        _ => {
                            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                        }
                    }
                }
                if !content.is_empty() {
                    steps.push(json!({
                        "type": "model_output",
                        "content": content,
                    }));
                }
            }
            Item::ToolCall(call) => {
                has_calls = true;
                let arguments = if matches!(call.arguments, ToolArguments::StructuredPartial(_)) {
                    json!({})
                } else {
                    call_arguments_object(call)?
                };
                steps.push(json!({
                    "type": "function_call",
                    "id": call.call_id.as_str(),
                    "name": call.name.as_str(),
                    "arguments": arguments,
                }));
            }
            _ => {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
        }
    }

    let id = response.metadata.required_id()?;
    let created = timestamp_iso8601(&response.metadata)?;
    let status = status_wire(semantic.outcome(), has_calls)?;
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("object".into(), json!("interaction"));
    out.insert("model".into(), json!(model));
    out.insert("status".into(), json!(status));
    out.insert("created".into(), json!(created));
    out.insert("updated".into(), json!(created));
    out.insert("steps".into(), Value::Array(steps));

    if let Some(class) = response.metadata.context.service_class() {
        let tier = service_tier_wire(*class).ok_or(CodecError::Unsupported(
            CarrierReason::Field(crate::conversion::generation::Field::ServiceClass),
        ))?;
        out.insert("service_tier".into(), json!(tier));
    }

    let fallback = response.metadata.delivery.as_ref().and_then(|d| d.usage);
    if let Some(usage) = encode_usage(semantic.usage_reports(), fallback.as_ref())? {
        out.insert("usage".into(), usage);
    }

    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ResponseMetadata,
        conversion::generation::EvidenceDelta,
        fidelity::FidelityRecords,
        semantic::{
            context::{
                ReportPhase, ResponseContext, ResponseReport, ResponseReports, ServiceClass,
            },
            value::Text,
        },
    };

    #[test]
    fn renders_completed_requires_action_and_usage_without_double_counting() {
        let items = vec![
            (
                ItemId::new(1),
                Item::Reasoning(ReasoningItem {
                    parts: vec![(
                        PartId::new(10),
                        ReasoningContent::Summary(Text::new("Plan", "test", 64).unwrap()),
                    )],
                    status: ItemLifecycle::Completed,
                    replay: Some(ReplayValue::final_value(
                        ReplayFormat::ResponsesEncrypted,
                        Text::new("mc1.sealed.sig", "test", 64).unwrap(),
                    )),
                }),
            ),
            (
                ItemId::new(2),
                Item::ToolCall(ToolCall {
                    call_id: Text::new("call_1", "test", 64).unwrap(),
                    name: Text::new("lookup", "test", 64).unwrap(),
                    arguments: ToolArguments::Raw(r#"{"q":"hi"}"#.into()),
                    status: ItemLifecycle::Completed,
                    replay: None,
                    cache: None,
                    context: Default::default(),
                }),
            ),
        ];
        let mut usage = Usage::operation(10, 8, 18);
        usage.reasoning_tokens = Some(5);
        usage.output_relation = OutputTokenRelation::IncludesReasoning;
        let semantic = GenerationResponse::new(items, Outcome::Completed)
            .unwrap()
            .with_usage(Some(usage))
            .unwrap();
        let mut metadata = ResponseMetadata {
            source_failure: None,
            delivery: None,
            storage: None,
            id: Some("int_123".into()),
            model: "gemini-4-carbon".into(),
            created: Some(1_700_000_000.into()),
            context: ResponseContext::default(),
            instruction_fidelity: FidelityRecords::default(),
        };
        metadata.context.reports = ResponseReports::phased(
            ReportPhase::Terminal,
            ResponseReport {
                service_class: Some(ServiceClass::PriorityProcessing),
                ..Default::default()
            },
        );
        let decoded = DecodedResponse {
            semantic,
            metadata,
            evidence: EvidenceDelta::default(),
            fidelity: FidelityRecords::default(),
        };
        let rendered = encode_client_response(&decoded, "gemini-4-carbon").unwrap();
        assert_eq!(rendered["object"], "interaction");
        assert_eq!(rendered["status"], "requires_action");
        assert_eq!(rendered["created"], "2023-11-14T22:13:20Z");
        assert_eq!(rendered["updated"], "2023-11-14T22:13:20Z");
        assert_eq!(rendered["service_tier"], "priority");
        assert_eq!(
            rendered["steps"],
            json!([
                {"type":"thought","summary":[{"type":"text","text":"Plan"}],"signature":"mc1.sealed.sig"},
                {"type":"function_call","id":"call_1","name":"lookup","arguments":{"q":"hi"}}
            ])
        );
        assert_eq!(
            rendered["usage"],
            json!({
                "total_input_tokens": 10,
                "total_output_tokens": 3,
                "total_thought_tokens": 5,
                "total_tokens": 18
            })
        );
    }
}
