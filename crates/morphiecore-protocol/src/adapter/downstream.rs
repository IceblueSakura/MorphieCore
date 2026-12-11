//! Client codec dispatch. Publication, attempt identity and entropy belong to execution.
use crate::{
    ClientProtocol, CodecError, DecodedResponse, GenerationRequestEnvelope as Request,
    ResponseMetadata,
    conversion::generation::Effect,
    failure::CarrierReason,
    fidelity::FidelityRecords,
    openai::{
        GenerationApi, GenerationCodec, TargetContract, chat::sse::ChatSseEncoder,
        obfuscation::Obfuscation, responses::sse::ResponsesSseEncoder,
    },
    semantic::{context::StreamOptions, task::generation::StreamEvent, value::ReplayOrigin},
    stream::{SseError, SseLimits},
};
use bytes::Bytes;
use serde_json::Value;
pub mod projection;

#[derive(Clone)]
pub enum ClientAdapter {
    OpenAi {
        adapter: Box<GenerationCodec>,
        contract: Box<TargetContract>,
    },
    Messages,
    Interactions,
}
impl ClientAdapter {
    pub fn openai(adapter: GenerationCodec, contract: TargetContract) -> Self {
        Self::OpenAi {
            adapter: Box::new(adapter),
            contract: Box::new(contract),
        }
    }
    pub fn protocol(&self) -> ClientProtocol {
        match self {
            Self::OpenAi { adapter, .. } => adapter.protocol.into(),
            Self::Messages => ClientProtocol::Messages,
            Self::Interactions => ClientProtocol::Interactions,
        }
    }
    pub fn as_openai(&self) -> Result<(&GenerationCodec, &TargetContract), CodecError> {
        match self {
            Self::OpenAi { adapter, contract } => Ok((adapter, contract)),
            Self::Messages | Self::Interactions => Err(CodecError::ProfileMismatch),
        }
    }
    fn omits_readable_reasoning(&self) -> bool {
        matches!(self, Self::OpenAi { adapter, .. }
            if crate::openai::lowering::readable_reasoning::selected(
                adapter.protocol, &adapter.adaptation.rules))
    }
    pub fn bind_replay_origin(&mut self, origin: &ReplayOrigin) {
        if let Self::OpenAi { adapter, contract } = self {
            adapter.adaptation.scope = Some(origin.clone());
            contract.replay_origin = Some(origin.clone());
        }
    }
    pub fn decode_client_request(&self, bytes: &[u8]) -> Result<Request, CodecError> {
        match self {
            Self::OpenAi { adapter, .. } => adapter.decode_client_request(bytes),
            Self::Messages => crate::anthropic::messages::client::decode_client_request(bytes),
            Self::Interactions => crate::google::interactions::client::decode_client_request(bytes),
        }
    }
    /// Return the encoded body and its represented history. Hidden continuation
    /// requires the separate execution-authorized managed path.
    pub fn snapshot(
        &self,
        decoded: DecodedResponse,
    ) -> Result<(DecodedResponse, Value), crate::ConversionFailure> {
        self.snapshot_with_evidence(decoded)
            .map(|(decoded, value, _)| (decoded, value))
    }
    pub fn snapshot_with_evidence(
        &self,
        decoded: DecodedResponse,
    ) -> Result<(DecodedResponse, Value, Vec<Effect>), crate::ConversionFailure> {
        let (projected, losses) = self.project_response(&decoded)?;
        let (projected, value) = self.render_projected(projected)?;
        Ok((projected, value, losses))
    }
    pub fn project_response(
        &self,
        decoded: &DecodedResponse,
    ) -> Result<(DecodedResponse, Vec<Effect>), crate::ConversionFailure> {
        let hidden = decoded
            .semantic
            .items()
            .iter()
            .any(|(_, item)| item.has_replay_attachment());
        if hidden {
            return Err(CodecError::Unsupported(CarrierReason::Replay).into());
        }
        decoded
            .fidelity
            .check_attachment_bindings(decoded.semantic.items())?;
        let mut wire = crate::replay_projection::strip(decoded, false)?;
        let native = wire.semantic.progress() != crate::semantic::task::generation::InteractionProgress::Unreported
            || wire.semantic.items().iter().any(|(_, item)|
                matches!(item, crate::semantic::task::generation::Item::ToolCall(c)
                    if !matches!(c.arguments, crate::semantic::task::generation::ToolArguments::Raw(_))));
        let messages: Vec<_> = wire
            .semantic
            .items()
            .iter()
            .filter_map(|(_, item)| match item {
                crate::semantic::task::generation::Item::Message(message) => Some(message),
                _ => None,
            })
            .collect();
        let group = native
            || messages.is_empty()
            || messages.len() > 1
            || (wire.semantic.outcome() == crate::semantic::task::generation::Outcome::Incomplete
                && messages.iter().any(|message| {
                    message.status == crate::semantic::task::generation::ItemLifecycle::Completed
                }))
            || messages.iter().any(|message| {
                message
                    .parts
                    .iter()
                    .filter(|part| {
                        !matches!(
                            part.content,
                            crate::semantic::task::generation::ContentPart::Audio(_)
                        )
                    })
                    .count()
                    > 1
            })
            || (!messages.is_empty()
                && wire.semantic.message_envelopes().is_empty()
                && wire.semantic.items().iter().any(|(_, item)| {
                    matches!(
                        item,
                        crate::semantic::task::generation::Item::ToolCall(_)
                            | crate::semantic::task::generation::Item::CustomCall(_)
                    )
                }));
        let chat_source = self.protocol() == ClientProtocol::Chat
            && !native
            && wire.semantic.message_envelopes().len() == 1
            && wire.semantic.message_envelopes()[0].role()
                == crate::semantic::task::generation::MessageEnvelopeRole::Assistant
            && messages.iter().all(|message| message.phase.is_none())
            && wire.semantic.items().iter().all(|(id, item)| {
                !matches!(
                    item,
                    crate::semantic::task::generation::Item::Message(_)
                        | crate::semantic::task::generation::Item::ToolCall(_)
                        | crate::semantic::task::generation::Item::CustomCall(_)
                ) || wire.semantic.message_envelopes()[0].members().contains(id)
            });
        let projection = projection::ClientProjection::new(self.clone(), native, false);
        let mut projection = if chat_source {
            projection.with_chat_source()
        } else {
            projection.with_grouping(group)
        };
        projection.update_fidelity(&wire.fidelity)?;
        wire.metadata = projection.metadata(&wire.metadata)?;
        projection::emit(&wire, |event| projection.project(&[event]).map(|_| ()))?;
        wire.semantic = projection.snapshot()?;
        projection.update_fidelity(&wire.fidelity)?;
        wire.fidelity = projection.fidelity().clone();
        wire.fidelity.retain_owners(wire.semantic.items());
        wire.metadata = projection.snapshot_metadata(&wire.metadata)?;
        let effects = projection.take_evidence().iter().cloned().collect();
        Ok((wire, effects))
    }
    pub fn render_projected(
        &self,
        decoded: DecodedResponse,
    ) -> Result<(DecodedResponse, Value), crate::ConversionFailure> {
        let value = match self {
            Self::Messages => crate::anthropic::messages::client::encode_client_response(
                &decoded,
                &decoded.metadata.model,
            )?,
            Self::Interactions => crate::google::interactions::client::encode_client_response(
                &decoded,
                &decoded.metadata.model,
            )?,
            Self::OpenAi { adapter, contract } => {
                let target = crate::openai::ResponseRepresentation {
                    semantic: std::borrow::Cow::Borrowed(&decoded.semantic),
                    metadata: std::borrow::Cow::Borrowed(&decoded.metadata),
                    fidelity: &decoded.fidelity,
                    profile: adapter.protocol,
                    adaptation: adapter.contract(contract).adaptation,
                    projection: vec![],
                    projection_steps: 1,
                };
                match adapter.protocol {
                    GenerationApi::Chat => crate::openai::chat::envelope::encode_response(&target)?,
                    GenerationApi::Responses => {
                        crate::openai::responses::envelope::encode_response(&target)?
                    }
                }
            }
        };
        Ok((decoded, value))
    }
    /// Protocol-shaped cache continuation, not conversation storage or target selection.
    pub fn cache_successor(&self, request: &Request, decoded: &DecodedResponse) -> Option<Request> {
        use crate::openai::cache_affinity::{MAX_PROMPT_BYTES, prefixes};
        let (adapter, contract) = self.as_openai().ok()?;
        let mut input = adapter
            .encode_request(request, &decoded.metadata.model, contract)
            .ok()?;
        prefixes(&input, adapter.protocol)?;
        let output = adapter.encode_response(decoded, contract).ok()?;
        crate::semantic::value::json_size(&output, MAX_PROMPT_BYTES).ok()?;
        let (field, items) = match adapter.protocol {
            GenerationApi::Chat => (
                "messages",
                vec![output.get("choices")?.get(0)?.get("message")?.clone()],
            ),
            GenerationApi::Responses => ("input", output.get("output")?.as_array()?.clone()),
        };
        input.get_mut(field)?.as_array_mut()?.extend(items);
        prefixes(&input, adapter.protocol)?;
        crate::semantic::value::json_size(&input, MAX_PROMPT_BYTES).ok()?;
        adapter
            .decode_request(&serde_json::to_vec(&input).ok()?)
            .ok()
    }
    pub fn stream_encoder(
        &self,
        metadata: ResponseMetadata,
        limits: SseLimits,
        options: StreamOptions,
        padding: Obfuscation,
    ) -> Result<ClientEncoder, SseError> {
        if metadata
            .context
            .reports
            .iter()
            .any(|r| r.settings.as_ref().is_some_and(|s| !s.safety.is_empty()))
        {
            return Err(CodecError::Unsupported(CarrierReason::Safety).into());
        }
        let encoder =
            match self {
                Self::Messages => {
                    let encoder = crate::anthropic::messages::client::sse::ClientEventEncoder::new(
                        metadata.required_id()?,
                        &metadata.model,
                    )
                    .with_limits(limits)?;
                    let mut client = ClientEncoder::Messages(encoder);
                    client.update_metadata(metadata)?;
                    return Ok(client);
                }
                Self::Interactions => {
                    let secs = metadata.created.as_ref().and_then(|n| n.as_u64()).ok_or(
                        SseError::from(CodecError::Invalid(crate::failure::ShapeReason::Metadata)),
                    )?;
                    let encoder = crate::google::interactions::client::ClientEventEncoder::new(
                        metadata.required_id()?,
                        &metadata.model,
                        secs,
                    )
                    .with_limits(limits)?;
                    let mut client = ClientEncoder::Interactions(encoder);
                    client.update_metadata(metadata)?;
                    return Ok(client);
                }
                Self::OpenAi { adapter, contract } => match adapter.protocol {
                    GenerationApi::Chat => ClientEncoder::Chat(ChatSseEncoder::new(
                        metadata,
                        adapter.contract(contract),
                        limits,
                        options,
                        padding,
                    )?),
                    GenerationApi::Responses => ClientEncoder::Responses(ResponsesSseEncoder::new(
                        metadata,
                        adapter.contract(contract),
                        limits,
                        padding,
                    )?),
                },
            };
        Ok(encoder)
    }
    /// Encode an error against the handed-off prefix, independent of the
    /// semantic encoder and any batch it could not finish.
    pub fn failure_frame(
        &self,
        error: &Value,
        limits: SseLimits,
        handed_off_events: usize,
        handed_off_bytes: usize,
        notice: Option<&crate::diagnostics::AdaptationNotice>,
    ) -> Result<Bytes, SseError> {
        if handed_off_events >= limits.max_events {
            return Err(SseError::Limit);
        }
        let max = limits
            .max_event_bytes
            .min(limits.max_wire_bytes.saturating_sub(handed_off_bytes));
        if self.protocol() == ClientProtocol::Responses {
            return crate::openai::responses::sse::error_frame(
                error,
                handed_off_events,
                max,
                notice,
            );
        }
        let mut value = error.clone();
        let prefix = match self.protocol() {
            ClientProtocol::Messages => {
                if value.get("type").and_then(Value::as_str) != Some("error") {
                    return Err(CodecError::invalid().into());
                }
                "event: error\ndata: "
            }
            ClientProtocol::Interactions => {
                let inner = value
                    .get("error")
                    .filter(|v| v.is_object())
                    .cloned()
                    .ok_or(SseError::from(CodecError::invalid()))?;
                value = serde_json::json!({"event_type":"error","error":inner});
                "event: error\ndata: "
            }
            _ => "data: ",
        };
        if let Some(notice) = notice {
            notice.attach(&mut value, max.saturating_sub(prefix.len() + 2), false);
        }
        crate::semantic::value::json_size(&value, max.saturating_sub(prefix.len() + 2))
            .map_err(|_| SseError::Limit)?;
        Ok(Bytes::from(format!("{prefix}{value}\n\n")))
    }
}

