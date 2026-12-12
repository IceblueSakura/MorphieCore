//! One client delivery projection. Renderers and retained history consume its events.
use super::*;
use crate::conversion::generation::{Change, ConversionBoundary, Field, Owner};
use crate::lowering::disposition::{DeliveryDispositions, DeliveryFact, Disposition, Rule};
use crate::semantic::task::generation::*;
use crate::semantic::value::Presence;
use std::collections::{BTreeMap, BTreeSet};

mod snapshot;
pub use snapshot::emit;

impl ClientAdapter {
    pub fn delivery_dispositions(&self, streaming: bool) -> DeliveryDispositions {
        use DeliveryFact::*;
        use Disposition::*;
        let protocol = self.protocol();
        DeliveryDispositions::from_facts(|fact| match (protocol, fact) {
            // A model-authored refusal is not a classifier stop.
            (ClientProtocol::Messages, Refusal) => Approximate(Rule::MESSAGES_REFUSAL_AS_TEXT),
            (ClientProtocol::Messages, CallIdentity) => {
                Approximate(Rule::MESSAGES_PROJECT_CALL_IDS)
            }
            (ClientProtocol::Chat, OpeningService) => Omit(Rule::OMIT_CHAT_OPENING_SERVICE),
            (ClientProtocol::Chat, Reasoning) if self.omits_readable_reasoning() => {
                Omit(Rule::OMIT_CHAT_READABLE_REASONING)
            }
            (
                ClientProtocol::Chat | ClientProtocol::Messages | ClientProtocol::Interactions,
                Phase,
            ) => Omit(Rule::OMIT_DELIVERY_MESSAGE_PHASE),
            (ClientProtocol::Messages, ExecutionHints) => Omit(Rule::OMIT_MESSAGES_EXECUTION_HINTS),
            (ClientProtocol::Interactions, ExecutionHints) => {
                Omit(Rule::OMIT_INTERACTIONS_EXECUTION_HINTS)
            }
            (ClientProtocol::Chat, ExecutionHints) if streaming => {
                Omit(Rule::OMIT_CHAT_STREAM_EXECUTION_HINTS)
            }
            (ClientProtocol::Chat, ExecutionHints) => {
                Omit(Rule::OMIT_CHAT_UNSUPPORTED_EXECUTION_HINTS)
            }
            (ClientProtocol::Messages, Settings) => Omit(Rule::OMIT_MESSAGES_INCIDENTAL_SETTINGS),
            (ClientProtocol::Interactions, Settings) => {
                Omit(Rule::OMIT_INTERACTIONS_INCIDENTAL_SETTINGS)
            }
            (ClientProtocol::Chat, Settings) => Omit(Rule::OMIT_CHAT_DELIVERED_SETTINGS),
            (ClientProtocol::Messages, Fingerprint) => Omit(Rule::OMIT_MESSAGES_SYSTEM_FINGERPRINT),
            (ClientProtocol::Interactions, Fingerprint) => {
                Omit(Rule::OMIT_INTERACTIONS_SYSTEM_FINGERPRINT)
            }
            (ClientProtocol::Responses, Fingerprint) => {
                Omit(Rule::OMIT_RESPONSES_SYSTEM_FINGERPRINT)
            }
            (ClientProtocol::Chat, Annotations) if streaming => {
                Omit(Rule::OMIT_CHAT_STREAM_ANNOTATIONS)
            }
            (ClientProtocol::Messages, Annotations) => Omit(Rule::OMIT_MESSAGES_ANNOTATIONS),
            (ClientProtocol::Interactions, Annotations) => {
                Omit(Rule::OMIT_INTERACTIONS_ANNOTATIONS)
            }
            (ClientProtocol::Messages, Probabilities) => Omit(Rule::OMIT_MESSAGES_PROBABILITIES),
            (ClientProtocol::Interactions, Probabilities) => {
                Omit(Rule::OMIT_INTERACTIONS_PROBABILITIES)
            }
            (ClientProtocol::Messages, TerminalExplanation) => {
                Omit(Rule::OMIT_MESSAGES_TERMINAL_EXPLANATION)
            }
            (ClientProtocol::Interactions, TerminalExplanation) => {
                Omit(Rule::OMIT_INTERACTIONS_TERMINAL_EXPLANATION)
            }
            (ClientProtocol::Interactions, Refusal) => {
                Approximate(Rule::INTERACTIONS_REFUSAL_AS_TEXT)
            }
            _ => Native,
        })
    }
}

fn stream_event_item(event: &StreamEvent) -> Option<ItemId> {
    match event {
        StreamEvent::ItemStarted { item, .. }
        | StreamEvent::ToolResultOutput { item, .. }
        | StreamEvent::ToolBatchSnapshot { item, .. }
        | StreamEvent::PartStarted { item, .. }
        | StreamEvent::Delta { item, .. }
        | StreamEvent::AudioDelta { item, .. }
        | StreamEvent::LogprobsSnapshot { item, .. }
        | StreamEvent::AnnotationAdded { item, .. }
        | StreamEvent::TextMetadata { item, .. }
        | StreamEvent::ValueFinished { item, .. }
        | StreamEvent::PartReplay { item, .. }
        | StreamEvent::PartFinished { item, .. }
        | StreamEvent::PartInterrupted { item, .. }
        | StreamEvent::CompactionProgress { item }
        | StreamEvent::ItemFinished { item, .. } => Some(*item),
        _ => None,
    }
}

struct WrappedCustomCall {
    call_id: crate::semantic::value::Text,
    name: crate::semantic::value::Text,
    context: CallContext,
    part: Option<PartId>,
    buffer: String,
}

