use super::*;
use crate::{
    execution::Attempt,
    protocol::{
        openai::{Dialect, GenerationApi, GenerationCodec},
        stream::SseLimits,
    },
};
use crate::{
    execution::attempt::DeliveryReason,
    protocol::failure::{RecognitionBasis, SourceFailureEvidence},
};
fn attribute(record: &Value, name: &str) -> Option<Value> {
    record["attributes"].get(name).cloned()
}
#[test]
fn recovered_attempt_is_warn_without_a_success_archive_or_duplicate_failure() {
    let (sink, exporter) = Sink::memory_at(LogLevel::Warn);
    let mut trace = Trace::new(Some(&sink));
    trace.begin_candidate(1);
    trace.sent();
    trace.head(503);
    trace.executor("synthetic");
    trace.named_account(Some("primary"));
    trace.end_candidate(Some("gateway.upstream"), true);
    trace.begin_candidate(2);
    trace.sent();
    trace.head(200);
    trace.end_candidate(None, false);
    trace.outcome(Outcome::Complete);
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["level"], "WARN");
    assert_eq!(attribute(&logs[0], "retry.planned"), Some(true.into()));
    assert_eq!(attribute(&logs[0], "attempt"), Some(1i64.into()));
    assert_eq!(attribute(&logs[0], "account"), Some("primary".into()));
    let spans = exporter.spans();
    let attempts: Vec<_> = spans
        .iter()
        .filter(|span| span["name"] == "gateway.attempt")
        .collect();
    let operation = spans
        .iter()
        .find(|span| span["name"] == "gateway.operation")
        .unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["attributes"]["error.type"], "gateway.upstream");
    assert!(attempts[1]["attributes"]["error.type"].is_null());
    assert!(operation["attributes"]["error.type"].is_null());
    assert_eq!(attempts[0]["parent_span_id"], operation["span_id"]);
    assert_eq!(attempts[1]["parent_span_id"], operation["span_id"]);
    assert_eq!(logs[0]["span_id"], attempts[0]["span_id"]);
    assert_eq!(logs[0]["trace_id"], operation["trace_id"]);
}
#[test]
fn failed_task_inside_http_success_preserves_source_through_consumer_cancellation() {
    let (sink, exporter) = Sink::memory();
    let mut trace = Trace::new(Some(&sink));
    trace.begin_candidate(1);
    trace.head(200);
    trace.report.source_failure(SourceFailureEvidence::envelope(
        429,
        RecognitionBasis::EnvelopeType,
        None,
        Some("rate_limit_error"),
        Some("synthetic-private-message"),
    ));
    trace.report.failure(
        None,
        &AttemptError::Delivery(DeliveryReason::BodyConsumerClosed),
    );
    trace.stage(Stage::Delivery);
    trace.end_candidate(None, false);
    trace.outcome(Outcome::Complete);
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["level"], "WARN");
    assert_eq!(
        attribute(&logs[0], "error.type"),
        Some("source.rate_limit".into())
    );
    assert_eq!(attribute(&logs[0], "stage"), Some("intake".into()));
    assert_eq!(
        attribute(&logs[0], "http.response.status_code"),
        Some(200i64.into())
    );
    assert!(!format!("{:?}", logs[0]["body"]).contains("synthetic-private-message"));
}
#[test]
fn consumer_close_alone_is_not_a_system_failure() {
    let (sink, exporter) = Sink::memory_at(LogLevel::Warn);
    let mut trace = Trace::new(Some(&sink));
    trace.begin_candidate(1);
    trace.report.failure(
        None,
        &AttemptError::Delivery(DeliveryReason::BodyConsumerClosed),
    );
    trace.outcome(Outcome::Error);
    drop(trace);
    assert!(exporter.logs().is_empty());
    let spans = exporter.spans();
    assert_eq!(spans.len(), 2);
    for span in spans {
        assert!(span["attributes"]["error.type"].is_null());
        assert_eq!(span["attributes"]["morphiecore.outcome"], "cancelled");
    }
}
#[test]
fn span_milestones_are_bounded_and_separate_terminal_eof_and_handoff() {
    let (sink, exporter) = Sink::memory_at(LogLevel::Info);
    let mut trace = Trace::new(Some(&sink));
    trace.generation("public", crate::protocol::ClientProtocol::Responses);
    trace.begin_candidate(1);
    trace.sent();
    trace.head(200);
    for _ in 0..1000 {
        trace.stage(Stage::Intake);
        trace.stage(Stage::Projection);
        trace.stage(Stage::Delivery);
    }
    for _ in 0..1000 {
        trace.terminal_validated();
    }
    trace.finish_validated();
    for _ in 0..1000 {
        trace.publishing();
        trace.handoff(false);
    }
    trace.handoff(true);
    trace.outcome(Outcome::Complete);
    trace.end_candidate(None, false);
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    let spans = exporter.spans();
    let attempt = spans
        .iter()
        .find(|span| span["name"] == "gateway.attempt")
        .unwrap();
    let milestones = exporter.milestones();
    let events: Vec<_> = milestones
        .iter()
        .filter(|event| event["span_id"] == attempt["span_id"])
        .map(|event| event["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        events,
        [
            "gateway.upstream.sent",
            "gateway.upstream.headers",
            "gateway.upstream.terminal",
            "gateway.upstream.eof",
            "gateway.client.published",
            "gateway.client.first_handoff",
            "gateway.client.final_handoff",
            "gateway.attempt.finished",
        ]
    );
    let operation = spans
        .iter()
        .find(|span| span["name"] == "gateway.operation")
        .unwrap();
    assert_eq!(attempt["parent_span_id"], operation["span_id"]);
    let summary = &logs[0];
    assert_eq!(summary["name"], "gateway.operation.finished");
    assert_eq!(summary["span_id"], operation["span_id"]);
    assert_eq!(summary["level"], "INFO");
    assert_eq!(
        attribute(summary, "morphiecore.outcome"),
        Some("complete".into())
    );
    assert_eq!(
        attribute(summary, "morphiecore.send_attempts"),
        Some(1i64.into())
    );
    assert_eq!(
        attribute(summary, "morphiecore.client.handoff_complete"),
        Some(true.into())
    );
}

#[test]
fn info_level_emits_cancelled_summary_without_promoting_cancellation_to_failure() {
    let (sink, exporter) = Sink::memory_at(LogLevel::Info);
    let mut trace = Trace::new(Some(&sink));
    trace.generation("public", crate::protocol::ClientProtocol::Responses);
    trace.stage(Stage::Intake);
    trace.report.failure(
        None,
        &AttemptError::Delivery(DeliveryReason::BodyConsumerClosed),
    );
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["level"], "INFO");
    assert_eq!(
        attribute(&logs[0], "morphiecore.outcome"),
        Some("cancelled".into())
    );
}