/// Client carriers have no safety assessment slot. Assessment-only reports are
/// omitted under a named rule; blocking reports remain protected and reject.
pub const SAFETY_ASSESSMENT_RULE: &str = "generation.omit-safety-assessment.v1";
fn safety_assessment_loss() -> Effect {
    Effect::Field {
        rule: crate::conversion::generation::RuleId::new(SAFETY_ASSESSMENT_RULE),
        field: crate::conversion::generation::Field::SafetyReports,
        boundary: crate::conversion::generation::ConversionBoundary::EventProject,
        change: crate::conversion::generation::Change::Omit,
        owner: crate::conversion::generation::Owner::Root,
    }
}

pub enum ClientEncoder {
    Responses(ResponsesSseEncoder),
    Chat(ChatSseEncoder),
    Messages(crate::anthropic::messages::client::sse::ClientEventEncoder),
    Interactions(crate::google::interactions::client::ClientEventEncoder),
}
impl ClientEncoder {
    pub fn set_notice(&mut self, notice: crate::diagnostics::AdaptationNotice) {
        match self {
            Self::Chat(e) => e.set_notice(notice),
            Self::Responses(e) => e.set_notice(notice),
            Self::Messages(e) => e.set_notice(notice),
            Self::Interactions(e) => e.set_notice(notice),
        }
    }