pub struct ClientProjection {
    client: ClientAdapter,
    dispositions: DeliveryDispositions,
    streaming: bool,
    native: bool,
    state: Option<StreamState>,
    grouping: Option<crate::openai::lowering::native_response::EventProjection>,
    omitted: BTreeSet<ItemId>,
    calls: BTreeMap<ItemId, bool>,
    losses: Vec<Effect>,
    messages: Option<crate::anthropic::messages::client::Schedule>,
    interactions: Option<crate::google::interactions::client::Schedule>,
    progress: Option<InteractionProgress>,
    limits: crate::stream::SseLimits,
    without_stops: bool,
    ambiguous_stops: bool,
    metadata: Option<ResponseMetadata>,
    fidelity: FidelityRecords,
    source_lifecycles: BTreeMap<ItemId, ItemLifecycle>,
    text_sources: BTreeSet<ItemId>,
    plain_text_source: bool,
    tool_delivery: crate::tool_projection::ToolDeliveryMap,
    wrapped_custom_calls: BTreeMap<ItemId, WrappedCustomCall>,
}
impl ClientProjection {
    pub fn new(client: ClientAdapter, native: bool, streaming: bool) -> Self {
        let grouping = match client.protocol() {
            ClientProtocol::Chat => Some(if native {
                crate::openai::lowering::native_response::EventProjection::new(GenerationApi::Chat)
            } else {
                crate::openai::lowering::native_response::EventProjection::for_phase()
            }),
            ClientProtocol::Responses if native => Some(
                crate::openai::lowering::native_response::EventProjection::new(
                    GenerationApi::Responses,
                ),
            ),
            _ => None,
        };
        let messages = (client.protocol() == ClientProtocol::Messages).then(Default::default);
        let interactions =
            (client.protocol() == ClientProtocol::Interactions).then(Default::default);
        Self {
            dispositions: client.delivery_dispositions(streaming),
            client,
            streaming,
            native,
            state: Some(StreamState::new()),
            grouping,
            messages,
            interactions,
            progress: None,
            limits: Default::default(),
            without_stops: false,
            ambiguous_stops: false,
            metadata: None,
            fidelity: Default::default(),
            source_lifecycles: BTreeMap::new(),
            text_sources: BTreeSet::new(),
            plain_text_source: true,
            tool_delivery: Default::default(),
            wrapped_custom_calls: BTreeMap::new(),
            omitted: BTreeSet::new(),
            calls: BTreeMap::new(),
            losses: vec![],
        }
    }
    pub fn with_tool_delivery(
        mut self,
        tool_delivery: crate::tool_projection::ToolDeliveryMap,
    ) -> Self {
        self.tool_delivery = tool_delivery;
        self
    }
    pub fn with_limits(mut self, limits: crate::stream::SseLimits) -> Self {
        self.limits = limits;
        self
    }
    pub fn with_grouping(mut self, group: bool) -> Self {
        if !group {
            self.grouping = None;
        }
        self
    }
    pub fn with_chat_source(mut self) -> Self {
        self.grouping = (self.client.protocol() == ClientProtocol::Chat)
            .then(crate::openai::lowering::native_response::EventProjection::for_chat_source);
        self
    }
    pub fn update_fidelity(&mut self, source: &FidelityRecords) -> Result<(), CodecError> {
        self.fidelity.copy_response_records(source);
        if let Some(state) = &self.state {
            self.fidelity.merge_item_reports(source, state)?;
            for item in state.items() {
                if let Some(id) = source.response_item_id(item.id)
                    && (self.client.protocol() != ClientProtocol::Responses
                        || self.fidelity.response_item_id(item.id).is_none())
                {
                    self.fidelity.record_response_item_id(item.id, id)?;
                }
            }
        }
        Ok(())
    }
    pub fn fidelity(&self) -> &FidelityRecords {
        &self.fidelity
    }
    pub fn with_messages_terminal(mut self, without_stops: bool, ambiguous_stops: bool) -> Self {
        self.without_stops = without_stops;
        self.ambiguous_stops = ambiguous_stops;
        self
    }
    fn loss(&mut self, rule: Rule, owner: Owner) {
        self.reported_loss(rule.effect(ConversionBoundary::EventProject).at(owner));
    }
    pub fn take_evidence(&mut self) -> crate::conversion::generation::EvidenceDelta {
        std::mem::take(&mut self.losses).into_iter().collect()
    }
    pub fn started(&self) -> bool {
        self.state.as_ref().is_some_and(StreamState::started)
    }
    pub fn finished(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.terminal().is_some())
    }
    pub fn snapshot(&self) -> Result<GenerationResponse, CodecError> {
        Ok(materialize(
            self.state.as_ref().ok_or(CodecError::invalid())?,
        )?)
    }
    fn reported_loss(&mut self, effect: Effect) {
        if !self.losses.contains(&effect) {
            self.losses.push(effect);
        }
    }
    pub fn metadata(&mut self, source: &ResponseMetadata) -> Result<ResponseMetadata, CodecError> {
        source.validate()?;
        crate::reports::relation(&source.context.reports, true)?;
        if source.context.reports.iter().any(|report| {
            report
                .settings
                .as_ref()
                .is_some_and(|settings| !settings.safety.is_empty())
        }) {
            return Err(CodecError::Unsupported(CarrierReason::Safety));
        }
        let mut metadata = source.clone();
        if let Disposition::Omit(rule) = self.dispositions.get(DeliveryFact::Settings) {
            if metadata
                .context
                .reports
                .iter()
                .any(|report| report.settings.is_some())
                || metadata.context.instruction_messages.is_some()
            {
                self.loss(rule, Owner::Root);
            }
            for report in metadata.context.reports.iter_mut() {
                report.settings = None;
            }
            metadata.context.instruction_messages = None;
            metadata.instruction_fidelity = Default::default();
        }
        if let Disposition::Omit(rule) = self.dispositions.get(DeliveryFact::Fingerprint) {
            if metadata.context.system_fingerprint.as_ref().is_some() {
                self.loss(rule, Owner::Root);
            }
            metadata.context.system_fingerprint = None;
        }
        if let Disposition::Omit(rule) = self.dispositions.get(DeliveryFact::ExecutionHints) {
            let mut meaningful = metadata.context.execution.clone();
            let keep_metadata = self.client.protocol() == ClientProtocol::Chat && !self.streaming;
            if keep_metadata || meaningful.metadata == Presence::Null {
                meaningful.metadata = Presence::Absent;
            }
            if meaningful != Default::default() {
                self.loss(rule, Owner::Root);
            }
            let association = metadata.context.execution.metadata.clone();
            metadata.context.execution = Default::default();
            if keep_metadata {
                metadata.context.execution.metadata = association;
            }
        }
        if self.client.protocol() == ClientProtocol::Chat
            && let crate::semantic::context::ResponseReports::Lifecycle { opening, terminal } =
                &metadata.context.reports
        {
            let service_class = terminal.as_ref().and_then(|report| report.service_class);
            if opening
                .as_ref()
                .is_some_and(|report| report.service_class.is_some())
                && let Disposition::Omit(rule) = self.dispositions.get(DeliveryFact::OpeningService)
            {
                self.loss(rule, Owner::Root);
            }
            metadata.context.reports = crate::semantic::context::ResponseReports::Single(Box::new(
                crate::semantic::context::ResponseReport {
                    settings: None,
                    service_class,
                },
            ));
        }
        match &self.client {
            ClientAdapter::Messages => {
                for loss in crate::anthropic::messages::client::metadata_losses(&metadata) {
                    if !self.losses.contains(&loss) {
                        self.losses.push(loss);
                    }
                }
                crate::anthropic::messages::client::project_metadata(&mut metadata)?;
            }
            ClientAdapter::Interactions => {
                for loss in crate::google::interactions::client::metadata_losses(&metadata) {
                    if !self.losses.contains(&loss) {
                        self.losses.push(loss);
                    }
                }
                crate::google::interactions::client::project_metadata(&mut metadata)?;
            }
            ClientAdapter::OpenAi { adapter, .. } => {
                let profile = adapter.protocol;
                if profile == GenerationApi::Responses
                    && let Some(rule) =
                        crate::openai::lowering::projection::request_metadata_echo(&metadata)
                {
                    self.losses
                        .push(rule.effect(ConversionBoundary::EventProject));
                }
                if let Some(rule) =
                    crate::openai::lowering::projection::reported_settings(&mut metadata, profile)
                        .map_err(|cause| CodecError::Representation {
                        boundary: ConversionBoundary::EventProject,
                        cause,
                    })?
                {
                    self.reported_loss(rule.effect(ConversionBoundary::EventProject));
                }
                if let Some(rule) = crate::openai::lowering::projection::reported_service_class(
                    &mut metadata,
                    profile,
                ) {
                    self.reported_loss(rule.effect(ConversionBoundary::EventProject));
                }
            }
        }
        self.metadata = Some(metadata.clone());
        Ok(metadata)
    }
    pub fn snapshot_metadata(
        &mut self,
        source: &ResponseMetadata,
    ) -> Result<ResponseMetadata, CodecError> {
        let mut metadata = self.metadata(source)?;
        if self.client.protocol() == ClientProtocol::Responses
            && crate::reports::terminal_view(&mut metadata.context.reports)?
        {
            self.reported_loss(
                crate::lowering::disposition::Rule::OMIT_OPENING_REPORT
                    .effect(ConversionBoundary::ResponseProject),
            );
        }
        Ok(metadata)
    }
    pub fn project(&mut self, events: &[StreamEvent]) -> Result<Vec<StreamEvent>, CodecError> {
        let result = (|| {
            let mut selected = vec![];
            for event in events {
                if self.client.protocol() == ClientProtocol::Chat
                    && matches!(
                        event,
                        StreamEvent::ItemStarted {
                            kind: ItemKind::Program { .. }
                                | ItemKind::ProgramOutput { .. }
                                | ItemKind::ToolResult(_)
                                | ItemKind::CustomResult(_),
                            ..
                        }
                    )
                {
                    return Err(CodecError::Representation {
                        boundary: ConversionBoundary::EventProject,
                        cause: crate::openai::lowering::RepresentationError::Tools,
                    });
                }
                if let StreamEvent::ItemStarted {
                    kind: ItemKind::Compaction,
                    replay: Some(replay),
                    ..
                } = event
                    && replay.value.replay_token().is_none()
                {
                    return Err(CodecError::Representation {
                        boundary: ConversionBoundary::EventProject,
                        cause: crate::openai::lowering::RepresentationError::ReplayPhase,
                    });
                }
                if let StreamEvent::ItemStarted {
                    item,
                    kind: ItemKind::Reasoning,
                    ..
                } = event
                    && let Disposition::Omit(rule) = self.dispositions.get(DeliveryFact::Reasoning)
                {
                    if self.omitted.len() >= MAX_ITEMS {
                        return Err(CodecError::Limit);
                    }
                    self.omitted.insert(*item);
                    self.loss(rule, Owner::item(*item));
                    continue;
                }
                if crate::openai::lowering::readable_reasoning::owner(event)
                    .is_some_and(|id| self.omitted.contains(&id))
                {
                    continue;
                }
                let mut event = event.clone();
                if let StreamEvent::ItemStarted {
                    item,
                    kind:
                        ItemKind::ToolCall {
                            call_id,
                            name,
                            context,
                            ..
                        },
                    ..
                } = &event
                    && let Some(orig) = self.tool_delivery.entries.get(name.as_str())
                    && orig.wrapped_custom
                {
                    if (self.client.protocol() == ClientProtocol::Chat && self.streaming)
                        || matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        )
                    {
                        return Err(CodecError::Unsupported(CarrierReason::Tools));
                    }
                    if self.wrapped_custom_calls.len() >= MAX_ITEMS {
                        return Err(CodecError::Limit);
                    }
                    let mut restored_context = context.clone();
                    restored_context.namespace = orig.namespace.clone();
                    self.wrapped_custom_calls.insert(
                        *item,
                        WrappedCustomCall {
                            call_id: call_id.clone(),
                            name: orig.name.clone(),
                            context: restored_context,
                            part: None,
                            buffer: String::new(),
                        },
                    );
                    continue;
                }
                match &event {
                    StreamEvent::PartStarted { item, part, kind }
                        if self.wrapped_custom_calls.contains_key(item) =>
                    {
                        let entry = self
                            .wrapped_custom_calls
                            .get_mut(item)
                            .ok_or(CodecError::invalid())?;
                        if !matches!(kind, PartKind::Arguments | PartKind::StructuredArguments)
                            || entry.part.is_some()
                        {
                            return Err(CodecError::invalid());
                        }
                        entry.part = Some(*part);
                        continue;
                    }
                    StreamEvent::Delta {
                        item,
                        part,
                        fragment,
                        ..
                    } if self.wrapped_custom_calls.contains_key(item) => {
                        let entry = self
                            .wrapped_custom_calls
                            .get_mut(item)
                            .ok_or(CodecError::invalid())?;
                        if entry.part != Some(*part) {
                            return Err(CodecError::invalid());
                        }
                        if entry
                            .buffer
                            .len()
                            .checked_add(fragment.len())
                            .is_none_or(|n| n > MAX_TEXT_BYTES)
                        {
                            return Err(CodecError::Limit);
                        }
                        entry.buffer.push_str(fragment);
                        continue;
                    }
                    StreamEvent::ValueFinished { item, part }
                    | StreamEvent::PartFinished { item, part }
                        if self.wrapped_custom_calls.contains_key(item) =>
                    {
                        let entry = self
                            .wrapped_custom_calls
                            .get(item)
                            .ok_or(CodecError::invalid())?;
                        if entry.part != Some(*part) {
                            return Err(CodecError::invalid());
                        }
                        continue;
                    }
                    StreamEvent::PartInterrupted { item, .. }
                        if self.wrapped_custom_calls.contains_key(item) =>
                    {
                        self.wrapped_custom_calls.remove(item);
                        return Err(CodecError::invalid());
                    }
                    StreamEvent::ItemFinished { item, status, .. }
                        if self.wrapped_custom_calls.contains_key(item) =>
                    {
                        let entry = self
                            .wrapped_custom_calls
                            .remove(item)
                            .ok_or(CodecError::invalid())?;
                        if *status != ItemLifecycle::Completed {
                            return Err(CodecError::invalid());
                        }
                        let decoded = crate::json::decode(entry.buffer.as_bytes())?;
                        let serde_json::Value::Object(mut map) = decoded else {
                            return Err(CodecError::invalid());
                        };
                        if map.len() != 1 {
                            return Err(CodecError::invalid());
                        }
                        let Some(serde_json::Value::String(input_str)) = map.remove("input") else {
                            return Err(CodecError::invalid());
                        };
                        if input_str.len() > MAX_TEXT_BYTES {
                            return Err(CodecError::Limit);
                        }
                        let part = entry.part.unwrap_or_else(|| {
                            PartId::scoped(
                                item.scope(),
                                item.get().checked_mul(MAX_ITEMS as u64 + 1).unwrap_or(0),
                            )
                        });
                        selected.push(StreamEvent::ItemStarted {
                            item: *item,
                            kind: ItemKind::CustomCall {
                                call_id: entry.call_id,
                                name: entry.name,
                                context: entry.context,
                            },
                            replay: None,
                        });
                        selected.push(StreamEvent::PartStarted {
                            item: *item,
                            part,
                            kind: PartKind::CustomInput,
                        });
                        selected.push(StreamEvent::Delta {
                            item: *item,
                            part,
                            fragment: input_str,
                            logprobs: vec![],
                        });
                        selected.push(StreamEvent::ValueFinished { item: *item, part });
                        selected.push(StreamEvent::PartFinished { item: *item, part });
                        selected.push(StreamEvent::ItemFinished {
                            item: *item,
                            status: ItemLifecycle::Completed,
                            replay: None,
                        });
                        continue;
                    }
                    StreamEvent::Terminal { .. } if !self.wrapped_custom_calls.is_empty() => {
                        return Err(CodecError::invalid());
                    }
                    other
                        if stream_event_item(other)
                            .is_some_and(|item| self.wrapped_custom_calls.contains_key(&item)) =>
                    {
                        return Err(CodecError::invalid());
                    }
                    _ => {}
                }
                if let StreamEvent::ItemStarted {
                    kind:
                        ItemKind::ToolCall { name, context, .. }
                        | ItemKind::CustomCall { name, context, .. },
                    ..
                } = &mut event
                    && let Some(orig) = self.tool_delivery.entries.get(name.as_str())
                    && !orig.wrapped_custom
                {
                    *name = orig.name.clone();
                    context.namespace = orig.namespace.clone();
                }
                match &mut event {
                    StreamEvent::ItemStarted {
                        item,
                        kind: ItemKind::Message { phase },
                        ..
                    } => {
                        if phase.is_some()
                            && let Disposition::Omit(rule) =
                                self.dispositions.get(DeliveryFact::Phase)
                        {
                            *phase = None;
                            self.losses.push(
                                rule.effect(ConversionBoundary::EventProject)
                                    .at(Owner::item(*item)),
                            );
                        }
                    }
                    StreamEvent::ItemStarted {
                        item,
                        kind:
                            ItemKind::ToolCall {
                                format, call_id, ..
                            },
                        ..
                    } => {
                        self.calls.insert(*item, false);
                        if matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) {
                            *format = ArgumentFormat::Json;
                        }
                        // Upstream call IDs outside the client's grammar reach
                        // it as the digest its next request sends back.
                        if let Disposition::Approximate(rule) =
                            self.dispositions.get(DeliveryFact::CallIdentity)
                            && let Some(projected) =
                                crate::anthropic::messages::project_call_id(call_id.as_str())
                        {
                            *call_id = crate::semantic::value::Text::new(
                                &projected,
                                "call id",
                                projected.len(),
                            )
                            .map_err(|_| CodecError::invalid())?;
                            self.loss(rule, Owner::item(*item));
                        }
                    }
                    StreamEvent::PartStarted { item, kind, .. }
                        if self.client.protocol() == ClientProtocol::Interactions
                            && *kind == PartKind::ReasoningText =>
                    {
                        *kind = PartKind::Summary;
                        self.loss(
                            Rule::INTERACTIONS_REASONING_TEXT_AS_SUMMARY,
                            Owner::item(*item),
                        );
                    }
                    StreamEvent::PartStarted { kind, .. }
                        if matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) && *kind == PartKind::Arguments =>
                    {
                        *kind = PartKind::StructuredArguments;
                    }
                    StreamEvent::ValueFinished { item, part }
                        if matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) && self.calls.get(item) == Some(&false) =>
                    {
                        selected.push(StreamEvent::Delta {
                            item: *item,
                            part: *part,
                            fragment: "{}".into(),
                            logprobs: vec![],
                        });
                    }
                    StreamEvent::Delta {
                        item,
                        fragment,
                        logprobs,
                        ..
                    } => {
                        if let Some(nonempty) = self.calls.get_mut(item) {
                            *nonempty |= !fragment.is_empty();
                        }
                        if !logprobs.is_empty()
                            && let Disposition::Omit(rule) =
                                self.dispositions.get(DeliveryFact::Probabilities)
                        {
                            logprobs.clear();
                            self.loss(rule, Owner::item(*item));
                        }
                    }
                    StreamEvent::PartStarted { kind, .. } if *kind == PartKind::Refusal => {
                        if let Disposition::Approximate(rule) =
                            self.dispositions.get(DeliveryFact::Refusal)
                        {
                            *kind = PartKind::Text;
                            self.loss(rule, Owner::Root);
                        }
                    }
                    StreamEvent::AnnotationAdded { item, .. } => {
                        if let Disposition::Omit(rule) =
                            self.dispositions.get(DeliveryFact::Annotations)
                        {
                            self.loss(rule, Owner::item(*item));
                            continue;
                        }
                    }
                    StreamEvent::TextMetadata {
                        item,
                        annotations,
                        logprobs,
                        ..
                    } => {
                        if !annotations.is_empty()
                            && let Disposition::Omit(rule) =
                                self.dispositions.get(DeliveryFact::Annotations)
                        {
                            annotations.clear();
                            self.loss(rule, Owner::item(*item));
                        }
                        if let Disposition::Omit(rule) =
                            self.dispositions.get(DeliveryFact::Probabilities)
                        {
                            if logprobs.as_ref().is_some_and(|v| !v.is_empty()) {
                                self.loss(rule, Owner::item(*item));
                            }
                            *logprobs = None;
                        }
                        if matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) {
                            continue;
                        }
                    }
                    StreamEvent::LogprobsSnapshot { item, logprobs, .. } => {
                        if let Disposition::Omit(rule) =
                            self.dispositions.get(DeliveryFact::Probabilities)
                        {
                            if !logprobs.is_empty() {
                                self.loss(rule, Owner::item(*item));
                            }
                            continue;
                        }
                    }
                    StreamEvent::SafetyReport(report) if report.is_assessment_only() => {
                        self.losses.push(super::safety_assessment_loss());
                        continue;
                    }
                    StreamEvent::SafetyReport(_) => {
                        return Err(CodecError::Unsupported(CarrierReason::Safety));
                    }
                    StreamEvent::MessageEnvelope(_)
                        if matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) =>
                    {
                        continue;
                    }
                    StreamEvent::Progress(progress) => {
                        if self.client.protocol() == ClientProtocol::Messages {
                            self.progress = Some(*progress);
                        } else if !matches!(
                            progress,
                            InteractionProgress::Unreported
                                | InteractionProgress::TurnFinished
                                | InteractionProgress::AwaitingToolResults
                        ) {
                            return Err(CodecError::Unsupported(CarrierReason::Terminal));
                        }
                        continue;
                    }
                    StreamEvent::UsageReport(report)
                        if self.client.protocol() == ClientProtocol::Interactions =>
                    {
                        report.validate()?;
                        if !report.details.cache_writes.is_empty() {
                            report.details.cache_writes.clear();
                            self.loss(Rule::OMIT_INTERACTIONS_CACHE_WRITES, Owner::Root);
                        }
                    }
                    StreamEvent::UsageReport(report)
                        if !matches!(
                            self.client.protocol(),
                            ClientProtocol::Messages | ClientProtocol::Interactions
                        ) =>
                    {
                        report.validate()?;
                        if report.has_unrepresented_details() {
                            self.reported_loss(crate::usage::report_loss(
                                crate::conversion::generation::ConversionBoundary::EventProject,
                            ));
                        }
                        if report.scope != UsageScope::Operation
                            || report.stage != UsageStage::Final
                        {
                            continue;
                        }
                        let Some(usage) = report.scalar_summary() else {
                            continue;
                        };
                        event = StreamEvent::Usage(usage);
                    }
                    StreamEvent::Terminal { details, .. } => {
                        if self.client.protocol() == ClientProtocol::Responses
                            && matches!(&details.incomplete, Some(IncompleteReason::Other(reason)) if !matches!(reason.as_str(), "max_messages" | "steered"))
                        {
                            details.incomplete = Some(IncompleteReason::Unspecified);
                            self.loss(
                                Rule::OMIT_RESPONSES_UNREPRESENTED_INCOMPLETE_REASON,
                                Owner::Root,
                            );
                        }
                        if let ClientAdapter::OpenAi { adapter, .. } = &self.client {
                            self.losses.extend(
                                crate::openai::terminal::terminal_losses(
                                    details,
                                    adapter.protocol,
                                )?
                                .into_iter()
                                .map(|rule| rule.effect(ConversionBoundary::EventProject)),
                            );
                            details.refusal = None;
                            details.explanation = None;
                        }
                        if details.explanation.as_ref().is_some()
                            && let Disposition::Omit(rule) =
                                self.dispositions.get(DeliveryFact::TerminalExplanation)
                        {
                            details.explanation = None;
                            self.loss(rule, Owner::Root);
                        }
                    }
                    _ => {}
                }
                if self.client.protocol() == ClientProtocol::Messages {
                    let report = match &event {
                        StreamEvent::Usage(usage) => Some(UsageReport::operation(*usage)),
                        StreamEvent::UsageReport(report) => Some(report.clone()),
                        _ => None,
                    };
                    if let Some(report) = report {
                        let scalar_source = match &event {
                            StreamEvent::Usage(usage) => Some(*usage),
                            _ => None,
                        };
                        let selected =
                            match crate::anthropic::messages::accounting::project(&report) {
                                Ok(selected) => selected,
                                // The request-derived completed view is available only at EOF.
                                Err(CodecError::Unsupported(_)) => None,
                                Err(error) => return Err(error),
                            };
                        self.losses
                            .extend(crate::anthropic::messages::client::report_losses(
                                &report,
                                selected.as_ref(),
                                crate::conversion::generation::ConversionBoundary::EventProject,
                            ));
                        if scalar_source.is_some()
                            && scalar_source
                                != selected.as_ref().and_then(UsageReport::scalar_summary)
                        {
                            let effect = crate::anthropic::messages::client::usage_loss()
                                .with_boundary(ConversionBoundary::EventProject);
                            if !self.losses.contains(&effect) {
                                self.losses.push(effect);
                            }
                        }
                        let Some(selected) = selected else { continue };
                        event = StreamEvent::UsageReport(selected);
                    }
                }
                if let StreamEvent::Usage(usage) = &mut event
                    && let ClientAdapter::OpenAi { adapter, .. } = &self.client
                {
                    let profile = adapter.protocol;
                    let rules = adapter.adaptation.rules.clone();
                    let selected = crate::openai::lowering::native_response::client_usage(*usage)?;
                    self.losses
                        .extend(crate::openai::lowering::native_response::usage_loss(
                            Some(*usage),
                            selected,
                            crate::conversion::generation::ConversionBoundary::EventProject,
                        ));
                    let Some(selected) = selected else { continue };
                    *usage = selected;
                    if profile == GenerationApi::Responses {
                        let (value, losses) =
                            crate::openai::lowering::projection::responses_usage(*usage, &rules)
                                .map_err(|cause| CodecError::Representation {
                                    boundary: ConversionBoundary::EventProject,
                                    cause,
                                })?;
                        *usage = value;
                        self.losses.extend(
                            losses
                                .into_iter()
                                .map(|r| r.effect(ConversionBoundary::EventProject)),
                        );
                    }
                }
                if self.client.protocol() == ClientProtocol::Chat
                    && self
                        .grouping
                        .as_ref()
                        .is_some_and(|grouping| grouping.is_responses_to_chat())
                {
                    match &event {
                        StreamEvent::ItemStarted { item, kind, .. } => {
                            if matches!(kind, ItemKind::Message { .. } | ItemKind::ToolCall { .. })
                            {
                                self.source_lifecycles
                                    .insert(*item, ItemLifecycle::InProgress);
                            }
                            self.plain_text_source &= matches!(kind, ItemKind::Message { .. });
                        }
                        StreamEvent::PartStarted { item, kind, .. } => {
                            self.plain_text_source &= *kind == PartKind::Text;
                            if *kind == PartKind::Text {
                                self.text_sources.insert(*item);
                            }
                        }
                        StreamEvent::Delta { logprobs, .. } => {
                            self.plain_text_source &= logprobs.is_empty();
                        }
                        StreamEvent::LogprobsSnapshot { logprobs, .. } => {
                            self.plain_text_source &= logprobs.is_empty();
                        }
                        StreamEvent::AnnotationAdded { .. } => {
                            self.plain_text_source = false;
                        }
                        StreamEvent::TextMetadata {
                            annotations,
                            logprobs,
                            ..
                        } => {
                            self.plain_text_source &= annotations.is_empty() && logprobs.is_none();
                        }
                        StreamEvent::ItemFinished { item, status, .. } => {
                            if let Some(observed) = self.source_lifecycles.get_mut(item) {
                                *observed = *status;
                            }
                        }
                        StreamEvent::Terminal { terminal, details } => {
                            let status = if *terminal == StreamTerminal::Incomplete {
                                ItemLifecycle::Incomplete
                            } else {
                                ItemLifecycle::Completed
                            };
                            let changed: Vec<_> = self
                                .source_lifecycles
                                .iter()
                                .filter(|(_, observed)| **observed != status)
                                .map(|(item, observed)| (*item, *observed))
                                .collect();
                            if !changed.is_empty() {
                                if *terminal != StreamTerminal::Incomplete
                                    || details.incomplete != Some(IncompleteReason::MaxOutputTokens)
                                    || !self.plain_text_source
                                    || self.text_sources.len() != self.source_lifecycles.len()
                                    || changed
                                        .iter()
                                        .any(|(_, observed)| *observed == ItemLifecycle::InProgress)
                                {
                                    return Err(CodecError::Representation {
                                        boundary: ConversionBoundary::EventProject,
                                        cause:
                                            crate::openai::lowering::RepresentationError::Terminal,
                                    });
                                }
                                for (item, _) in changed {
                                    self.reported_loss(crate::lowering::disposition::Rule::OMIT_CHAT_TEXT_ITEM_STATUS.effect(ConversionBoundary::EventProject).at(Owner::item(item)));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                selected.push(event);
            }
            if let Some(grouping) = &mut self.grouping {
                selected = grouping.project(&selected)?;
                self.losses.extend(grouping.take_evidence());
            }
            if let Some(schedule) = &mut self.messages {
                let mut ordered = vec![];
                for event in selected {
                    let (events, losses) = schedule.project(&event, self.limits)?;
                    self.losses.extend(losses);
                    for event in events {
                        ordered.push(event);
                    }
                }
                selected = ordered;
            }
            if let Some(schedule) = &mut self.interactions {
                let mut ordered = vec![];
                for event in selected {
                    for event in schedule.project(&event, self.limits)? {
                        ordered.push(event);
                    }
                }
                selected = ordered;
            }
            let mut output = vec![];
            for mut event in selected {
                if self.client.protocol() == ClientProtocol::Responses
                    && let StreamEvent::MessageEnvelope(group) = &event
                {
                    let items = snapshot_items(self.state.as_ref().ok_or(CodecError::invalid())?)?;
                    crate::openai::lowering::message_groups::project(
                        &items,
                        std::slice::from_ref(group),
                        GenerationApi::Responses,
                    )
                    .map_err(|cause| CodecError::Representation {
                        boundary: ConversionBoundary::EventProject,
                        cause,
                    })?;
                    self.losses.push(
                        crate::lowering::disposition::Rule::OMIT_RESPONSES_MESSAGE_ENVELOPES
                            .effect(ConversionBoundary::EventProject),
                    );
                    continue;
                }
                if self.client.protocol() == ClientProtocol::Interactions
                    && let StreamEvent::Terminal { details, .. } = &mut event
                {
                    for loss in crate::google::interactions::client::projection::terminal_losses(
                        details,
                        ConversionBoundary::EventProject,
                    ) {
                        self.reported_loss(loss);
                    }
                    details.completion = None;
                    details.refusal = None;
                    let state = self.state.as_ref().ok_or(CodecError::invalid())?;
                    if state.usage_reports().operation().is_none()
                        && let Some(usage) = self
                            .metadata
                            .as_ref()
                            .and_then(|metadata| metadata.delivery.as_ref())
                            .and_then(|delivery| delivery.usage)
                    {
                        let usage = StreamEvent::UsageReport(UsageReport::operation(usage));
                        self.state = Some(reduce(
                            self.state.take().ok_or(CodecError::invalid())?,
                            usage.clone(),
                        )?);
                        output.push(usage);
                    }
                }
                if self.client.protocol() == ClientProtocol::Messages
                    && let StreamEvent::Terminal { terminal, details } = &mut event
                {
                    let state = self.state.as_ref().ok_or(CodecError::invalid())?;
                    let mut reports = crate::anthropic::messages::accounting::project_reports(
                        state.usage_reports(),
                    )?;
                    if reports.operation().is_none()
                        && let Some(usage) = self
                            .metadata
                            .as_ref()
                            .and_then(|metadata| metadata.delivery.as_ref())
                            .and_then(|delivery| delivery.usage)
                    {
                        let report = UsageReport::operation(usage);
                        if let Some(projected) =
                            crate::anthropic::messages::accounting::project(&report)?
                        {
                            reports.replace(projected)?;
                        }
                    }
                    if reports.operation().is_none() {
                        return Err(CodecError::Invalid(crate::failure::ShapeReason::Usage));
                    }
                    if &reports != state.usage_reports() {
                        self.losses.push(crate::usage::report_loss(
                            crate::conversion::generation::ConversionBoundary::EventProject,
                        ));
                        for report in reports.reports() {
                            let usage = StreamEvent::UsageReport(report.clone());
                            self.state = Some(reduce(
                                self.state.take().ok_or(CodecError::invalid())?,
                                usage.clone(),
                            )?);
                            output.push(usage);
                        }
                    }
                    let state = self.state.as_ref().ok_or(CodecError::invalid())?;
                    let calls = state
                        .items()
                        .iter()
                        .any(|item| matches!(item.kind, ItemKind::ToolCall { .. }));
                    let mut progress = self
                        .progress
                        .take()
                        .unwrap_or(InteractionProgress::Unreported);
                    let source = GenerationResponse::from_resources(
                        snapshot_items(state)?,
                        match terminal {
                            StreamTerminal::Completed => Outcome::Completed,
                            StreamTerminal::Incomplete => Outcome::Incomplete,
                            StreamTerminal::Cancelled => Outcome::Cancelled,
                            _ => Outcome::Failed,
                        },
                        state.resources().clone(),
                    )?
                    .with_progress(progress)?
                    .with_details(details.clone())?;
                    if !self.native
                        && *terminal == StreamTerminal::Completed
                        && calls
                        && details.completion == Some(CompletionCause::NaturalOrStopSequence)
                    {
                        details.completion = None;
                        progress = InteractionProgress::AwaitingToolResults;
                    } else if self.without_stops
                        && let Some((view, effect)) =
                            crate::anthropic::messages::client::completed_without_stops(
                                &source,
                                crate::conversion::generation::ConversionBoundary::EventProject,
                            )?
                    {
                        *details = view;
                        progress = InteractionProgress::TurnFinished;
                        self.losses.push(effect);
                    } else if self.ambiguous_stops
                        && *terminal == StreamTerminal::Completed
                        && !calls
                        && matches!(
                            progress,
                            InteractionProgress::Unreported | InteractionProgress::TurnFinished
                        )
                        && matches!(
                            details.completion,
                            None | Some(CompletionCause::NaturalOrStopSequence)
                        )
                    {
                        details.completion = Some(CompletionCause::Natural);
                        progress = InteractionProgress::TurnFinished;
                        self.losses.push(Effect::new(
                            "messages.ambiguous-stop-as-end-turn.v1",
                            Field::Completion,
                            ConversionBoundary::EventProject,
                            Change::Approximate,
                        ));
                    }
                    if progress != InteractionProgress::Unreported {
                        let progress = StreamEvent::Progress(progress);
                        self.state = Some(reduce(
                            self.state.take().ok_or(CodecError::invalid())?,
                            progress.clone(),
                        )?);
                        output.push(progress);
                    }
                }
                self.state = Some(reduce(
                    self.state.take().ok_or(CodecError::invalid())?,
                    event.clone(),
                )?);
                let state = self.state.as_ref().expect("reduced event");
                match &event {
                    StreamEvent::ItemStarted { item, .. }
                    | StreamEvent::ItemFinished { item, .. } => {
                        crate::openai::events::sync_replays(
                            state,
                            &mut self.fidelity,
                            Some(*item),
                        )?;
                    }
                    StreamEvent::Terminal { .. } => {
                        crate::openai::events::sync_replays(state, &mut self.fidelity, None)?;
                    }
                    _ => {}
                }
                if matches!(event, StreamEvent::Terminal { .. })
                    && let (ClientAdapter::OpenAi { adapter, contract }, Some(metadata)) =
                        (&self.client, &self.metadata)
                {
                    crate::openai::lowering::validate_response(
                        &self.snapshot()?,
                        &self.fidelity,
                        metadata,
                        adapter.protocol,
                        &adapter.contract(contract),
                    )
                    .map_err(|cause| CodecError::Representation {
                        boundary: ConversionBoundary::EventProject,
                        cause,
                    })?;
                }
                output.push(event);
            }
            Ok(output)
        })();
        if result.is_err() {
            self.state = None;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::downstream::ClientAdapter;
    use crate::openai::{Dialect, GenerationApi, GenerationCodec, TargetContract};
    use crate::tool_projection::{OriginalToolTarget, ToolDeliveryMap};

    fn text(s: &str) -> crate::semantic::value::Text {
        crate::semantic::value::Text::new(s, "test text", 128).unwrap()
    }

    #[test]
    fn messages_reports_terminal_explanation_once_at_the_omitting_boundary() {
        use crate::anthropic::messages::client::sse::ClientEventEncoder;

        let events = [
            StreamEvent::Started,
            StreamEvent::Usage(Usage {
                input_relation: InputTokenRelation::ExcludesCacheReadAndWrite,
                total_relation: TotalTokenRelation::Unreported,
                total_tokens: None,
                ..Usage::operation(3, 2, 0)
            }),
            StreamEvent::Terminal {
                terminal: StreamTerminal::Incomplete,
                details: TerminalDetails {
                    incomplete: Some(IncompleteReason::MaxOutputTokens),
                    explanation: Some(TerminalExplanation {
                        text: text("limit reached"),
                    }),
                    ..Default::default()
                },
            },
        ];
        let encode = |events: &[StreamEvent]| {
            let mut encoder = ClientEventEncoder::new("msg_test", "test");
            let mut bytes = Vec::new();
            for event in events {
                for frame in encoder.encode(event).unwrap() {
                    bytes.extend_from_slice(&frame);
                }
            }
            encoder.finish().unwrap();
            (String::from_utf8(bytes).unwrap(), encoder.take_evidence())
        };
        let expected = |boundary| {
            Effect::new(
                "messages.omit-terminal-explanation.v1",
                Field::TerminalExplanation,
                boundary,
                Change::Omit,
            )
        };
        let (direct, encoded) = encode(&events);
        assert!(direct.contains(r#""stop_reason":"max_tokens""#));
        assert!(!direct.contains("limit reached"));
        assert!(
            encoded
                .iter()
                .eq([&expected(ConversionBoundary::EventEncode)])
        );

        let mut projection = ClientProjection::new(ClientAdapter::Messages, false, true);
        let projected = projection.project(&events).unwrap();
        let (wire, remaining) = encode(&projected);
        assert_eq!(wire, direct);
        assert!(remaining.is_empty());
        assert!(
            projection
                .take_evidence()
                .iter()
                .eq([&expected(ConversionBoundary::EventProject)])
        );
    }

    fn responses_projection(wrapped_custom: bool) -> ClientProjection {
        let mut map = ToolDeliveryMap::default();
        map.entries.insert(
            "mcns_alias_exec".into(),
            OriginalToolTarget {
                kind: ToolKind::Custom,
                namespace: Some(text("functions")),
                name: text("exec"),
                wrapped_custom,
            },
        );
        ClientProjection::new(
            ClientAdapter::openai(
                GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
                TargetContract::full(),
            ),
            false,
            true,
        )
        .with_tool_delivery(map)
    }

    fn start_wrapped_call(proj: &mut ClientProjection, item: ItemId, part: PartId) {
        let events = [
            StreamEvent::Started,
            StreamEvent::ItemStarted {
                item,
                kind: ItemKind::ToolCall {
                    format: ArgumentFormat::Raw,
                    call_id: text("call_1"),
                    name: text("mcns_alias_exec"),
                    context: CallContext::default(),
                },
                replay: None,
            },
            StreamEvent::PartStarted {
                item,
                part,
                kind: PartKind::Arguments,
            },
        ];
        assert!(proj.project(&events).unwrap().is_empty() || proj.project(&[]).unwrap().is_empty());
    }

    #[test]
    fn wrapped_custom_call_unwraps_chunked_empty_and_escaped_unicode_inputs() {
        for expected in ["", "const a = \"quote\\nline\\\\\"; // ☃ 世界"] {
            let mut proj = responses_projection(true);
            let item = ItemId::new(1);
            let part = PartId::new(1);
            let encoded = serde_json::to_string(&serde_json::json!({ "input": expected })).unwrap();
            let mid = encoded.len() / 2;
            let (left, right) = encoded.split_at(mid);

            let opening = proj.project(&[StreamEvent::Started]).unwrap();
            assert_eq!(opening, vec![StreamEvent::Started]);

            assert!(
                proj.project(&[
                    StreamEvent::ItemStarted {
                        item,
                        kind: ItemKind::ToolCall {
                            format: ArgumentFormat::Raw,
                            call_id: text("call_1"),
                            name: text("mcns_alias_exec"),
                            context: CallContext::default(),
                        },
                        replay: None,
                    },
                    StreamEvent::PartStarted {
                        item,
                        part,
                        kind: PartKind::Arguments,
                    },
                    StreamEvent::Delta {
                        item,
                        part,
                        fragment: left.to_owned(),
                        logprobs: vec![],
                    },
                    StreamEvent::Delta {
                        item,
                        part,
                        fragment: right.to_owned(),
                        logprobs: vec![],
                    },
                    StreamEvent::ValueFinished { item, part },
                    StreamEvent::PartFinished { item, part },
                ])
                .unwrap()
                .is_empty()
            );

            let out = proj
                .project(&[
                    StreamEvent::ItemFinished {
                        item,
                        status: ItemLifecycle::Completed,
                        replay: None,
                    },
                    StreamEvent::Terminal {
                        terminal: StreamTerminal::Completed,
                        details: TerminalDetails::default(),
                    },
                ])
                .unwrap();
            assert!(matches!(
                &out[0],
                StreamEvent::ItemStarted {
                    kind: ItemKind::CustomCall { call_id, name, context },
                    ..
                } if call_id.as_str() == "call_1"
                    && name.as_str() == "exec"
                    && context.namespace.as_ref().map(|t| t.as_str()) == Some("functions")
            ));
            let snap = proj.snapshot().unwrap();
            assert!(matches!(
                &snap.items()[0].1,
                Item::CustomCall(call)
                    if call.input == expected
                        && call.name.as_str() == "exec"
                        && call.context.namespace.as_ref().map(|t| t.as_str()) == Some("functions")
            ));
        }
    }

    #[test]
    fn wrapped_custom_call_rejects_invalid_payloads_duplicates_truncations_and_oversize() {
        let item = ItemId::new(1);
        let part = PartId::new(1);

        for bad_json in [
            "{}",
            r#"{"input":"ok","extra":1}"#,
            r#"{"input":123}"#,
            r#"{"input":"a","input":"b"}"#,
            r#"{"input":"unterminated"#,
        ] {
            let mut proj = responses_projection(true);
            start_wrapped_call(&mut proj, item, part);
            assert!(
                proj.project(&[StreamEvent::Delta {
                    item,
                    part,
                    fragment: bad_json.to_owned(),
                    logprobs: vec![],
                }])
                .unwrap()
                .is_empty()
            );
            assert!(
                proj.project(&[StreamEvent::ItemFinished {
                    item,
                    status: ItemLifecycle::Completed,
                    replay: None,
                }])
                .is_err(),
                "expected rejection for payload: {bad_json}"
            );
        }

        // Incomplete lifecycle must fail closed without emitting CustomCall.
        let mut proj = responses_projection(true);
        start_wrapped_call(&mut proj, item, part);
        assert!(
            proj.project(&[StreamEvent::Delta {
                item,
                part,
                fragment: r#"{"input":"ok"}"#.to_owned(),
                logprobs: vec![],
            }])
            .unwrap()
            .is_empty()
        );
        assert!(
            proj.project(&[StreamEvent::ItemFinished {
                item,
                status: ItemLifecycle::Incomplete,
                replay: None,
            }])
            .is_err()
        );

        // Interrupted part must fail closed.
        let mut proj = responses_projection(true);
        start_wrapped_call(&mut proj, item, part);
        assert!(
            proj.project(&[StreamEvent::PartInterrupted { item, part }])
                .is_err()
        );

        // Terminal before ItemFinished must fail closed.
        let mut proj = responses_projection(true);
        start_wrapped_call(&mut proj, item, part);
        assert!(
            proj.project(&[StreamEvent::Terminal {
                terminal: StreamTerminal::Completed,
                details: TerminalDetails::default(),
            }])
            .is_err()
        );

        // Oversized input exceeding MAX_TEXT_BYTES rejects with Limit.
        let mut proj = responses_projection(true);
        start_wrapped_call(&mut proj, item, part);
        assert!(matches!(
            proj.project(&[StreamEvent::Delta {
                item,
                part,
                fragment: "x".repeat(MAX_TEXT_BYTES + 1),
                logprobs: vec![],
            }]),
            Err(CodecError::Limit)
        ));

        // Streaming Chat client cannot receive unwrapped CustomCall output.
        let mut map = ToolDeliveryMap::default();
        map.entries.insert(
            "exec".into(),
            OriginalToolTarget {
                kind: ToolKind::Custom,
                namespace: None,
                name: text("exec"),
                wrapped_custom: true,
            },
        );
        let mut chat_stream = ClientProjection::new(
            ClientAdapter::openai(
                GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
                TargetContract::full(),
            ),
            false,
            true,
        )
        .with_tool_delivery(map);
        assert!(matches!(
            chat_stream.project(&[
                StreamEvent::Started,
                StreamEvent::ItemStarted {
                    item,
                    kind: ItemKind::ToolCall {
                        format: ArgumentFormat::Raw,
                        call_id: text("call_1"),
                        name: text("exec"),
                        context: CallContext::default(),
                    },
                    replay: None,
                }
            ]),
            Err(CodecError::Unsupported(CarrierReason::Tools))
        ));
    }
}