#[test]
fn failed_terminal_snapshot_keeps_source_context_after_cancellation() {
    let mut events = morphiecore_test_support::responses_profile::events(2);
    let mut terminal = events.pop().unwrap();
    terminal["response"]["output"] = serde_json::json!([]);
    let mut attempt = Attempt::new(
        GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
        1 << 20,
        SseLimits::default(),
    );
    attempt.begin(200, "text/event-stream").unwrap();
    for event in events {
        attempt
            .push(format!("data: {event}\n\n").as_bytes())
            .unwrap();
    }
    let error = attempt
        .push(format!("data: {terminal}\n\n").as_bytes())
        .unwrap_err();
    let (sink, exporter) = Sink::memory();
    let mut trace = Trace::new(Some(&sink));
    trace.begin_candidate(1);
    trace.head(200);
    trace.decode_failure(&error, &attempt);
    let context = attempt.decode_failure();
    attempt.cancel();
    assert_eq!(attempt.decode_failure(), context);
    trace.report.failure(
        None,
        &AttemptError::Delivery(DeliveryReason::BodyConsumerClosed),
    );
    drop(trace);
    let logs = exporter.logs();
    let record = &logs[0];
    assert_eq!(
        attribute(record, "error.type"),
        Some("codec.invalid.snapshot_shape".into())
    );
    assert_eq!(attribute(record, "decode.operation"), Some("push".into()));
    assert_eq!(
        attribute(record, "source.last_event.type"),
        Some("response.completed".into())
    );
    assert_eq!(
        attribute(record, "source.last_event.sequence"),
        Some(terminal["sequence_number"].as_i64().unwrap().into())
    );
}

#[test]
fn missing_terminal_is_a_finish_failure_not_a_failure_of_the_last_valid_frame() {
    let mut events = morphiecore_test_support::responses_profile::events(2);
    events.pop();
    let mut attempt = Attempt::new(
        GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
        1 << 20,
        SseLimits::default(),
    );
    attempt.begin(200, "text/event-stream").unwrap();
    for event in events {
        attempt
            .push(format!("data: {event}\n\n").as_bytes())
            .unwrap();
    }
    let error = attempt.finish().unwrap_err();
    let (sink, exporter) = Sink::memory();
    let mut trace = Trace::new(Some(&sink));
    trace.decode_failure(&error, &attempt);
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(
        attribute(&logs[0], "decode.operation"),
        Some("finish".into())
    );
    assert_eq!(
        attribute(&logs[0], "source.last_event.type"),
        Some("response.output_item.done".into())
    );
    assert_eq!(
        attribute(&logs[0], "upstream.finish_validated"),
        Some(false.into())
    );
}

