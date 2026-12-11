//! Downstream Google Interactions SSE encoder over shared semantic stream events.
//! Emits strictly sequential `interaction.created` -> `step.{start,delta,stop}` -> `interaction.completed`.
pub mod schedule;

use super::projection::{
    OMIT_INTERACTIONS_REPORTED_SERVICE_CLASS_RULE, encode_usage, format_iso8601_utc,
    service_tier_wire, status_wire, terminal_losses,
};
use crate::{
    CodecError, GenerationDelivery,
    conversion::generation::{Change, ConversionBoundary, Effect, Field, Owner, RuleId},
    failure::{CarrierReason, Resource},
    semantic::{
        context::ServiceClass,
        task::generation::{
            InteractionProgress, ItemId, ItemKind, MAX_ITEMS, MAX_TEXT_BYTES, Outcome, PartId,
            PartKind, StreamEvent, StreamTerminal, Usage, UsageReports, UsageScope, UsageStage,
        },
    },
    stream::{SseError, SseLimits},
};
use bytes::Bytes;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

enum OpenStep {
    Thought {
        index: Option<usize>,
        active_part: Option<PartId>,
        bytes: usize,
        signature: Option<String>,
    },
    ModelOutput {
        index: Option<usize>,
        active_part: Option<PartId>,
    },
    FunctionCall {
        index: usize,
        active_part: Option<PartId>,
        emitted_args: bool,
    },
}

struct Frames {
    values: Vec<Bytes>,
    limits: SseLimits,
    events: usize,
    wire_bytes: usize,
}

impl Frames {
    fn new(encoder: &ClientEventEncoder) -> Self {
        Self {
            values: vec![],
            limits: encoder.limits,
            events: encoder.events,
            wire_bytes: encoder.wire_bytes,
        }
    }

    fn available(&self) -> usize {
        self.limits
            .max_event_bytes
            .min(self.limits.max_wire_bytes.saturating_sub(self.wire_bytes))
    }

    fn push(&mut self, value: &Value) -> Result<(), CodecError> {
        if self.events >= self.limits.max_events {
            return Err(CodecError::Resource(Resource::Events));
        }
        let kind = value["event_type"].as_str().ok_or(CodecError::invalid())?;
        let overhead = kind
            .len()
            .checked_add(16)
            .ok_or(CodecError::Resource(Resource::Bytes))?;
        let available = self
            .available()
            .checked_sub(overhead)
            .ok_or(CodecError::Resource(Resource::Bytes))?;
        let size = crate::semantic::value::json_size(value, available)
            .map_err(|_| CodecError::Resource(Resource::Bytes))?;
        self.values
            .push(Bytes::from(format!("event: {kind}\ndata: {value}\n\n")));
        self.events += 1;
        self.wire_bytes += overhead + size;
        Ok(())
    }
}

pub struct ClientEventEncoder {
    schedule: schedule::Schedule,
    notice: Option<crate::diagnostics::AdaptationNotice>,
    losses: Vec<Effect>,
    id: String,
    model: String,
    created_iso: String,
    service_class: Option<ServiceClass>,
    started: bool,
    finished: bool,
    rejected: bool,
    open: Option<(ItemId, OpenStep)>,
    owners_seen: BTreeSet<ItemId>,
    next_index: usize,
    has_calls: bool,
    incomplete_calls: bool,
    reports: UsageReports,
    latest_usage: Option<Usage>,
    delivery_usage: Option<Usage>,
    limits: SseLimits,
    wire_bytes: usize,
    events: usize,
}

impl ClientEventEncoder {
    pub fn new(id: &str, model: &str, created_unix_secs: u64) -> Self {
        Self {
            schedule: schedule::Schedule::default(),
            notice: None,
            losses: Vec::new(),
            id: id.to_owned(),
            model: model.to_owned(),
            created_iso: format_iso8601_utc(created_unix_secs),
            service_class: None,
            started: false,
            finished: false,
            rejected: false,
            open: None,
            owners_seen: BTreeSet::new(),
            next_index: 0,
            has_calls: false,
            incomplete_calls: false,
            reports: UsageReports::default(),
            latest_usage: None,
            delivery_usage: None,
            limits: SseLimits::default(),
            wire_bytes: 0,
            events: 0,
        }
    }

