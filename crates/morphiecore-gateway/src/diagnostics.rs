//! Execution attribution and standard span milestones, independent of optional export.
mod local;
pub(super) mod request;
pub(crate) mod upstream;
mod usage;
use crate::execution::AttemptError;
pub use local::{DiagnosticsConfig, LogLevel};
pub(super) use local::{Fields, Link};
pub(crate) use local::{Sink, timestamp_us};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tracing::{Level, Span};

#[derive(Clone, Default)]
pub(super) struct Emitted(Arc<AtomicBool>);
impl Emitted {
    pub(super) fn observed(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
pub(super) fn operation(path: &str) -> &'static str {
    match path {
        "/v1/chat/completions" => "chat",
        "/v1/responses" => "responses",
        "/v1/messages" => "messages",
        path if path == "/v1/interactions" || path.starts_with("/v1/interactions/") => {
            "interactions"
        }
        "/v1/embeddings" => "embeddings",
        "/v1/decisions" | "/typesafe/v1/systemone" => "decision",
        "/v1/images/generations" | "/v1/images/edits" => "images",
        "/v1/audio/speech" => "speech",
        "/v1/audio/transcriptions" => "transcription",
        path if path == "/v1/files" || path.starts_with("/v1/files/") => "files",
        path if path == "/v1/morphiecore/videos" || path.starts_with("/v1/morphiecore/videos/") => {
            "video"
        }
        _ => "other",
    }
}
#[derive(Clone, Copy, Default, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(super) enum Stage {
    #[default]
    Admission,
    Prepare,
    Connect,
    ResponseHead,
    Intake,
    Terminal,
    Projection,
    Delivery,
    Complete,
    HttpResponse,
}
#[derive(Clone, Copy, Default)]
pub(super) enum Outcome {
    #[default]
    Error,
    Interrupted,
    Timeout,
    Shutdown,
    Complete,
}
struct Request {
    request_id: Option<Arc<str>>,
    agent_id: Option<Arc<str>>,
    operation: &'static str,
    public_model: Option<String>,
}
#[derive(Default)]
struct Attempt {
    provider: Option<String>,
    account: Option<String>,
    upstream_model: Option<String>,
    stage: Stage,
    status: Option<u16>,
    span: Option<Span>,
    link: Link,
    first_content: bool,
    terminal_validated: bool,
    finish_validated: bool,
    response_outcome: Option<&'static str>,
    failure_logged: bool,
}
#[derive(Default)]
struct Handoff {
    published: bool,
    first_handoff: bool,
    final_handoff: bool,
}
pub(super) struct Trace {
    pub(super) tasks: Option<tokio_util::task::TaskTracker>,
    pub(super) report: crate::execution::report::Report,
    pub(super) capture: Option<super::capture::Exchange>,
    pub(super) capture_attempt: usize,
    sink: Option<Sink>,
    outcome: Outcome,
    operation_span: Span,
    operation_link: Link,
    emitted: Option<Emitted>,
    sends: i64,
    request: Request,
    attempt: Attempt,
    handoff: Handoff,
    generation_usage: Option<Box<usage::Generation>>,
}
impl Trace {
    pub(super) fn routing_span(&self) -> Span {
        self.operation_span.clone()
    }