    pub fn update_metadata(&mut self, metadata: ResponseMetadata) -> Result<(), SseError> {
        match self {
            Self::Chat(e) => e.update_metadata(metadata),
            Self::Responses(e) => e.update_metadata(metadata),
            Self::Messages(e) => {
                if let Err(error) = crate::anthropic::messages::client::validate_metadata(&metadata)
                {
                    e.reject();
                    return Err(error.into());
                }
                e.update_service_class(*metadata.context.service_class())?;
                e.update_delivery(metadata.delivery.as_deref());
                Ok(())
            }
            Self::Interactions(e) => {
                if let Err(error) =
                    crate::google::interactions::client::validate_metadata(&metadata)
                {
                    e.reject();
                    return Err(error.into());
                }
                e.update_service_class(*metadata.context.service_class())?;
                e.update_delivery(metadata.delivery.as_deref());
                Ok(())
            }
        }
    }
    pub fn encode(
        &mut self,
        event: &StreamEvent,
        fidelity: &FidelityRecords,
    ) -> Result<Vec<Bytes>, SseError> {
        match self {
            Self::Chat(e) => e.encode(event, fidelity),
            Self::Responses(e) => e.encode(event, fidelity),
            Self::Messages(e) => Ok(e.encode(event)?),
            Self::Interactions(e) => e.encode(event),
        }
    }
    pub fn finish(&self) -> Result<(), SseError> {
        match self {
            Self::Chat(e) => e.finish(),
            Self::Responses(e) => e.finish(),
            Self::Messages(e) => Ok(e.finish()?),
            Self::Interactions(e) => e.finish(),
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn effects(&self) -> Vec<Effect> {
        match self {
            Self::Chat(e) => e.projection().to_vec(),
            Self::Responses(e) => e.projection().to_vec(),
            Self::Messages(e) => e.losses().to_vec(),
            Self::Interactions(e) => e.losses().to_vec(),
        }
    }
    pub fn take_evidence(&mut self) -> crate::conversion::generation::EvidenceDelta {
        match self {
            Self::Chat(e) => e.take_evidence(),
            Self::Responses(e) => e.take_evidence(),
            Self::Messages(e) => e.take_evidence(),
            Self::Interactions(e) => e.take_evidence(),
        }
    }
}