    pub fn with_limits(mut self, limits: SseLimits) -> Result<Self, SseError> {
        limits.validate()?;
        self.limits = limits;
        Ok(self)
    }

    pub fn set_notice(&mut self, notice: crate::diagnostics::AdaptationNotice) {
        self.notice = Some(notice);
    }

    pub fn reject(&mut self) {
        self.rejected = true;
        self.schedule = schedule::Schedule::default();
        self.open = None;
    }

    pub fn update_delivery(&mut self, delivery: Option<&GenerationDelivery>) {
        self.delivery_usage = delivery.and_then(|d| d.usage);
    }

    pub fn update_service_class(&mut self, class: Option<ServiceClass>) -> Result<(), CodecError> {
        let result = (|| {
            if self.rejected || self.finished {
                return Err(CodecError::invalid());
            }
            let projected = match class {
                Some(value) if service_tier_wire(value).is_none() => {
                    let effect = Effect::Field {
                        rule: RuleId::new(OMIT_INTERACTIONS_REPORTED_SERVICE_CLASS_RULE),
                        field: Field::ServiceClass,
                        boundary: ConversionBoundary::EventEncode,
                        change: Change::Omit,
                        owner: Owner::Root,
                    };
                    if !self.losses.contains(&effect) {
                        self.losses.push(effect);
                    }
                    None
                }
                other => other,
            };
            if self.started && self.service_class.is_some() && self.service_class != projected {
                return Err(CodecError::Unsupported(CarrierReason::Field(
                    Field::ServiceClass,
                )));
            }
            self.service_class = projected;
            Ok(())
        })();
        if result.is_err() {
            self.reject();
        }
        result
    }

    fn record_loss(&mut self, effect: Effect) {
        if !self.losses.contains(&effect) {
            self.losses.push(effect);
        }
    }