    pub(super) fn for_request(sink: Option<&Sink>, request: &axum::extract::Request) -> Self {
        let mut trace = Self::build(
            sink,
            request
                .extensions()
                .get::<super::ingress::correlation::RequestId>()
                .map(|id| id.0.clone()),
            request
                .extensions()
                .get::<super::ingress::auth::AuthenticatedAgent>()
                .map(|agent| agent.agent_id.clone()),
        );
        trace.capture = request
            .extensions()
            .get::<super::capture::Exchange>()
            .cloned();
        trace.tasks = request
            .extensions()
            .get::<tokio_util::task::TaskTracker>()
            .cloned();
        trace.emitted = request.extensions().get::<Emitted>().cloned();
        trace.request.operation = operation(request.uri().path());
        trace
            .operation_span
            .record("morphiecore.operation", trace.request.operation);
        trace
    }
    pub(super) fn embedded_decision(runtime: &crate::Runtime) -> Self {
        let mut trace = Self::build(
            runtime.diagnostics.as_ref(),
            runtime.request_ids.next().map(|id| id.0.clone()),
            None,
        );
        trace.request.operation = "decision";
        trace
            .operation_span
            .record("morphiecore.operation", "decision");
        trace
    }
    #[cfg(test)]
    pub(super) fn new(sink: Option<&Sink>) -> Self {
        Self::build(
            sink,
            super::ingress::correlation::RequestIds::new()
                .unwrap()
                .next()
                .map(|id| id.0.clone()),
            None,
        )
    }
    #[cfg(test)]
    pub(super) fn generation_trace(sink: Option<&Sink>) -> Self {
        Self::new(sink)
    }
    fn build(
        sink: Option<&Sink>,
        request_id: Option<Arc<str>>,
        agent_id: Option<Arc<str>>,
    ) -> Self {
        let operation_span = sink.map_or_else(Span::none, |sink| {
            tracing::dispatcher::with_default(&sink.dispatch(), || {
                tracing::info_span!(target: "morphiecore.operation", "gateway.operation",
                    request_id = request_id.as_deref(), "morphiecore.operation" = tracing::field::Empty,
                    "morphiecore.model" = tracing::field::Empty, "morphiecore.outcome" = tracing::field::Empty,
                    "morphiecore.send_attempts" = tracing::field::Empty, "error.type" = tracing::field::Empty)
            })
        });
        Self {
            tasks: None,
            report: Default::default(),
            capture: None,
            capture_attempt: 0,
            sink: sink.cloned(),
            operation_link: Sink::link(&operation_span),
            operation_span,
            outcome: Outcome::Interrupted,
            emitted: None,
            sends: 0,
            request: Request {
                request_id,
                agent_id,
                operation: "other",
                public_model: None,
            },
            attempt: Attempt::default(),
            handoff: Handoff::default(),
            generation_usage: None,
        }
    }
    pub(super) fn rejected(
        sink: &Sink,
        request_id: Option<&super::ingress::correlation::RequestId>,
        agent: &super::ingress::auth::AuthenticatedAgent,
        capture: Option<super::capture::Exchange>,
        operation: &'static str,
        code: &'static str,
        status: u16,
    ) {
        let mut trace = Self::build(
            Some(sink),
            request_id.map(|id| id.0.clone()),
            Some(agent.agent_id.clone()),
        );
        trace.capture = capture;
        trace.request.operation = operation;
        trace
            .operation_span
            .record("morphiecore.operation", operation);
        trace.attempt.stage = Stage::HttpResponse;
        trace.report.request_failure(code, status);
    }
    pub(super) fn begin_candidate(&mut self, ordinal: usize) {
        self.report.begin();
        if let Some(usage) = &mut self.generation_usage {
            usage.counts = None;
        }
        if let Some(capture) = &self.capture {
            capture.begin(ordinal);
        }
        self.capture_attempt = ordinal;
        let span = self.sink.as_ref().map(|sink| {
            tracing::dispatcher::with_default(&sink.dispatch(), || {
                tracing::info_span!(
                    target: "morphiecore.operation", parent: &self.operation_span, "gateway.attempt",
                    "morphiecore.attempt" = ordinal as i64,
                    "morphiecore.provider" = tracing::field::Empty,
                    "morphiecore.account" = tracing::field::Empty,
                    "morphiecore.upstream_model" = tracing::field::Empty,
                    "morphiecore.outcome" = tracing::field::Empty,
                    "morphiecore.retry.planned" = tracing::field::Empty,
                    "http.response.status_code" = tracing::field::Empty,
                    "error.type" = tracing::field::Empty
                )
            })
        });
        self.attempt = Attempt {
            stage: Stage::Prepare,
            link: span.as_ref().map(Sink::link).unwrap_or_default(),
            span,
            ..Default::default()
        };
    }
    pub(super) fn end_candidate(&mut self, fallback: Option<&'static str>, retry: bool) {
        if self.attempt.span.is_none() {
            return;
        }
        let failure = self
            .failure_code()
            .or(fallback.filter(|code| *code != "interrupted"));
        let cancelled = self.cancelled_only();
        let outcome = if !cancelled && failure.is_some() {
            "failed"
        } else if matches!(self.outcome, Outcome::Shutdown) {
            "shutdown"
        } else if cancelled {
            "cancelled"
        } else if fallback == Some("interrupted") {
            "interrupted"
        } else {
            "complete"
        };
        if let Some(code) = failure
            && !cancelled
        {
            self.current_span().record("error.type", code);
            self.emit_failure(code, retry);
        }
        let span = self.attempt.span.take().expect("active attempt");
        span.record("morphiecore.outcome", outcome);
        span.record("morphiecore.retry.planned", retry);
        if let Some(sink) = &self.sink
            && sink.milestones_enabled()
        {
            let mut fields = self.attributes();
            fields.extend([
                ("outcome", Value::from(outcome)),
                ("retry.planned", Value::from(retry)),
            ]);
            sink.milestone("gateway.attempt.finished", self.attempt.link, fields);
        }
        local::close_span(span);
    }
    fn current_span(&self) -> &Span {
        self.attempt.span.as_ref().unwrap_or(&self.operation_span)
    }
    fn current_link(&self) -> Link {
        if self.attempt.span.is_some() {
            self.attempt.link
        } else {
            self.operation_link
        }
    }
    fn milestone(&self, name: &'static str) {
        if let Some(sink) = &self.sink
            && sink.milestones_enabled()
        {
            let mut fields = Vec::new();
            if self.capture_attempt != 0 {
                fields.push(("attempt", Value::from(self.capture_attempt)));
            }
            if let Some(id) = &self.request.request_id {
                fields.push(("request_id", Value::from(id.as_ref())));
            }
            sink.milestone(name, self.current_link(), fields);
        }
    }
    fn operation_event(&self, name: &'static str, fields: impl FnOnce() -> Fields) {
        if let Some(sink) = &self.sink
            && sink.enabled(Level::INFO)
        {
            let mut fields = fields();
            if let Some(id) = &self.request.request_id
                && !fields.iter().any(|(key, _)| *key == "request_id")
            {
                fields.push(("request_id", Value::from(id.as_ref())));
            }
            sink.emit(name, Level::INFO, self.operation_link, fields, Value::Null);
        }
    }
    fn cancelled_only(&self) -> bool {
        self.report.attempt().source_failure.is_none()
            && matches!(
                self.report.cause().map(|f| f.cause),
                Some(AttemptError::Delivery(
                    crate::execution::attempt::DeliveryReason::BodyConsumerClosed
                ))
            )
    }
    fn failure_code(&self) -> Option<&'static str> {
        let source = self.report.attempt().source_failure;
        source
            .filter(|s| s.kind != crate::protocol::failure::SourceFailureKind::Other)
            .map(|s| crate::execution::failure::source_code(&s.kind))
            .or_else(|| self.report.cause().map(|f| f.cause.code()))
            .or_else(|| source.map(|s| crate::execution::failure::source_code(&s.kind)))
    }
    pub(super) fn agent_id(&self) -> Option<&str> {
        self.request.agent_id.as_deref()
    }
    pub(super) fn executor(&mut self, provider: &str) {
        if self.sink.is_none() {
            return;
        }
        self.attempt.provider = Some(provider.to_owned());
        self.current_span().record("morphiecore.provider", provider);
    }
    pub(super) fn named_account(&mut self, account: Option<&str>) {
        self.attempt.account = self.sink.as_ref().and(account).map(str::to_owned);
        if let Some(account) = account {
            self.current_span().record("morphiecore.account", account);
        }
    }
    pub(super) fn models(&mut self, public: &str, upstream: &str) {
        self.request.public_model = self.sink.as_ref().map(|_| public.to_owned());
        self.attempt.upstream_model = self.sink.as_ref().map(|_| upstream.to_owned());
        self.operation_span.record("morphiecore.model", public);
        self.current_span()
            .record("morphiecore.upstream_model", upstream);
    }
    pub(super) fn generation(&mut self, public: &str, client: crate::protocol::ClientProtocol) {
        self.request.public_model = self.sink.as_ref().map(|_| public.to_owned());
        self.request.operation = match client {
            crate::protocol::ClientProtocol::Chat => "chat",
            crate::protocol::ClientProtocol::Responses => "responses",
            crate::protocol::ClientProtocol::Messages => "messages",
            crate::protocol::ClientProtocol::Interactions => "interactions",
        };
        self.operation_span
            .record("morphiecore.operation", self.request.operation);
        self.operation_span.record("morphiecore.model", public);
    }
    pub(super) fn generation_session(
        &mut self,
        conversation: &crate::semantic::context::ConversationContext,
    ) {
        if let Some(key) = self.sink.as_ref().and_then(Sink::usage_key)
            && let Some(agent) = self.agent_id()
        {
            self.generation_usage =
                Some(Box::new(usage::Generation::new(key, agent, conversation)));
        }
    }
    pub(super) fn generation_usage(
        &mut self,
        response: &crate::semantic::task::generation::GenerationResponse,
    ) {
        if let Some(usage) = &mut self.generation_usage {
            usage.counts = response.usage();
        }
    }
    pub(super) fn planning_failure(&mut self, cause: &crate::execution::plan::PlanError) {
        use crate::execution::plan::{PlanError, RejectionReason};
        let reasons: Vec<_> = match cause {
            PlanError::CandidateRejected(reason) => vec![reason],
            PlanError::NoCandidate { rejections } => rejections.iter().map(|r| &r.reason).collect(),
            _ => vec![],
        };
        for (index, reason) in reasons.into_iter().enumerate() {
            if index == 0
                && let RejectionReason::Conversion(failure) = reason
            {
                self.report.failure(
                    failure.boundary,
                    &AttemptError::Conversion(failure.as_ref().clone()),
                );
            }
            self.operation_event("gateway.candidate.rejected", || {
                vec![
                    ("morphiecore.rejection.index", Value::from(index)),
                    ("error.type", Value::from(reason.code())),
                ]
            });
        }
    }
    pub(super) fn stage(&mut self, stage: Stage) {
        // A failure location, not a duration interval or per-chunk event.
        self.attempt.stage = stage;
    }
    pub(super) fn outcome(&mut self, outcome: Outcome) {
        self.outcome = outcome;
    }
    pub(super) fn head(&mut self, status: u16) {
        self.attempt.status = Some(status);
        self.current_span()
            .record("http.response.status_code", status as i64);
        self.milestone("gateway.upstream.headers");
    }
    pub(super) fn sent(&mut self) {
        self.sends = self.sends.saturating_add(1);
        self.milestone("gateway.upstream.sent");
    }
    pub(super) fn terminal_validated(&mut self) {
        if !self.attempt.terminal_validated {
            self.attempt.terminal_validated = true;
            self.milestone("gateway.upstream.terminal");
        }
    }
    pub(super) fn projected_content(&mut self, ready: bool) {
        if ready && !self.attempt.first_content {
            self.attempt.first_content = true;
            self.milestone("gateway.client.first_projected_content");
        }
    }
    pub(super) fn finish_validated(&mut self) {
        self.attempt.finish_validated = true;
        self.milestone("gateway.upstream.eof");
    }
    pub(super) fn response_outcome(&mut self, outcome: crate::semantic::task::generation::Outcome) {
        use crate::semantic::task::generation::Outcome;
        self.attempt.response_outcome = Some(match outcome {
            Outcome::Completed => "completed",
            Outcome::Incomplete => "incomplete",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
        });
    }
    pub(super) fn publishing(&mut self) {
        if !self.handoff.published {
            self.handoff.published = true;
            self.milestone("gateway.client.published");
        }
    }
    pub(super) fn handoff(&mut self, final_frame: bool) {
        if !self.handoff.first_handoff {
            self.handoff.first_handoff = true;
            self.milestone("gateway.client.first_handoff");
        }
        if final_frame {
            self.handoff.final_handoff = true;
            self.milestone("gateway.client.final_handoff");
        }
    }
    pub(super) fn decode_failure(
        &mut self,
        error: &AttemptError,
        attempt: &crate::execution::Attempt,
    ) {
        use crate::protocol::conversion::generation::ConversionBoundary;
        let boundary = if matches!(error, AttemptError::Sse(_)) {
            ConversionBoundary::EventDecode
        } else {
            ConversionBoundary::ResponseDecode
        };
        self.report
            .failure_with_context(Some(boundary), error, attempt.decode_failure());
    }
    pub(super) fn decode_error(&mut self, error: &AttemptError) {
        use crate::protocol::conversion::generation::ConversionBoundary;
        let boundary = if matches!(error, AttemptError::Sse(_)) {
            ConversionBoundary::EventDecode
        } else {
            ConversionBoundary::ResponseDecode
        };
        self.report.failure(Some(boundary), error);
    }
    pub(super) fn projection_error(
        &mut self,
        boundary: crate::protocol::conversion::generation::ConversionBoundary,
        error: &AttemptError,
    ) {
        self.report.failure(Some(boundary), error);
    }
    fn attributes(&self) -> Fields {
        let mut attributes = vec![
            ("operation", Value::from(self.request.operation)),
            ("send_attempts", Value::from(self.sends)),
            (
                "upstream.terminal_validated",
                Value::from(self.attempt.terminal_validated),
            ),
            (
                "upstream.finish_validated",
                Value::from(self.attempt.finish_validated),
            ),
            ("client.published", Value::from(self.handoff.published)),
            (
                "client.handoff_complete",
                Value::from(self.handoff.final_handoff),
            ),
        ];
        for (name, value) in [
            ("request_id", self.request.request_id.as_deref()),
            ("agent_id", self.request.agent_id.as_deref()),
            ("provider", self.attempt.provider.as_deref()),
            ("account", self.attempt.account.as_deref()),
            ("model", self.request.public_model.as_deref()),
            ("upstream_model", self.attempt.upstream_model.as_deref()),
        ] {
            if let Some(value) = value {
                attributes.push((name, Value::from(value)));
            }
        }
        if self.capture_attempt > 0 {
            attributes.push(("attempt", Value::from(self.capture_attempt as i64)));
        }
        if let Some(outcome) = self.attempt.response_outcome {
            attributes.push(("response.outcome", Value::from(outcome)));
        }
        if let Some(status) = self.attempt.status {
            attributes.push(("http.response.status_code", Value::from(status as i64)));
        }
        if let Some((_, status)) = self.report.request_error() {
            attributes.push(("gateway.error.status_code", Value::from(status as i64)));
        }
        attributes
    }
    fn emit_failure(&mut self, code: &'static str, retry: bool) {
        use crate::protocol::conversion::generation::ConversionBoundary as Boundary;
        self.attempt.failure_logged = true;
        let Some(sink) = &self.sink else {
            return;
        };
        let attempt = self.report.attempt();
        let source = attempt.source_failure;
        let cause = self.report.cause();
        let decode = cause
            .as_ref()
            .and_then(|f| f.decode)
            .or_else(|| attempt.handling_failure.as_ref().and_then(|f| f.decode));
        let stage = if source.is_some() {
            Stage::Intake
        } else {
            match cause.as_ref().and_then(|f| f.boundary) {
                Some(Boundary::RequestDecode) => Stage::Admission,
                Some(Boundary::RequestProject | Boundary::RequestEncode) => Stage::Prepare,
                Some(Boundary::ResponseDecode | Boundary::EventDecode) => Stage::Intake,
                Some(
                    Boundary::ResponseProject
                    | Boundary::ResponseEncode
                    | Boundary::EventProject
                    | Boundary::EventEncode,
                ) => Stage::Projection,
                None => self.attempt.stage,
            }
        };
        let status = source
            .and_then(|s| s.status_hint)
            .map(|s| s.get())
            .or(self.attempt.status)
            .or(self.report.request_error().map(|(_, s)| s));
        let severity = if retry || status.is_some_and(|s| (400..500).contains(&s)) {
            Level::WARN
        } else {
            Level::ERROR
        };
        if !sink.enabled(severity) {
            return;
        }
        if let Some(emitted) = &self.emitted {
            emitted.0.store(true, Ordering::Relaxed);
        }
        let mut attributes = self.attributes();
        attributes.extend([
            ("error.type", Value::from(code)),
            ("stage", Value::from(<&'static str>::from(stage))),
            ("retry.planned", Value::from(retry)),
        ]);
        if let Some(failure) = cause {
            if let Some(boundary) = failure.boundary {
                attributes.push((
                    "conversion.boundary",
                    Value::from(
                        serde_json::to_value(boundary)
                            .expect("closed boundary")
                            .as_str()
                            .expect("boundary label")
                            .to_owned(),
                    ),
                ));
            }
            if let Some(crate::protocol::CodecError::Unsupported(
                crate::protocol::failure::CarrierReason::ToolConstraint {
                    declaration,
                    constraint,
                },
            )) = failure.cause.codec()
            {
                attributes.push(("tool.declaration_index", Value::from(*declaration as i64)));
                attributes.push((
                    "tool.constraint",
                    Value::from(<&'static str>::from(*constraint)),
                ));
            }
        }
        if let Some(failure) = &attempt.handling_failure {
            attributes.push(("handling.error.type", Value::from(failure.cause.code())));
        }
        if let Some(context) = decode {
            attributes.push(("decode.operation", Value::from(context.operation)));
            if let Some(event) = context.last_event {
                attributes.push(("source.last_event.type", Value::from(event.kind)));
                attributes.push((
                    "source.last_event.ordinal",
                    Value::from(event.ordinal as i64),
                ));
                if let Some(sequence) = event.sequence.and_then(|s| i64::try_from(s).ok()) {
                    attributes.push(("source.last_event.sequence", Value::from(sequence)));
                }
            }
        }
        let link = self.current_link();
        let body = if let Some(capture) = &self.capture {
            capture.followup(sink.clone(), link.root(), attributes.clone(), severity);
            capture.context()
        } else {
            Value::Null
        };
        sink.emit("gateway.failure", severity, link, attributes, body);
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        if self.sink.is_none() {
            return;
        }
        self.end_candidate(Some("interrupted"), false);
        if !self.attempt.failure_logged
            && !self.cancelled_only()
            && !matches!(self.outcome, Outcome::Shutdown)
            && let Some(code) = self
                .failure_code()
                .or(self.report.request_error().map(|(code, _)| code))
                .or(matches!(self.outcome, Outcome::Error | Outcome::Timeout)
                    .then_some("gateway.request_failed"))
        {
            self.emit_failure(code, false);
        }
        let outcome = if self.cancelled_only() {
            "cancelled"
        } else if matches!(self.outcome, Outcome::Shutdown) {
            "shutdown"
        } else if matches!(self.outcome, Outcome::Timeout) {
            "timeout"
        } else if self.failure_code().is_some() || self.report.request_error().is_some() {
            "failed"
        } else {
            match self.outcome {
                Outcome::Complete => "complete",
                Outcome::Error => "failed",
                Outcome::Interrupted => "interrupted",
                Outcome::Timeout => "timeout",
                Outcome::Shutdown => "shutdown",
            }
        };
        self.operation_span.record("morphiecore.outcome", outcome);
        self.operation_span
            .record("morphiecore.send_attempts", self.sends);
        if matches!(outcome, "failed" | "timeout") {
            let code = self
                .failure_code()
                .or(self.report.request_error().map(|(code, _)| code))
                .unwrap_or("gateway.request_failed");
            self.operation_span.record("error.type", code);
        }
        self.operation_event("gateway.operation.finished", || {
            let mut fields = vec![
                ("morphiecore.operation", json!(self.request.operation)),
                ("morphiecore.outcome", json!(outcome)),
                ("morphiecore.send_attempts", json!(self.sends)),
                (
                    "morphiecore.upstream.terminal_validated",
                    json!(self.attempt.terminal_validated),
                ),
                (
                    "morphiecore.upstream.finish_validated",
                    json!(self.attempt.finish_validated),
                ),
                (
                    "morphiecore.client.published",
                    json!(self.handoff.published),
                ),
                (
                    "morphiecore.client.handoff_complete",
                    json!(self.handoff.final_handoff),
                ),
            ];
            if let Some(model) = &self.request.public_model {
                fields.push(("morphiecore.model", json!(model)));
            }
            if let Some(outcome) = self.attempt.response_outcome {
                fields.push(("morphiecore.response.outcome", json!(outcome)));
            }
            if let Some(usage) = &self.generation_usage {
                usage.append(&mut fields);
                for (name, value) in [
                    ("agent_id", self.agent_id()),
                    ("provider", self.attempt.provider.as_deref()),
                    ("account", self.attempt.account.as_deref()),
                    ("upstream_model", self.attempt.upstream_model.as_deref()),
                ] {
                    if let Some(value) = value {
                        fields.push((name, Value::from(value)));
                    }
                }
            }
            fields
        });
        local::close_span(std::mem::replace(&mut self.operation_span, Span::none()));
    }
}
#[cfg(test)]
mod tests;