#[test]
fn preflight_names_the_incompatible_declaration_without_exporting_private_schema() {
    use crate::protocol::{
        CodecError, ConversionFailure,
        conversion::generation::ConversionBoundary,
        failure::{CarrierReason, ToolConstraint},
    };
    let client = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let input = serde_json::json!({"model":"public","input":"synthetic-private-input",
        "tools":[
            {"type":"function","name":"synthetic-private-first","strict":true,"parameters":{
                "type":"object","properties":{},"additionalProperties":false}},
            {"type":"function","name":"synthetic-private-second","strict":false,"parameters":{
                "type":"object","properties":{"synthetic-private-property":{"type":"string","minLength":1}},
                "additionalProperties":false}}]});
    let request = client
        .decode_request(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let target = crate::protocol::native::ReplayTarget::new("synthetic", "model").unwrap();
    let error = crate::protocol::google::interactions::encode_generation_request(
        &request.task.semantic,
        &request.task.fidelity,
        &target,
    )
    .unwrap_err();
    assert_eq!(
        error,
        CodecError::Unsupported(CarrierReason::ToolConstraint {
            declaration: 1,
            constraint: ToolConstraint::MinLength,
        })
    );
    let (sink, exporter) = Sink::memory();
    let mut trace = Trace::new(Some(&sink));
    trace.generation("public", crate::protocol::ClientProtocol::Responses);
    trace.planning_failure(&crate::execution::plan::PlanError::CandidateRejected(
        crate::execution::plan::RejectionReason::Conversion(Box::new(
            ConversionFailure::from(error).at(ConversionBoundary::RequestEncode),
        )),
    ));
    trace
        .report
        .request_failure("codec.unsupported.tool_constraint", 400);
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    let record = &logs[0];
    assert_eq!(attribute(record, "model"), Some("public".into()));
    assert_eq!(attribute(record, "operation"), Some("responses".into()));
    assert_eq!(
        attribute(record, "tool.declaration_index"),
        Some(1i64.into())
    );
    assert_eq!(
        attribute(record, "tool.constraint"),
        Some("min_length".into())
    );
    assert_eq!(
        attribute(record, "gateway.error.status_code"),
        Some(400i64.into())
    );
    assert_eq!(attribute(record, "send_attempts"), Some(0i64.into()));
    assert!(attribute(record, "attempt").is_none());
    assert!(attribute(record, "http.response.status_code").is_none());
    assert!(!format!("{logs:?}").contains("synthetic-private"));
}

#[test]
fn source_failure_keeps_primary_class_and_later_decode_context() {
    let mut events = morphiecore_test_support::responses_profile::events(2);
    let terminal = events.last_mut().unwrap();
    terminal["type"] = serde_json::json!("response.failed");
    terminal["response"]["status"] = serde_json::json!("failed");
    terminal["response"]["error"] = serde_json::json!({
        "code":"rate_limit_exceeded","message":"synthetic-private-source-error"
    });
    let mut attempt = Attempt::new(
        GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
        1 << 20,
        SseLimits::default(),
    );
    attempt.begin(200, "text/event-stream").unwrap();
    for event in events {
        attempt
            .push(format!("data: {event}\n\n").as_bytes())
            .unwrap();
    }
    let source = attempt.reported_failure().unwrap();
    let (_, source) = crate::ApiError::interpret_source("openai", 429, source, None, false);
    let (sink, exporter) = Sink::memory();
    let mut trace = Trace::new(Some(&sink));
    trace.begin_candidate(1);
    trace.head(200);
    trace.report.source_failure(source);
    let error = attempt.push(b"data: {not-json}\n\n").unwrap_err();
    trace.decode_failure(&error, &attempt);
    attempt.cancel();
    trace.report.failure(
        None,
        &AttemptError::Delivery(DeliveryReason::BodyConsumerClosed),
    );
    drop(trace);
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    let record = &logs[0];
    assert_eq!(
        attribute(record, "error.type"),
        Some("source.rate_limit".into())
    );
    assert_eq!(
        attribute(record, "handling.error.type"),
        Some("codec.invalid.json".into())
    );
    assert_eq!(attribute(record, "decode.operation"), Some("push".into()));
    assert_eq!(
        attribute(record, "source.last_event.type"),
        Some("missing".into())
    );
    assert!(!format!("{logs:?}").contains("synthetic-private"));
}