    fn ensure_started(&mut self, out: &mut Frames) -> Result<(), CodecError> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        let mut interaction = Map::new();
        interaction.insert("id".into(), json!(self.id));
        interaction.insert("object".into(), json!("interaction"));
        interaction.insert("model".into(), json!(self.model));
        interaction.insert("status".into(), json!("in_progress"));
        interaction.insert("created".into(), json!(self.created_iso));
        if let Some(tier) = self.service_class.and_then(service_tier_wire) {
            interaction.insert("service_tier".into(), json!(tier));
        }
        out.push(&json!({
            "event_type": "interaction.created",
            "interaction": Value::Object(interaction),
        }))
    }

    fn alloc_step_index(&mut self) -> Result<usize, CodecError> {
        if self.next_index >= MAX_ITEMS {
            return Err(CodecError::Limit);
        }
        let idx = self.next_index;
        self.next_index += 1;
        Ok(idx)
    }

    fn emit_step_start(&mut self, out: &mut Frames, step: Value) -> Result<usize, CodecError> {
        self.ensure_started(out)?;
        let index = self.alloc_step_index()?;
        out.push(&json!({
            "event_type": "step.start",
            "index": index,
            "step": step,
        }))?;
        Ok(index)
    }

    pub fn encode(&mut self, event: &StreamEvent) -> Result<Vec<Bytes>, SseError> {
        if self.finished || self.rejected {
            return Err(CodecError::invalid().into());
        }
        let checkpoint = self.losses.len();
        let result = (|| -> Result<Vec<Bytes>, CodecError> {
            let queued = self.schedule.push(event, self.limits)?;
            let terminal = matches!(event, StreamEvent::Terminal { .. });
            let mut out = Frames::new(self);
            while let Some(ready) = self.schedule.pop(terminal) {
                match ready {
                    schedule::Ready::Event(ev) => self.encode_ordered(&ev, &mut out)?,
                    schedule::Ready::ClosePart => {}
                    schedule::Ready::CloseOwner(item) => self.close_unclosed(item, &mut out)?,
                }
            }
            if !queued {
                self.encode_ordered(event, &mut out)?;
            }
            self.events = out.events;
            self.wire_bytes = out.wire_bytes;
            Ok(out.values)
        })();
        if let Err(err) = result {
            self.losses.truncate(checkpoint);
            self.reject();
            return Err(err.into());
        }
        result.map_err(Into::into)
    }

    fn close_unclosed(&mut self, item: ItemId, out: &mut Frames) -> Result<(), CodecError> {
        let Some((open_item, step)) = self.open.take() else {
            return Ok(());
        };
        if open_item != item {
            return Err(CodecError::invalid());
        }
        match step {
            OpenStep::Thought {
                index, signature, ..
            } => {
                if let Some(sig) = signature.filter(|s| !s.is_empty()) {
                    let idx = match index {
                        Some(idx) => idx,
                        None => self.emit_step_start(out, json!({"type": "thought"}))?,
                    };
                    out.push(&json!({
                        "event_type": "step.delta",
                        "index": idx,
                        "delta": {"type": "thought_signature", "signature": sig},
                    }))?;
                    out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                } else if let Some(idx) = index {
                    out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                }
            }
            OpenStep::ModelOutput { index, .. } => {
                if let Some(idx) = index {
                    out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                }
            }
            OpenStep::FunctionCall {
                index,
                emitted_args,
                ..
            } => {
                if !emitted_args {
                    out.push(&json!({
                        "event_type": "step.delta",
                        "index": index,
                        "delta": {"type": "arguments_delta", "arguments": "{}"},
                    }))?;
                }
                out.push(&json!({"event_type": "step.stop", "index": index}))?;
            }
        }
        Ok(())
    }

    fn encode_ordered(&mut self, event: &StreamEvent, out: &mut Frames) -> Result<(), CodecError> {
        match event {
            StreamEvent::Started => self.ensure_started(out)?,
            StreamEvent::ItemStarted { item, kind, replay } => {
                if replay.is_some() && matches!(kind, ItemKind::ToolCall { .. }) {
                    return Err(CodecError::Unsupported(CarrierReason::Replay));
                }
                if self.owners_seen.len() >= MAX_ITEMS {
                    return Err(CodecError::Limit);
                }
                if !self.owners_seen.insert(*item) || self.open.is_some() {
                    return Err(CodecError::invalid());
                }
                let step = match kind {
                    ItemKind::Reasoning => OpenStep::Thought {
                        index: None,
                        active_part: None,
                        bytes: 0,
                        signature: replay
                            .as_ref()
                            .map(|r| r.value.as_str().to_owned())
                            .filter(|s| !s.is_empty()),
                    },
                    ItemKind::Message { phase: None } => OpenStep::ModelOutput {
                        index: None,
                        active_part: None,
                    },
                    ItemKind::ToolCall {
                        call_id,
                        name,
                        context,
                        ..
                    } => {
                        if !context.is_direct() || context.alias_domain.is_some() {
                            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                        }
                        if call_id.as_str().is_empty() || name.as_str().is_empty() {
                            return Err(CodecError::invalid());
                        }
                        self.has_calls = true;
                        let index = self.emit_step_start(
                            out,
                            json!({
                                "type": "function_call",
                                "id": call_id.as_str(),
                                "name": name.as_str(),
                                "arguments": {},
                            }),
                        )?;
                        OpenStep::FunctionCall {
                            index,
                            active_part: None,
                            emitted_args: false,
                        }
                    }
                    _ => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
                };
                self.open = Some((*item, step));
            }
            StreamEvent::PartStarted { item, part, kind } => {
                let Some((open_item, step)) = self.open.as_mut() else {
                    return Err(CodecError::invalid());
                };
                if open_item != item {
                    return Err(CodecError::invalid());
                }
                match step {
                    OpenStep::Thought { active_part, .. } => {
                        if active_part.is_some()
                            || !matches!(kind, PartKind::Summary | PartKind::ReasoningText)
                        {
                            return Err(CodecError::Unsupported(CarrierReason::Reasoning));
                        }
                        *active_part = Some(*part);
                    }
                    OpenStep::ModelOutput { active_part, .. } => {
                        if active_part.is_some()
                            || !matches!(kind, PartKind::Text | PartKind::Refusal)
                        {
                            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                        }
                        *active_part = Some(*part);
                    }
                    OpenStep::FunctionCall { active_part, .. } => {
                        if active_part.is_some()
                            || !matches!(kind, PartKind::Arguments | PartKind::StructuredArguments)
                        {
                            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                        }
                        *active_part = Some(*part);
                    }
                }
            }
            StreamEvent::Delta {
                item,
                part,
                fragment,
                logprobs,
            } => {
                if !logprobs.is_empty() {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                if fragment.is_empty() {
                    return Ok(());
                }
                let Some((open_item, step)) = self.open.as_mut() else {
                    return Err(CodecError::invalid());
                };
                if open_item != item {
                    return Err(CodecError::invalid());
                }
                match step {
                    OpenStep::Thought {
                        index,
                        active_part,
                        bytes,
                        ..
                    } => {
                        if *active_part != Some(*part) {
                            return Err(CodecError::invalid());
                        }
                        *bytes = bytes.saturating_add(fragment.len());
                        if *bytes > MAX_TEXT_BYTES {
                            return Err(CodecError::Limit);
                        }
                        let idx = match *index {
                            Some(idx) => idx,
                            None => {
                                self.ensure_started(out)?;
                                let idx = self.alloc_step_index()?;
                                out.push(&json!({
                                    "event_type": "step.start",
                                    "index": idx,
                                    "step": {"type": "thought"},
                                }))?;
                                // Reborrow after mutable helper calls.
                                let Some((_, OpenStep::Thought { index, .. })) = self.open.as_mut()
                                else {
                                    unreachable!("open thought")
                                };
                                *index = Some(idx);
                                idx
                            }
                        };
                        out.push(&json!({
                            "event_type": "step.delta",
                            "index": idx,
                            "delta": {
                                "type": "thought_summary",
                                "content": {"type": "text", "text": fragment},
                            },
                        }))?;
                    }
                    OpenStep::ModelOutput { index, active_part } => {
                        if *active_part != Some(*part) {
                            return Err(CodecError::invalid());
                        }
                        let idx = match *index {
                            Some(idx) => idx,
                            None => {
                                self.ensure_started(out)?;
                                let idx = self.alloc_step_index()?;
                                out.push(&json!({
                                    "event_type": "step.start",
                                    "index": idx,
                                    "step": {"type": "model_output"},
                                }))?;
                                let Some((_, OpenStep::ModelOutput { index, .. })) =
                                    self.open.as_mut()
                                else {
                                    unreachable!("open model_output")
                                };
                                *index = Some(idx);
                                idx
                            }
                        };
                        out.push(&json!({
                            "event_type": "step.delta",
                            "index": idx,
                            "delta": {"type": "text", "text": fragment},
                        }))?;
                    }
                    OpenStep::FunctionCall {
                        index,
                        active_part,
                        emitted_args,
                    } => {
                        if *active_part != Some(*part) {
                            return Err(CodecError::invalid());
                        }
                        *emitted_args = true;
                        let idx = *index;
                        out.push(&json!({
                            "event_type": "step.delta",
                            "index": idx,
                            "delta": {"type": "arguments_delta", "arguments": fragment},
                        }))?;
                    }
                }
            }
            StreamEvent::ValueFinished { item, part } => {
                let Some((open_item, step)) = self.open.as_mut() else {
                    return Err(CodecError::invalid());
                };
                if open_item != item {
                    return Err(CodecError::invalid());
                }
                if let OpenStep::FunctionCall {
                    index,
                    active_part,
                    emitted_args,
                } = step
                {
                    if *active_part != Some(*part) {
                        return Err(CodecError::invalid());
                    }
                    if !*emitted_args {
                        *emitted_args = true;
                        let idx = *index;
                        out.push(&json!({
                            "event_type": "step.delta",
                            "index": idx,
                            "delta": {"type": "arguments_delta", "arguments": "{}"},
                        }))?;
                    }
                }
            }
            StreamEvent::PartFinished { item, part }
            | StreamEvent::PartInterrupted { item, part } => {
                let Some((open_item, step)) = self.open.as_mut() else {
                    return Err(CodecError::invalid());
                };
                if open_item != item {
                    return Err(CodecError::invalid());
                }
                let active = match step {
                    OpenStep::Thought { active_part, .. }
                    | OpenStep::ModelOutput { active_part, .. }
                    | OpenStep::FunctionCall { active_part, .. } => active_part,
                };
                if active.take() != Some(*part) {
                    return Err(CodecError::invalid());
                }
            }
            StreamEvent::ItemFinished {
                item,
                status,
                replay,
            } => {
                let Some((open_item, step)) = self.open.take() else {
                    return Err(CodecError::invalid());
                };
                if open_item != *item {
                    return Err(CodecError::invalid());
                }
                match step {
                    OpenStep::Thought {
                        index,
                        active_part,
                        signature,
                        ..
                    } => {
                        if active_part.is_some() {
                            return Err(CodecError::invalid());
                        }
                        let sig = replay
                            .as_ref()
                            .map(|r| r.value.as_str().to_owned())
                            .filter(|s| !s.is_empty())
                            .or(signature);
                        if let Some(sig) = sig {
                            let idx = match index {
                                Some(idx) => idx,
                                None => self.emit_step_start(out, json!({"type": "thought"}))?,
                            };
                            out.push(&json!({
                                "event_type": "step.delta",
                                "index": idx,
                                "delta": {"type": "thought_signature", "signature": sig},
                            }))?;
                            out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                        } else if let Some(idx) = index {
                            out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                        }
                    }
                    OpenStep::ModelOutput { index, active_part } => {
                        if active_part.is_some()
                            && *status
                                != crate::semantic::task::generation::ItemLifecycle::Incomplete
                        {
                            return Err(CodecError::invalid());
                        }
                        if let Some(idx) = index {
                            out.push(&json!({"event_type": "step.stop", "index": idx}))?;
                        }
                    }
                    OpenStep::FunctionCall {
                        index,
                        active_part,
                        emitted_args,
                    } => {
                        if replay.is_some() {
                            return Err(CodecError::Unsupported(CarrierReason::Replay));
                        }
                        if active_part.is_some()
                            && *status
                                != crate::semantic::task::generation::ItemLifecycle::Incomplete
                        {
                            return Err(CodecError::invalid());
                        }
                        if *status == crate::semantic::task::generation::ItemLifecycle::Incomplete {
                            self.incomplete_calls = true;
                        }
                        if !emitted_args {
                            out.push(&json!({
                                "event_type": "step.delta",
                                "index": index,
                                "delta": {"type": "arguments_delta", "arguments": "{}"},
                            }))?;
                        }
                        out.push(&json!({"event_type": "step.stop", "index": index}))?;
                    }
                }
            }
            StreamEvent::Usage(usage) => {
                self.latest_usage = Some(*usage);
            }
            StreamEvent::UsageReport(report) => {
                report.validate()?;
                if report.scope == UsageScope::Operation {
                    self.reports.replace(report.clone())?;
                    if report.stage == UsageStage::Final {
                        self.latest_usage = Some(report.reported_usage());
                    }
                }
            }
            StreamEvent::Progress(progress) => {
                if !matches!(
                    progress,
                    InteractionProgress::Unreported
                        | InteractionProgress::TurnFinished
                        | InteractionProgress::AwaitingToolResults
                ) {
                    return Err(CodecError::Unsupported(CarrierReason::Terminal));
                }
            }
            StreamEvent::MessageEnvelope(_) | StreamEvent::TextMetadata { .. } => {}
            StreamEvent::AnnotationAdded { .. } => {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            StreamEvent::LogprobsSnapshot { logprobs, .. } if !logprobs.is_empty() => {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            StreamEvent::LogprobsSnapshot { .. } => {}
            StreamEvent::SafetyReport(_) => {
                return Err(CodecError::Unsupported(CarrierReason::Safety));
            }
            StreamEvent::PartReplay { .. }
            | StreamEvent::ResourceDeclared { .. }
            | StreamEvent::Queued
            | StreamEvent::AudioDelta { .. }
            | StreamEvent::ToolResultOutput { .. }
            | StreamEvent::ToolBatchSnapshot { .. }
            | StreamEvent::CompactionProgress { .. } => {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            StreamEvent::Terminal { terminal, details } => {
                if self.incomplete_calls && *terminal != StreamTerminal::Incomplete {
                    return Err(CodecError::Unsupported(CarrierReason::Terminal));
                }
                if let Some((item, _)) = &self.open {
                    let item = *item;
                    self.close_unclosed(item, out)?;
                }
                self.ensure_started(out)?;
                let outcome = match terminal {
                    StreamTerminal::Completed => Outcome::Completed,
                    StreamTerminal::Incomplete => Outcome::Incomplete,
                    StreamTerminal::Failed | StreamTerminal::Error => Outcome::Failed,
                    StreamTerminal::Cancelled => Outcome::Cancelled,
                };
                details.validate(outcome)?;
                for loss in terminal_losses(details, ConversionBoundary::EventEncode) {
                    self.record_loss(loss);
                }
                let status = status_wire(outcome, self.has_calls)?;
                let mut interaction = Map::new();
                interaction.insert("id".into(), json!(self.id));
                interaction.insert("object".into(), json!("interaction"));
                interaction.insert("model".into(), json!(self.model));
                interaction.insert("status".into(), json!(status));
                interaction.insert("created".into(), json!(self.created_iso));
                interaction.insert("updated".into(), json!(self.created_iso));
                if let Some(tier) = self.service_class.and_then(service_tier_wire) {
                    interaction.insert("service_tier".into(), json!(tier));
                }
                let fallback = self.delivery_usage.or(self.latest_usage);
                if let Some(usage) = encode_usage(&self.reports, fallback.as_ref())? {
                    interaction.insert("usage".into(), usage);
                }
                let mut completed = json!({
                    "event_type": "interaction.completed",
                    "interaction": Value::Object(interaction),
                });
                if let Some(mut notice) = self.notice.take() {
                    notice.add_effects(&self.losses);
                    let overhead = "interaction.completed".len() + 16;
                    let available = out.available().saturating_sub(overhead);
                    notice.attach(&mut completed, available, false);
                }
                out.push(&completed)?;
                self.finished = true;
            }
        }
        Ok(())
    }

    pub fn finish(&self) -> Result<(), SseError> {
        if self.finished && !self.rejected && self.open.is_none() {
            Ok(())
        } else {
            Err(CodecError::invalid().into())
        }
    }

    pub fn take_evidence(&mut self) -> crate::conversion::generation::EvidenceDelta {
        std::mem::take(&mut self.losses).into_iter().collect()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn losses(&self) -> &[Effect] {
        &self.losses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        google::interactions::GenerationSseDecoder,
        native::ReplayTarget,
        semantic::{
            task::generation::{ItemLifecycle, ItemReplay, LocalScope, ReplayFormat, ReplayValue},
            value::Text,
        },
    };

    #[test]
    fn streams_steps_and_round_trips_through_upstream_decoder() {
        let mut encoder = ClientEventEncoder::new("int_1", "gemini-4-carbon", 1_700_000_000);
        let scope = LocalScope::ROOT;
        let thought = ItemId::scoped(scope, 1);
        let thought_part = PartId::scoped(scope, 1);
        let msg = ItemId::scoped(scope, 2);
        let msg_part = PartId::scoped(scope, 2);
        let call = ItemId::scoped(scope, 3);
        let call_part = PartId::scoped(scope, 3);

        let events = vec![
            StreamEvent::Started,
            StreamEvent::ItemStarted {
                item: thought,
                kind: ItemKind::Reasoning,
                replay: None,
            },
            StreamEvent::PartStarted {
                item: thought,
                part: thought_part,
                kind: PartKind::Summary,
            },
            StreamEvent::Delta {
                item: thought,
                part: thought_part,
                fragment: "Thinking".into(),
                logprobs: vec![],
            },
            StreamEvent::PartFinished {
                item: thought,
                part: thought_part,
            },
            StreamEvent::ItemFinished {
                item: thought,
                status: ItemLifecycle::Completed,
                replay: Some(ItemReplay {
                    value: ReplayValue::final_value(
                        ReplayFormat::ResponsesEncrypted,
                        Text::new("mc1.sealed.thought", "test", 64).unwrap(),
                    ),
                    origin: None,
                }),
            },
            StreamEvent::ItemStarted {
                item: msg,
                kind: ItemKind::Message { phase: None },
                replay: None,
            },
            StreamEvent::PartStarted {
                item: msg,
                part: msg_part,
                kind: PartKind::Text,
            },
            StreamEvent::Delta {
                item: msg,
                part: msg_part,
                fragment: "Working on it.".into(),
                logprobs: vec![],
            },
            StreamEvent::PartFinished {
                item: msg,
                part: msg_part,
            },
            StreamEvent::ItemFinished {
                item: msg,
                status: ItemLifecycle::Completed,
                replay: None,
            },
            StreamEvent::ItemStarted {
                item: call,
                kind: ItemKind::ToolCall {
                    format: crate::semantic::task::generation::ArgumentFormat::Json,
                    call_id: Text::new("call_1", "test", 64).unwrap(),
                    name: Text::new("lookup", "test", 64).unwrap(),
                    context: Default::default(),
                },
                replay: None,
            },
            StreamEvent::PartStarted {
                item: call,
                part: call_part,
                kind: PartKind::StructuredArguments,
            },
            StreamEvent::Delta {
                item: call,
                part: call_part,
                fragment: r#"{"n":1}"#.into(),
                logprobs: vec![],
            },
            StreamEvent::ValueFinished {
                item: call,
                part: call_part,
            },
            StreamEvent::PartFinished {
                item: call,
                part: call_part,
            },
            StreamEvent::ItemFinished {
                item: call,
                status: ItemLifecycle::Completed,
                replay: None,
            },
            StreamEvent::Usage(Usage::operation(12, 8, 20)),
            StreamEvent::Terminal {
                terminal: StreamTerminal::Completed,
                details: Default::default(),
            },
        ];

        let mut wire = Vec::new();
        for ev in &events {
            for frame in encoder.encode(ev).unwrap() {
                wire.extend_from_slice(&frame);
            }
        }
        encoder.finish().unwrap();
        let text = std::str::from_utf8(&wire).unwrap();
        assert!(!text.contains("[DONE]"));
        assert!(text.contains("event: interaction.created\n"));
        assert!(text.contains("event: interaction.completed\n"));

        let mut decoder = GenerationSseDecoder::new(
            200,
            "text/event-stream",
            SseLimits::default(),
            LocalScope::new(9),
            ReplayTarget::new("google", "gemini-4-carbon").unwrap(),
        )
        .unwrap();
        let mut rest = wire.as_slice();
        while !rest.is_empty() {
            let (used, _) = decoder.consume(rest).unwrap();
            rest = &rest[used..];
        }
        let response = decoder.finish().unwrap();
        assert_eq!(response.semantic.items().len(), 3);
    }
}
