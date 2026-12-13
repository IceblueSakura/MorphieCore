//! Delivery owner tests use an instrumented HTTP body, not a second Router.
#[path = "recovery_tests.rs"]
mod recovery;
use super::*;
use crate::{
    BoundCandidate, BoundEntry,
    generation::exchange::{Upstreams, produce_chain, respond_source},
    protocol::{ClientProtocol, GenerationRequestEnvelope as Request, openai::GenerationApi},
    tests::{responses_wire, support::gateway},
};
use futures_util::StreamExt;
use std::{sync::atomic::AtomicUsize, time::Duration};
#[allow(clippy::too_many_arguments)]
async fn respond(
    entry: Arc<BoundEntry>,
    candidate: Arc<crate::BoundCandidate>,
    request: Request,
    upstream: reqwest::Response,
    limits: &Limits,
    deadline: Instant,
    shutdown: tokio_util::sync::CancellationToken,
    permit: OwnedSemaphorePermit,
    trace: Trace,
) -> Result<Response, ApiError> {
    respond_source(
        entry,
        request,
        Upstreams::Observed {
            runtime: None,
            candidate,
            response: upstream,
        },
        limits.clone(),
        deadline,
        shutdown,
        permit,
        trace,
    )
    .await
}
use morphiecore_test_support::chat_profile as wire;
struct Tracked {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
    reads: Arc<AtomicUsize>,
    dropped: Option<oneshot::Sender<()>>,
}
impl Stream for Tracked {
    type Item = Result<Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let result = self.rx.poll_recv(cx);
        if matches!(&result, Poll::Ready(Some(Ok(_)))) {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        result
    }
}
impl Drop for Tracked {
    fn drop(&mut self) {
        if let Some(done) = self.dropped.take() {
            let _ = done.send(());
        }
    }
}
type UpstreamProbe = (
    mpsc::Sender<Result<Bytes, std::io::Error>>,
    reqwest::Response,
    oneshot::Receiver<()>,
    Arc<AtomicUsize>,
);
fn upstream(status: u16, media: &str) -> UpstreamProbe {
    let (tx, rx) = mpsc::channel(2);
    let (done, dropped) = oneshot::channel();
    let reads = Arc::new(AtomicUsize::new(0));
    let body = reqwest::Body::wrap_stream(Tracked {
        rx,
        reads: reads.clone(),
        dropped: Some(done),
    });
    let response = reqwest::Response::from(
        axum::http::Response::builder()
            .status(status)
            .header("content-type", media)
            .body(body)
            .unwrap(),
    );
    (tx, response, dropped, reads)
}
fn frames() -> Vec<Bytes> {
    wire::events(2)
        .iter()
        .map(|v| Bytes::from(format!("data: {v}\n\n")))
        .collect()
}
#[tokio::test]
async fn cancellation_before_final_queue_allows_only_error_termination() {
    let (tx, mut rx) = mpsc::channel(1);
    let status = Arc::new(Status::default());
    let state = status.clone();
    let worker = tokio::spawn(async move {
        let lane = Lane {
            tx: &tx,
            state: &state,
        };
        let mut trace = Trace::generation_trace(None);
        send_frame(&lane, Bytes::from_static(b"prefix"), &mut trace)
            .await
            .unwrap();
        if send_final_frame(&lane, Bytes::from_static(b"success"), &mut trace)
            .await
            .is_err()
        {
            assert_eq!(state.failure_prefix().unwrap().frames, 1);
            send_chunk(
                &lane,
                Bytes::from_static(b"failure"),
                None,
                FrameEnd::Error,
                &mut trace,
            )
            .await
            .unwrap();
        }
    });
    let first = rx.recv().await.unwrap();
    let mut output = Output {
        report: Default::default(),
        first: Some(first),
        rx,
        status: status.clone(),
        abort: worker.abort_handle(),
        ended: false,
    };
    assert_eq!(output.next().await.unwrap().unwrap(), "prefix");
    // Current-thread runtime: cancel before the producer resumes from the prefix ACK.
    assert!(status.cancel());
    status.expire(ApiError::shutdown());
    assert_eq!(output.next().await.unwrap().unwrap(), "failure");
    worker.await.unwrap();
}

#[tokio::test]
async fn revoking_the_queued_final_frame_prevents_ack_even_with_a_live_sender() {
    let (tx, mut rx) = mpsc::channel(1);
    let status = Arc::new(Status::default());
    let state = status.clone();
    let worker = tokio::spawn(async move {
        let lane = Lane {
            tx: &tx,
            state: &state,
        };
        let mut trace = Trace::generation_trace(None);
        send_final_frame(&lane, Bytes::from_static(b"success"), &mut trace).await
    });
    let first = rx.recv().await.unwrap();
    let mut output = Output {
        report: Default::default(),
        first: Some(first),
        rx,
        status: status.clone(),
        abort: worker.abort_handle(),
        ended: false,
    };
    // A deadline can revoke delivery before expiry drops the producer's ACK receiver.
    assert!(status.cancel());
    assert!(output.next().await.unwrap().is_err());
    assert!(worker.await.unwrap().is_err());
    assert!(matches!(
        status.handoff.lock().unwrap().final_frame,
        FinalHandoff::Revoked
    ));
}

#[tokio::test]
async fn sender_loss_without_a_producer_result_is_not_clean_eof() {
    let (tx, rx) = mpsc::channel(1);
    let worker = tokio::spawn(async move {
        let _sender = tx;
        std::future::pending::<()>().await;
    });
    let mut output = Output {
        report: Default::default(),
        first: None,
        rx,
        status: Arc::default(),
        abort: worker.abort_handle(),
        ended: false,
    };
    assert!(futures_util::poll!(output.next()).is_pending());
    worker.abort();
    assert!(bounded(output.next()).await.unwrap().is_err());
    assert!(output.next().await.is_none());
    assert!(worker.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn expiry_frames_the_accepted_prefix_without_waiting_for_producer_ack_poll() {
    let (tx, rx) = mpsc::channel(2);
    let status = Arc::new(Status::default());
    let worker = tokio::spawn(std::future::pending::<()>());
    let chunk = |bytes, end| {
        let (ack, seen) = oneshot::channel();
        (
            Chunk {
                bytes: Bytes::from_static(bytes),
                ack,
                end,
                audio_content_type: None,
            },
            seen,
        )
    };
    let (first, seen) = chunk(b"prefix", FrameEnd::None);
    let mut output = Output {
        report: Default::default(),
        first: Some(first),
        rx,
        status: status.clone(),
        abort: worker.abort_handle(),
        ended: false,
    };
    assert_eq!(output.next().await.unwrap().unwrap(), "prefix");
    // Expire before the sender ever polls its ack. A second queued frame
    // instead loses its receiver before the body accepts it.
    drop(seen);
    status.expire(ApiError::timeout());
    let (abandoned, seen) = chunk(b"abandoned", FrameEnd::None);
    drop(seen);
    tx.send(abandoned).await.unwrap();
    assert_eq!(
        status.failure_prefix().unwrap(),
        StreamPrefix {
            frames: 1,
            bytes: 6
        }
    );
    let (failure, seen) = chunk(b"failure", FrameEnd::Error);
    tx.send(failure).await.unwrap();
    assert_eq!(output.next().await.unwrap().unwrap(), "failure");
    drop(seen);
    assert!(status.failure_prefix().is_none());
    status.result.set(Err(ApiError::timeout())).unwrap();
    drop(tx);
    assert!(output.next().await.is_none());
    drop(output);
    assert!(worker.await.unwrap_err().is_cancelled());
}
async fn response(
    gate: &crate::Gateway,
    upstream: reqwest::Response,
    stream: bool,
    deadline: Instant,
) -> Result<Response, ApiError> {
    let entry = gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )]
        .clone();
    let request=entry.client.as_openai().unwrap().0.decode_request(serde_json::json!({"model":"fixture-model","messages":[{"role":"user","content":"hello"}],"stream":stream,"stream_options":if stream {serde_json::json!({"include_usage":true,"include_obfuscation":false})}else{serde_json::Value::Null}}).to_string().as_bytes()).unwrap();
    let candidate = entry.candidates[0].clone();
    let mut trace = super::Trace::new(gate.state.diagnostics.as_ref());
    trace.generation(entry.public.id.as_str(), entry.client.protocol());
    trace.capture = gate.state.capture.as_ref().map(|sink| sink.exchange());
    respond(
        entry,
        candidate,
        request,
        upstream,
        &gate.state.limits,
        deadline,
        gate.state.shutdown.clone(),
        gate.state.permits.clone().acquire_owned().await.unwrap(),
        trace,
    )
    .await
}
async fn observed_response(
    gate: &crate::Gateway,
    upstream: reqwest::Response,
    stream: bool,
) -> Result<Response, ApiError> {
    // Test-owned codec pair, not activation of an additional public binding.
    let mut entry = gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )]
        .as_ref()
        .clone();
    entry.client = crate::adapter::ClientAdapter::openai(
        crate::protocol::openai::GenerationCodec::new(
            GenerationApi::Responses,
            crate::protocol::openai::Dialect::Standard,
            None,
        ),
        crate::protocol::openai::TargetContract::full(),
    );
    let entry = Arc::new(entry);
    let template = &entry.candidates[0];
    let mut endpoint = template.endpoint.clone();
    if stream {
        endpoint.protocol = crate::topology::GenerationProtocol::AnthropicMessages;
        endpoint.representation = crate::protocol::anthropic::messages::TargetContract::new(
            crate::protocol::anthropic::messages::Profile::AdaptiveTextTools,
            crate::protocol::anthropic::messages::Dialect::Standard,
        )
        .into();
    } else {
        endpoint.protocol = crate::topology::GenerationProtocol::OpenAiResponses;
        let caps = crate::protocol::openai::TargetContract::full();
        endpoint.representation = caps.into();
    }
    let candidate = Arc::new(BoundCandidate {
        endpoint,
        provider: template.provider.clone(),
        secret: template.secret.clone(),
        account: None,
        health: template.health.clone(),
    });
    let mut request = entry
        .client
        .decode_client_request(
            serde_json::json!({"model":"fixture-model","input":"hello","stream":stream})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    request.delivery.options = Some(crate::semantic::context::StreamOptions {
        include_obfuscation: Some(false),
        ..Default::default()
    });
    respond(
        entry,
        candidate,
        request,
        upstream,
        &gate.state.limits,
        Instant::now() + Duration::from_secs(3),
        gate.state.shutdown.clone(),
        gate.state.permits.clone().acquire_owned().await.unwrap(),
        super::Trace::new(gate.state.diagnostics.as_ref()),
    )
    .await
}
#[tokio::test]
async fn diagnostic_status_and_final_intake_are_from_the_original_attempt() {
    let (sink, exporter) = crate::diagnostics::Sink::memory();
    let mut gate = gateway(Limits::default());
    let state = Arc::get_mut(&mut gate.state).unwrap();
    state.diagnostics = Some(sink);
    state.capture = Some(crate::capture::Sink::new(16 << 10));
    for status in [429, 503, 200] {
        let (tx, mut source, _, _) = upstream(status, "application/json");
        source
            .headers_mut()
            .insert("retry-after", "7".parse().unwrap());
        tx.send(Ok(Bytes::from_static(b"synthetic-private-invalid-json")))
            .await
            .unwrap();
        drop(tx);
        let error = response(
            &gate,
            source,
            false,
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            error.status.as_u16(),
            if status == 200 { 502 } else { status }
        );
    }
    let logs = exporter.logs();
    assert_eq!(logs.len(), 3);
    for (log, status) in logs.iter().zip([429i64, 503, 200]) {
        assert_eq!(log["attributes"]["http.response.status_code"], status);
    }
    assert!(!format!("{logs:?}").contains("synthetic-private"));
    let (tx, source, _, _) = upstream(503, "application/json");
    tx.send(Ok(Bytes::from_static(
        br#"{"error":{"message":"synthetic-failure"}}"#,
    )))
    .await
    .unwrap();
    tx.send(Err(std::io::Error::other("synthetic read failure")))
        .await
        .unwrap();
    drop(tx);
    assert!(
        response(
            &gate,
            source,
            false,
            Instant::now() + Duration::from_secs(2)
        )
        .await
        .is_err()
    );
    let mut entry = (*gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )])
        .clone();
    entry.client = crate::adapter::ClientAdapter::openai(
        crate::protocol::openai::GenerationCodec::new(
            GenerationApi::Responses,
            crate::protocol::openai::Dialect::MorphieCore,
            None,
        ),
        crate::protocol::openai::TargetContract::full(),
    );
    let entry = Arc::new(entry);
    let request = entry
        .client
        .as_openai()
        .unwrap()
        .0
        .decode_request(br#"{"model":"fixture-model","input":"hello","stream":true}"#)
        .unwrap();
    let candidate = gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )]
        .candidates[0]
        .clone();
    let (tx, source, _, _) = upstream(200, "text/event-stream");
    for (index, mut chunk) in wire::events(2).into_iter().take(2).enumerate() {
        if index == 1 {
            chunk["system_fingerprint"] = serde_json::json!("synthetic-private-fingerprint");
        }
        tx.send(Ok(Bytes::from(format!("data: {chunk}\n\n"))))
            .await
            .unwrap();
    }
    let response = respond(
        entry,
        candidate,
        request,
        source,
        &gate.state.limits,
        Instant::now() + Duration::from_secs(2),
        gate.state.shutdown.clone(),
        gate.state.permits.clone().acquire_owned().await.unwrap(),
        super::Trace::generation_trace(gate.state.diagnostics.as_ref()),
    )
    .await
    .unwrap();
    tx.send(Err(std::io::Error::other("synthetic truncated stream")))
        .await
        .unwrap();
    drop(tx);
    let mut stream = response.into_body().into_data_stream();
    let mut published = vec![];
    while let Some(frame) = stream.next().await {
        match frame {
            Ok(bytes) => published.extend_from_slice(&bytes),
            Err(_) => break,
        }
    }
    drop(stream);
    assert!(!published.is_empty());
    assert!(
        !published
            .windows(b"response.completed".len())
            .any(|value| value == b"response.completed")
    );
    assert!(!format!("{:?}", exporter.logs()).contains("synthetic-private-fingerprint"));
}
#[tokio::test]
async fn upstream_failures_reach_clients_as_agent_error_classes() {
    use axum::response::IntoResponse;
    let gate = gateway(Limits::default());
    for (status, body, retry, expected, code) in [
        // OpenAI-compatible and Anthropic overflow wording.
        (
            400,
            r#"{"error":{"message":"This model's maximum context length is 131072 tokens. However, you requested 140000 tokens.","type":"invalid_request_error","param":null,"code":null}}"#,
            None,
            400,
            "context_length_exceeded",
        ),
        (
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 213462 tokens > 200000 maximum"}}"#,
            None,
            400,
            "context_length_exceeded",
        ),
        // HTTP quota status; a foreign Provider code alone has no quota meaning.
        (
            402,
            r#"{"error":{"message":"Insufficient Balance","type":"unknown_error","param":null,"code":"invalid_request_error"}}"#,
            None,
            429,
            "insufficient_quota",
        ),
        (
            429,
            r#"{"type":"error","error":{"type":"GoUsageLimitError","message":"Monthly usage limit reached for 117 private"}}"#,
            None,
            429,
            "rate_limit_exceeded",
        ),
        (
            429,
            r#"{"error":{"message":"Rate limit reached for 117 private","type":"requests","code":"rate_limit_exceeded"}}"#,
            Some("7"),
            429,
            "rate_limit_exceeded",
        ),
        (
            529,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            None,
            503,
            "server_is_overloaded",
        ),
        // Overflow wording only counts on request errors; other rejections stay generic.
        (
            500,
            r#"{"error":{"message":"maximum context length is 117 tokens"}}"#,
            None,
            502,
            "upstream_error",
        ),
        (
            400,
            r#"{"error":{"message":"Invalid schema for function 117"}}"#,
            None,
            502,
            "upstream_error",
        ),
    ] {
        let (tx, mut source, _, _) = upstream(status, "application/json");
        if let Some(retry) = retry {
            source
                .headers_mut()
                .insert("retry-after", retry.parse().unwrap());
        }
        tx.send(Ok(Bytes::from_static(body.as_bytes())))
            .await
            .unwrap();
        drop(tx);
        let error = response(
            &gate,
            source,
            false,
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .err()
        .unwrap();
        let rendered = error.into_response();
        assert_eq!(rendered.status().as_u16(), expected, "{body}");
        assert_eq!(
            rendered
                .headers()
                .get("retry-after")
                .map(|v| v.to_str().unwrap()),
            retry,
        );
        let bytes = axum::body::to_bytes(rendered.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["code"], code, "{body}");
        // Gateway-authored text only; agents match on these words.
        let message = value["error"]["message"].as_str().unwrap();
        assert!(!message.contains("117") && !message.contains("213462"));
        match code {
            "context_length_exceeded" => assert!(message.contains("exceeds the context window")),
            "insufficient_quota" => assert!(message.contains("billing")),
            "rate_limit_exceeded" if retry.is_some() => {
                assert!(message.contains("try again in 7s"))
            }
            _ => {}
        }
    }
}
const CHAT_CHUNK_ERROR: &[u8] = br#"data: {"id":"chunk","object":"chat.completion.chunk","created":1,"model":"private","error":{"code":429,"message":"private upstream detail"},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]}

"#;

#[tokio::test]
async fn chat_in_band_stream_errors_keep_their_agent_error_class() {
    use axum::response::IntoResponse;
    // Before publication the classified failure is the HTTP answer.
    let gate = gateway(Limits::default());
    let (tx, source, _, _) = upstream(200, "text/event-stream");
    tx.send(Ok(Bytes::from_static(
        br#"data: {"error":{"code":402,"message":"private upstream detail"}}

"#,
    )))
    .await
    .unwrap();
    drop(tx);
    let error = bounded(response(
        &gate,
        source,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .err()
    .unwrap();
    let rendered = error.into_response();
    assert_eq!(rendered.status().as_u16(), 429);
    let bytes = axum::body::to_bytes(rendered.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["error"]["code"], "insufficient_quota");
    assert!(!value.to_string().contains("private upstream detail"));
    // After publication an OpenRouter-style chunk error becomes a failure frame.
    let gate = gateway(Limits::default());
    let (tx, source, _, _) = upstream(200, "text/event-stream");
    tx.send(Ok(frames()[..3].concat().into())).await.unwrap();
    let response = bounded(response(
        &gate,
        source,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .unwrap();
    tx.send(Ok(Bytes::from_static(CHAT_CHUNK_ERROR)))
        .await
        .unwrap();
    drop(tx);
    let mut body = response.into_body().into_data_stream();
    let mut seen = vec![];
    while let Some(Ok(bytes)) = bounded(body.next()).await {
        seen.extend_from_slice(&bytes);
    }
    let wire = String::from_utf8_lossy(&seen);
    assert!(wire.contains("🧪"));
    assert!(wire.contains(r#""code":"rate_limit_exceeded""#), "{wire}");
    assert!(!wire.contains("private upstream detail") && !wire.contains("[DONE]"));
}
#[tokio::test(start_paused = true)]
async fn classified_stream_failure_bounds_handoff_to_a_stalled_reader() {
    let mut gate = gateway(Limits {
        concurrency: 1,
        delta_coalescing: None,
        ..Limits::default()
    });
    // The fixture's default one-second attempt deadline would mask a stalled handoff.
    let entry = Arc::get_mut(&mut gate.state)
        .unwrap()
        .entries
        .get_mut(&(ClientProtocol::Chat, "fixture-model".into()))
        .unwrap();
    Arc::make_mut(&mut Arc::make_mut(entry).candidates[0])
        .endpoint
        .execution
        .timeout_ms = 30_000;
    let (tx, source, dropped, reads) = upstream(200, "text/event-stream");
    tx.send(Ok(frames()[..2].concat().into())).await.unwrap();
    let response = response(
        &gate,
        source,
        true,
        Instant::now() + Duration::from_secs(30),
    )
    .await
    .unwrap();
    let mut body = response.into_body().into_data_stream();
    while !String::from_utf8_lossy(&body.next().await.unwrap().unwrap()).contains("old ") {}

    // Keep the body open without polling the failure frame.
    tx.send(Ok(Bytes::from_static(CHAT_CHUNK_ERROR)))
        .await
        .unwrap();
    tokio::time::timeout(FAILURE_HANDOFF + Duration::from_millis(10), async {
        dropped.await.unwrap();
        let _permit = gate.state.permits.acquire().await.unwrap();
    })
    .await
    .expect("a stalled reader must not retain the exchange until the attempt deadline");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(body.next().await.unwrap().is_err());
}

#[tokio::test]
async fn failed_responses_reach_chat_clients_as_classified_failures() {
    use axum::response::IntoResponse;
    async fn chat_over_responses(
        gate: &crate::Gateway,
        upstream: reqwest::Response,
        stream: bool,
        report: crate::execution::report::Report,
    ) -> Result<Response, ApiError> {
        // Test-owned codec pair: a Chat client over a Responses target.
        let entry = gate.state.entries[&(
            crate::protocol::ClientProtocol::Chat,
            "fixture-model".into(),
        )]
            .clone();
        let template = &entry.candidates[0];
        let mut endpoint = template.endpoint.clone();
        endpoint.protocol = crate::topology::GenerationProtocol::OpenAiResponses;
        endpoint.representation = crate::protocol::openai::TargetContract::full().into();
        let candidate = Arc::new(BoundCandidate {
            endpoint,
            ..template.as_ref().clone()
        });
        let request = entry
            .client
            .decode_client_request(
                serde_json::json!({"model":"fixture-model","stream":stream,
                    "messages":[{"role":"user","content":"hello"}]})
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        let mut trace = super::Trace::new(gate.state.diagnostics.as_ref());
        trace.report = report;
        respond(
            entry,
            candidate,
            request,
            upstream,
            &gate.state.limits,
            Instant::now() + Duration::from_secs(3),
            gate.state.shutdown.clone(),
            gate.state.permits.clone().acquire_owned().await.unwrap(),
            trace,
        )
        .await
    }
    let mut failed = serde_json::json!({"id":"failed","object":"response","created_at":1,
        "model":"fixture-model","status":"failed",
        "error":{"code":"rate_limit_exceeded","message":"private upstream detail"},
        "output":[{"id":"message","type":"message","role":"assistant","status":"incomplete",
            "content":[{"type":"output_text","text":"partial 🧪","annotations":[],"logprobs":[]}]}]});
    // JSON delivery still uses qualified Responses SSE intake. A failed result
    // has no Chat success carrier, so its class is the HTTP answer.
    let gate = gateway(Limits::default());
    let (tx, source, _, _) = upstream(200, "text/event-stream");
    tx.send(Ok(
        morphiecore_test_support::responses_profile::response_stream(failed.clone()).into(),
    ))
    .await
    .unwrap();
    drop(tx);
    let report = crate::execution::report::Report::default();
    let error = bounded(chat_over_responses(&gate, source, false, report.clone()))
        .await
        .err()
        .unwrap();
    let rendered = error.into_response();
    assert_eq!(rendered.status().as_u16(), 429);
    let bytes = axum::body::to_bytes(rendered.into_body(), 4096)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains(r#""code":"rate_limit_exceeded""#));
    assert!(!String::from_utf8_lossy(&bytes).contains("private upstream detail"));
    let observed = report.attempt();
    assert_eq!(
        observed.source_failure.unwrap().kind,
        crate::protocol::failure::SourceFailureKind::RateLimit
    );
    // Streamed: published content stays, then the classified failure frame.
    let error = failed["error"].take();
    let mut events = responses_wire::response_events(failed);
    let last = events.last_mut().unwrap();
    last["type"] = serde_json::json!("response.failed");
    last["response"]["error"] = error;
    let wire: Vec<u8> = events
        .iter()
        .flat_map(|event| format!("data: {event}\n\n").into_bytes())
        .collect();
    let gate = gateway(Limits::default());
    let (tx, source, _, _) = upstream(200, "text/event-stream");
    tx.send(Ok(wire.into())).await.unwrap();
    drop(tx);
    let response = bounded(chat_over_responses(&gate, source, true, Default::default()))
        .await
        .unwrap();
    let mut body = response.into_body().into_data_stream();
    let mut seen = vec![];
    while let Some(Ok(bytes)) = bounded(body.next()).await {
        seen.extend_from_slice(&bytes);
    }
    let wire = String::from_utf8_lossy(&seen);
    assert!(wire.contains("partial 🧪"), "{wire}");
    assert!(wire.contains(r#""code":"rate_limit_exceeded""#), "{wire}");
    assert!(!wire.contains("private upstream detail") && !wire.contains("[DONE]"));
}
#[tokio::test]
async fn messages_clients_get_anthropic_shapes_from_an_openai_target() {
    let gate = gateway(Limits::default());
    let entry = gate.state.entries[&(
        crate::protocol::ClientProtocol::Messages,
        "fixture-model".into(),
    )]
        .clone();
    // A failed tool result keeps its text toward an OpenAI target; the flag is named.
    let body = serde_json::json!({"model":"fixture-model","max_tokens":32,
        "tools":[{"name":"lookup","input_schema":{"type":"object","properties":{}}}],"messages":[
        {"role":"user","content":"q"},
        {"role":"assistant","content":[{"type":"tool_use","id":"call-local","name":"lookup","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call-local","content":"boom","is_error":true}]}]});
    let (_, request) = crate::ingress::admission::prepare(
        &gate.state,
        ClientProtocol::Messages,
        body.to_string().as_bytes(),
        &crate::execution::report::Report::default(),
    )
    .unwrap();
    assert!(request.ignored_fields.is_empty());
    assert!(
        request
            .task
            .semantic
            .items()
            .iter()
            .any(|(_, item)| matches!(
                item, crate::semantic::task::generation::Item::ToolResult(result)
                    if result.is_error == Some(true)
            ))
    );
    // Messages turns regroup as Chat messages for an OpenAI target.
    let (chat, rules) = entry.candidates[0]
        .endpoint
        .encode_request_with_rules(&request)
        .unwrap();
    assert!(rules.contains(&"openai.wrap-tool-result-errors.v1"));
    assert_eq!(
        chat["messages"][1],
        serde_json::json!({"role":"assistant","content":null,"tool_calls":[{"id":"call-local","type":"function","function":{"name":"lookup","arguments":"{}"}}]})
    );
    let (tx, upstream, _, _) = upstream(200, "application/json");
    let mut source = wire::response(1);
    // Messages needs the reported cache-read subset; Chat has no write category.
    source["usage"]["prompt_tokens_details"] = serde_json::json!({"cached_tokens":0});
    tx.send(Ok(Bytes::from(source.to_string()))).await.unwrap();
    drop(tx);
    let response = respond(
        entry.clone(),
        entry.candidates[0].clone(),
        request.clone(),
        upstream,
        &gate.state.limits,
        Instant::now() + Duration::from_secs(2),
        gate.state.shutdown.clone(),
        gate.state.permits.clone().acquire_owned().await.unwrap(),
        super::Trace::new(None),
    )
    .await
    .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["type"], "message");
    assert_eq!(value["model"], "fixture-model");
    assert_eq!(
        value["content"],
        serde_json::json!([{"type":"tool_use","id":"call-local","name":"lookup","input":{"n":1}}])
    );
    assert_eq!(value["stop_reason"], "tool_use");
    assert_eq!(
        value["usage"],
        serde_json::json!({"input_tokens":3,"output_tokens":2,"cache_read_input_tokens":0})
    );
    // Errors use Anthropic's envelope with the wording Claude Code reacts to.
    let error = ApiError::failure(
        400,
        br#"{"error":{"message":"maximum context length is 9 tokens"}}"#,
        None,
    )
    .into_messages_response();
    assert_eq!(error.status(), 400);
    let bytes = axum::body::to_bytes(error.into_body(), 4096).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["type"], "error");
    assert_eq!(value["error"]["type"], "invalid_request_error");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("prompt is too long")
    );
}
async fn bounded<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(2), future)
        .await
        .expect("bounded owner check")
}
#[tokio::test]
async fn shutdown_after_prefix_ack_does_not_resume_normal_generation() {
    let gate = gateway(Limits::default());
    let (tx, upstream, dropped, reads) = upstream(200, "text/event-stream");
    let frames = frames();
    tx.send(Ok(Bytes::from(frames[..2].concat())))
        .await
        .unwrap();
    let reply = bounded(response(
        &gate,
        upstream,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let mut body = reply.into_body().into_data_stream();
    while !String::from_utf8_lossy(&bounded(body.next()).await.unwrap().unwrap()).contains("old ") {
    }
    // Both the prefix ACK and fresh input are ready when shutdown wins.
    tx.try_send(Ok(frames[2].clone())).unwrap();
    gate.shutdown();
    let error = bounded(body.next()).await.unwrap().unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(String::from_utf8_lossy(&error).contains("shutting_down"));
    assert!(bounded(body.next()).await.is_none());
    bounded(dropped).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn standalone_expiry_drops_the_producer_without_a_framing_grace_period() {
    struct Download;
    impl Produce for Download {
        async fn produce(
            self,
            _: &Limits,
            _: Instant,
            lane: &Lane<'_>,
            trace: &mut Trace,
        ) -> Result<(), ApiError> {
            send_frame(lane, Bytes::from_static(b"prefix"), trace).await?;
            std::future::pending().await
        }
    }
    for (kind, shutdown) in [
        (ResponseType::Mp4, false),
        (ResponseType::EventStream, true),
    ] {
        let gate = gateway(Limits {
            concurrency: 1,
            ..Default::default()
        });
        let permits = &gate.state.permits;
        let deadline = Instant::now() + Duration::from_secs(10);
        let reply = respond_producer(
            Download,
            kind,
            Limits::default(),
            deadline,
            gate.state.shutdown.clone(),
            permits.clone().acquire_owned().await.unwrap(),
            Trace::new(None),
        )
        .await
        .unwrap();
        let mut body = reply.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "prefix");
        if shutdown {
            gate.shutdown();
        } else {
            tokio::time::sleep_until(deadline).await;
        }
        let _released = tokio::time::timeout(Duration::from_millis(100), permits.acquire())
            .await
            .unwrap()
            .unwrap();
        assert!(body.next().await.unwrap().is_err());
    }
}

#[tokio::test]
async fn first_frame_precedes_terminal_and_ack_gates_upstream_progress() {
    let gate = gateway(Limits::default());
    let (tx, upstream, dropped, reads) = upstream(200, "text/event-stream");
    let frames = frames();
    tx.send(Ok(Bytes::from(frames[..2].concat())))
        .await
        .unwrap();
    let response = bounded(response(
        &gate,
        upstream,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .unwrap();
    // The worker is waiting for HTTP-body acknowledgement, not collecting the stream.
    tx.send(Ok(Bytes::from(
        [frames[2..].concat(), b"data: [DONE]\n\n".to_vec()].concat(),
    )))
    .await
    .unwrap();
    drop(tx);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(!response.headers().contains_key("content-encoding"));
    let mut body = response.into_body().into_data_stream();
    let first = bounded(body.next()).await.unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&first).contains("[DONE]"));
    let mut all = first.to_vec();
    bounded(async {
        while let Some(chunk) = body.next().await {
            all.extend_from_slice(&chunk.unwrap());
        }
    })
    .await;
    assert!(String::from_utf8_lossy(&all).contains("old "));
    assert_eq!(String::from_utf8_lossy(&all).matches("[DONE]").count(), 1);
    bounded(dropped).await.unwrap();
    let mut measurements = vec![];
    for enabled in [false, true] {
        let policy = Limits::default().delta_coalescing.unwrap();
        let gate = gateway(Limits {
            delta_coalescing: enabled.then_some(policy),
            ..Limits::default()
        });
        let event = |value: serde_json::Value| {
            format!(
                "event: {}\ndata: {value}\n\n",
                value["type"].as_str().unwrap()
            )
        };
        let text = |fragment: &str| {
            event(serde_json::json!({
                "type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":fragment}
            }))
        };
        let prefix = [
            event(serde_json::json!({"type":"message_start","message":{
                "id":"native","type":"message","role":"assistant","model":"private-fixture",
                "content":[],"stop_reason":null,"stop_sequence":null,
                "usage":{"input_tokens":11,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}
            }})),
            event(serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
            text("start"),
        ].concat();
        let (tx, source, dropped, reads) = self::upstream(200, "text/event-stream");
        let started = Instant::now();
        tx.send(Ok(Bytes::from(prefix))).await.unwrap();
        let response = bounded(observed_response(&gate, source, true))
            .await
            .unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        let mut body = response.into_body().into_data_stream();
        let mut all = vec![];
        let mut handoffs = 0;
        let mut fragments = vec![];
        let collect = |chunk: &[u8], fragments: &mut Vec<String>| {
            for line in std::str::from_utf8(chunk).unwrap().lines() {
                if let Some(data) = line.strip_prefix("data: ")
                    && let Ok(value) = serde_json::from_str::<serde_json::Value>(data)
                    && value["type"] == "response.output_text.delta"
                {
                    fragments.push(value["delta"].as_str().unwrap().to_owned());
                }
            }
        };
        while fragments.concat() != "start" {
            let chunk = bounded(body.next()).await.unwrap().unwrap();
            collect(&chunk, &mut fragments);
            all.extend_from_slice(&chunk);
            handoffs += 1;
        }
        let first_ms = started.elapsed().as_secs_f64() * 1000.0;
        let update = Instant::now();
        tx.send(Ok(Bytes::from(text("x").repeat(32))))
            .await
            .unwrap();
        // No further upstream input or EOF: a timer must release this run.
        while fragments.concat().len() < 37 {
            let chunk = bounded(body.next()).await.unwrap().unwrap();
            collect(&chunk, &mut fragments);
            all.extend_from_slice(&chunk);
            handoffs += 1;
        }
        let update_ms = update.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(fragments.concat(), format!("start{}", "x".repeat(32)));
        let suffix = [
            event(serde_json::json!({"type":"content_block_stop","index":0})),
            event(serde_json::json!({"type":"message_delta","delta":{"stop_reason":"max_tokens","stop_sequence":null},"usage":{"output_tokens":7}})),
            event(serde_json::json!({"type":"message_stop"})),
        ].concat();
        tx.send(Ok(Bytes::from(suffix))).await.unwrap();
        drop(tx);
        while let Some(chunk) = bounded(body.next()).await {
            all.extend_from_slice(&chunk.unwrap());
            handoffs += 1;
        }
        bounded(dropped).await.unwrap();
        let wire = std::str::from_utf8(&all).unwrap();
        let mut decoder = crate::protocol::openai::GenerationCodec::new(
            GenerationApi::Responses,
            crate::protocol::openai::Dialect::Standard,
            None,
        )
        .event_decoder();
        for line in wire.lines().filter_map(|line| line.strip_prefix("data: ")) {
            decoder.push(&serde_json::from_str(line).unwrap()).unwrap();
        }
        decoder.finish().unwrap();
        let decoded = decoder.materialize().unwrap();
        assert_eq!(
            decoded.semantic.outcome(),
            crate::semantic::task::generation::Outcome::Incomplete
        );
        assert_eq!(decoded.semantic.usage().unwrap().total_tokens, Some(18));
        println!(
            "coalescing={enabled} text_events={} encoded_bytes={} handoffs={handoffs} first_content_ms={first_ms:.3} update_ms={update_ms:.3}",
            fragments.len(),
            all.len()
        );
        measurements.push((fragments.len(), all.len(), handoffs));
    }
    assert!(measurements[1].0 < measurements[0].0);
    assert!(measurements[1].1 < measurements[0].1);
    assert!(measurements[1].2 < measurements[0].2);
    let gate = gateway(Limits {
        delta_coalescing: Some(crate::DeltaCoalescing {
            max_delay_ms: 10,
            max_pending_bytes: 16384,
        }),
        ..Limits::default()
    });
    let (tx, source, dropped, _) = self::upstream(200, "text/event-stream");
    let wire = responses_wire::events(2)
        .iter()
        .map(|value| {
            format!(
                "event: {}\ndata: {value}\n\n",
                value["type"].as_str().unwrap()
            )
        })
        .collect::<String>();
    tx.send(Ok(Bytes::from(wire))).await.unwrap();
    drop(tx);
    let response = bounded(observed_response(&gate, source, false))
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "application/json");
    assert!(!response.headers().contains_key("x-accel-buffering"));
    let bytes = bounded(axum::body::to_bytes(response.into_body(), 65536))
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["output"][0]["content"][0]["text"], "{\"ok\":false}");
    assert_eq!(value["usage"]["total_tokens"], 8);
    bounded(dropped).await.unwrap();
}
#[tokio::test]
async fn late_truncation_and_trailing_payload_never_emit_success_terminal() {
    for trailing in [false, true] {
        let gate = gateway(Limits {
            delta_coalescing: Some(crate::DeltaCoalescing {
                max_delay_ms: 10,
                max_pending_bytes: 16384,
            }),
            ..Limits::default()
        });
        let (tx, upstream, _, _) = upstream(200, "text/event-stream");
        let mut bytes = if trailing {
            frames().concat()
        } else {
            frames()[..3].concat()
        };
        if trailing {
            bytes.extend_from_slice(b"data: [DONE]\n\ndata: {}\n\n");
        }
        tx.send(Ok(Bytes::from(bytes))).await.unwrap();
        drop(tx);
        let response = bounded(response(
            &gate,
            upstream,
            true,
            Instant::now() + Duration::from_secs(3),
        ))
        .await
        .unwrap();
        let mut body = response.into_body().into_data_stream();
        let mut seen = Vec::new();
        let mut failed = false;
        bounded(async {
            while let Some(next) = body.next().await {
                match next {
                    Ok(bytes) => seen.extend_from_slice(&bytes),
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
        })
        .await;
        assert!(!failed, "a framed failure ends the body cleanly");
        assert!(String::from_utf8_lossy(&seen).contains("🧪"));
        assert!(crate::tests::support::error_terminated(&seen));
    }
    // Pending text would use the last slot in the full wire budget. Preserve it
    // for the failure event, even when draining pending content poisons encoding.
    let gate = gateway(Limits {
        max_events: 6,
        delta_coalescing: Some(crate::DeltaCoalescing {
            max_delay_ms: 100,
            max_pending_bytes: 16384,
        }),
        ..Limits::default()
    });
    let event = |value: serde_json::Value| {
        format!(
            "event: {}\ndata: {value}\n\n",
            value["type"].as_str().unwrap()
        )
    };
    let prefix = [
        event(serde_json::json!({"type":"message_start","message":{
            "id":"native","type":"message","role":"assistant","model":"private-fixture",
            "content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":11,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}
        }})),
        event(serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
        event(serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"first"}})),
    ].concat();
    let (tx, source, dropped, _) = upstream(200, "text/event-stream");
    tx.send(Ok(Bytes::from(prefix))).await.unwrap();
    let response = bounded(observed_response(&gate, source, true))
        .await
        .unwrap();
    let tail = [
        event(serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"pending"}})),
        event(serde_json::json!({"type":"error","error":{"type":"overloaded_error","message":"synthetic"}})),
    ].concat();
    tx.send(Ok(Bytes::from(tail))).await.unwrap();
    drop(tx);
    let mut body = response.into_body().into_data_stream();
    let mut seen = vec![];
    while let Some(chunk) = bounded(body.next()).await {
        seen.extend_from_slice(&chunk.expect("the reserved error frame ends the body cleanly"));
    }
    bounded(dropped).await.unwrap();
    let events: Vec<serde_json::Value> = std::str::from_utf8(&seen)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 6);
    assert_eq!(events[4]["delta"], "first");
    assert_eq!(events[5]["type"], "error");
    assert_eq!(events[5]["sequence_number"], 5);
    assert!(crate::tests::support::error_terminated(&seen));
}
#[tokio::test]
async fn messages_delivery_projects_upstream_call_ids_its_history_can_return() {
    // sha256("functions.get_weather:0"), first 40 hex digits, computed independently.
    const PROJECTED: &str = "mc_79ac1aaab216b228c7ab22411b23ccfa39cb4207";
    let gate = gateway(Limits::default());
    let entry = gate.state.entries[&(ClientProtocol::Messages, "fixture-model".into())].clone();
    let deliver = |stream: bool, id: &'static str| {
        let gate = &gate;
        let entry = entry.clone();
        async move {
            let body = serde_json::json!({"model":"fixture-model","max_tokens":32,"stream":stream,
                "tools":[{"name":"lookup","input_schema":{"type":"object","properties":{}}}],
                "messages":[{"role":"user","content":"q"}]});
            let request = entry
                .client
                .decode_client_request(body.to_string().as_bytes())
                .unwrap();
            let (media, upstream_body) = if stream {
                let mut events = wire::events(1);
                events[1]["choices"][0]["delta"]["tool_calls"][0]["id"] = id.into();
                let sse = events
                    .iter()
                    .map(|v| format!("data: {v}\n\n"))
                    .collect::<String>()
                    + "data: [DONE]\n\n";
                ("text/event-stream", sse)
            } else {
                let mut value = wire::response(1);
                value["choices"][0]["message"]["tool_calls"][0]["id"] = id.into();
                value["usage"]["prompt_tokens_details"] = serde_json::json!({"cached_tokens":0});
                ("application/json", value.to_string())
            };
            let (tx, source, _, _) = upstream(200, media);
            tx.send(Ok(Bytes::from(upstream_body))).await.unwrap();
            drop(tx);
            let response = bounded(respond(
                entry.clone(),
                entry.candidates[0].clone(),
                request,
                source,
                &gate.state.limits,
                Instant::now() + Duration::from_secs(2),
                gate.state.shutdown.clone(),
                gate.state.permits.clone().acquire_owned().await.unwrap(),
                super::Trace::new(None),
            ))
            .await
            .unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
                .await
                .unwrap();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            if stream {
                morphiecore_test_support::messages_stream::messages_stream_body(&text)
            } else {
                serde_json::from_str(&text).unwrap()
            }
        }
    };
    for stream in [false, true] {
        let delivered = deliver(stream, "functions.get_weather:0").await;
        assert_eq!(delivered["content"][0]["type"], "tool_use", "{delivered}");
        assert_eq!(delivered["content"][0]["id"], PROJECTED, "stream={stream}");
        let native = deliver(stream, "call_valid-01").await;
        assert_eq!(
            native["content"][0]["id"], "call_valid-01",
            "stream={stream}"
        );
    }
    // The client returns the projected ID; the Chat target receives one consistent link.
    let next = serde_json::json!({"model":"fixture-model","max_tokens":32,
        "tools":[{"name":"lookup","input_schema":{"type":"object","properties":{}}}],
        "messages":[{"role":"user","content":"q"},
            {"role":"assistant","content":[{"type":"tool_use","id":PROJECTED,"name":"lookup","input":{"n":1}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":PROJECTED,"content":"sunny"}]}]});
    let (_, request) = crate::ingress::admission::prepare(
        &gate.state,
        ClientProtocol::Messages,
        next.to_string().as_bytes(),
        &crate::execution::report::Report::default(),
    )
    .unwrap();
    let (chat, _) = entry.candidates[0]
        .endpoint
        .encode_request_with_rules(&request)
        .unwrap();
    assert_eq!(chat["messages"][1]["tool_calls"][0]["id"], PROJECTED);
    assert_eq!(chat["messages"][2]["tool_call_id"], PROJECTED);
}
#[tokio::test]
async fn post_publication_failures_end_with_one_protocol_error_frame() {
    let prefix: Bytes = frames()[..3].concat().into();
    for protocol in [
        ClientProtocol::Chat,
        ClientProtocol::Responses,
        ClientProtocol::Messages,
        ClientProtocol::Interactions,
    ] {
        for case in ["reset", "malformed", "limit", "deadline"] {
            let mut gate = gateway(Limits::default());
            if case == "limit" {
                // Startup documents must fit the default; only intake is narrowed.
                Arc::get_mut(&mut gate.state).unwrap().limits.response_bytes = 4096;
            }
            let lookup = |protocol| gate.state.entries[&(protocol, "fixture-model".into())].clone();
            let (entry, body) = match protocol {
                ClientProtocol::Chat => (
                    lookup(ClientProtocol::Chat),
                    serde_json::json!({"model":"fixture-model","stream":true,
                        "stream_options":{"include_obfuscation":false},
                        "messages":[{"role":"user","content":"hello"}]}),
                ),
                ClientProtocol::Responses => {
                    // Test-owned client codec over the fixture Chat target.
                    let mut entry = lookup(ClientProtocol::Chat).as_ref().clone();
                    entry.client = crate::adapter::ClientAdapter::openai(
                        crate::protocol::openai::GenerationCodec::new(
                            GenerationApi::Responses,
                            crate::protocol::openai::Dialect::Standard,
                            None,
                        ),
                        crate::protocol::openai::TargetContract::full(),
                    );
                    (
                        Arc::new(entry),
                        serde_json::json!({"model":"fixture-model","stream":true,"input":"hello"}),
                    )
                }
                ClientProtocol::Messages => (
                    lookup(ClientProtocol::Messages),
                    serde_json::json!({"model":"fixture-model","stream":true,"max_tokens":32,
                        "messages":[{"role":"user","content":"hello"}]}),
                ),
                ClientProtocol::Interactions => {
                    let mut entry = lookup(ClientProtocol::Chat).as_ref().clone();
                    entry.client = crate::adapter::ClientAdapter::Interactions;
                    (
                        Arc::new(entry),
                        serde_json::json!({"model":"fixture-model","stream":true,"input":"hello"}),
                    )
                }
            };
            let mut request = entry
                .client
                .decode_client_request(body.to_string().as_bytes())
                .unwrap();
            request.delivery.options = Some(crate::semantic::context::StreamOptions {
                include_obfuscation: Some(false),
                ..Default::default()
            });
            let (tx, source, dropped, _) = upstream(200, "text/event-stream");
            tx.send(Ok(prefix.clone())).await.unwrap();
            let deadline =
                Instant::now() + Duration::from_millis(if case == "deadline" { 300 } else { 1500 });
            let response = bounded(respond(
                entry.clone(),
                entry.candidates[0].clone(),
                request,
                source,
                &gate.state.limits,
                deadline,
                gate.state.shutdown.clone(),
                gate.state.permits.clone().acquire_owned().await.unwrap(),
                super::Trace::new(None),
            ))
            .await
            .unwrap();
            let mut body = response.into_body().into_data_stream();
            let mut seen = vec![];
            while !String::from_utf8_lossy(&seen).contains("🧪") {
                let chunk = bounded(body.next()).await.unwrap();
                seen.extend_from_slice(&chunk.unwrap_or_else(|_| {
                    panic!("{protocol:?} {case}: {}", String::from_utf8_lossy(&seen))
                }));
            }
            match case {
                "reset" => tx
                    .send(Err(std::io::Error::other("synthetic reset")))
                    .await
                    .unwrap(),
                "malformed" => tx
                    .send(Ok(Bytes::from_static(b"data: not-json\n\n")))
                    .await
                    .unwrap(),
                // SSE comments count toward upstream bytes, not downstream frames.
                "limit" => tx
                    .send(Ok(Bytes::from(
                        [b":".repeat(4096), b"\n".to_vec()].concat(),
                    )))
                    .await
                    .unwrap(),
                _ => {}
            }
            while let Some(chunk) = bounded(body.next()).await {
                let chunk =
                    chunk.unwrap_or_else(|_| panic!("{protocol:?} {case}: transport abort"));
                seen.extend_from_slice(&chunk);
            }
            assert!(
                crate::tests::support::error_terminated(&seen),
                "{protocol:?} {case}: {}",
                String::from_utf8_lossy(&seen)
            );
            bounded(dropped).await.unwrap();
        }
    }
}
#[tokio::test]
async fn queued_first_frame_timeout_preserves_the_final_public_error() {
    let gate = gateway(Limits {
        concurrency: 1,
        ..Default::default()
    });
    let (tx, upstream, _, _) = upstream(200, "application/json");
    tx.send(Ok(Bytes::from(wire::response(1).to_string())))
        .await
        .unwrap();
    drop(tx);
    let entry = gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )]
        .clone();
    let request = entry
        .client
        .as_openai()
        .unwrap()
        .0
        .decode_request(
            br#"{"model":"fixture-model","messages":[{"role":"user","content":"hello"}]}"#,
        )
        .unwrap();
    let trace = Trace::generation_trace(None);
    let report = trace.report.clone();
    let permit = gate.state.permits.clone().acquire_owned().await.unwrap();
    let pending = respond(
        entry.clone(),
        entry.candidates[0].clone(),
        request,
        upstream,
        &gate.state.limits,
        Instant::now() + Duration::from_millis(100),
        gate.state.shutdown.clone(),
        permit,
        trace,
    );
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    let _released = bounded(gate.state.permits.clone().acquire_owned())
        .await
        .unwrap();
    let error = pending.await.unwrap_err();
    assert_eq!(error.status, 504);
    assert_eq!(report.request_error(), Some((error.diagnostic_code(), 504)));
}

#[tokio::test]
async fn dropping_body_records_cancelled_summary_before_aborting_the_producer() {
    use crate::{LogLevel, diagnostics::Sink};
    let (sink, exporter) = Sink::memory_at(LogLevel::Info);
    let mut gate = gateway(Limits {
        concurrency: 1,
        ..Limits::default()
    });
    Arc::get_mut(&mut gate.state).unwrap().diagnostics = Some(sink);
    let (tx, source, dropped, _) = upstream(200, "text/event-stream");
    tx.send(Ok(Bytes::from(frames()[..2].concat())))
        .await
        .unwrap();
    let response = bounded(response(
        &gate,
        source,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .unwrap();
    drop(response);
    bounded(dropped).await.unwrap();
    let _permit = bounded(gate.state.permits.clone().acquire_owned())
        .await
        .unwrap();
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["level"], "INFO");
    assert_eq!(logs[0]["attributes"]["morphiecore.outcome"], "cancelled");
}

#[tokio::test]
async fn drop_deadline_and_shutdown_release_upstream_even_when_body_is_unpolled() {
    for mode in ["drop", "deadline", "shutdown", "server-drop"] {
        let gate = gateway(Limits {
            concurrency: 1,
            delta_coalescing: Some(crate::DeltaCoalescing {
                max_delay_ms: 10,
                max_pending_bytes: 16384,
            }),
            ..Limits::default()
        });
        let (tx, upstream, dropped, _) = upstream(200, "text/event-stream");
        tx.send(Ok(Bytes::from(frames()[..2].concat())))
            .await
            .unwrap();
        let deadline = Instant::now()
            + if mode == "deadline" {
                Duration::from_millis(40)
            } else {
                Duration::from_secs(3)
            };
        let response = bounded(response(&gate, upstream, true, deadline))
            .await
            .unwrap();
        if mode == "drop" {
            drop(response);
        } else {
            if mode == "shutdown" {
                gate.shutdown();
            } else if mode == "server-drop" {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let (ready, started) = oneshot::channel();
                let serving = tokio::spawn(gate.clone().serve(listener, async {
                    let _ = ready.send(());
                    std::future::pending::<()>().await;
                }));
                bounded(started).await.unwrap();
                serving.abort();
                let _ = serving.await;
            }
            bounded(dropped).await.unwrap(); // No HTTP-body poll has occurred.
            let bytes = bounded(axum::body::to_bytes(response.into_body(), 4096))
                .await
                .expect("discard the unacknowledged prefix and deliver the error");
            let event = std::str::from_utf8(&bytes)
                .unwrap()
                .strip_prefix("data: ")
                .unwrap()
                .strip_suffix("\n\n")
                .unwrap();
            let error: serde_json::Value = serde_json::from_str(event).unwrap();
            assert_eq!(
                error["error"]["code"],
                if mode == "deadline" {
                    "upstream_timeout"
                } else {
                    "shutting_down"
                },
                "{mode}"
            );
            let _released = bounded(gate.state.permits.clone().acquire_owned())
                .await
                .unwrap();
            continue;
        }
        bounded(dropped).await.unwrap();
        let _released = bounded(gate.state.permits.clone().acquire_owned())
            .await
            .unwrap();
    }
    // A timer flush blocked on acknowledgement cannot read ahead; dropping the
    // body cancels that flush and releases its upstream and exchange permit.
    let gate = gateway(Limits {
        concurrency: 1,
        delta_coalescing: Some(crate::DeltaCoalescing {
            max_delay_ms: 10,
            max_pending_bytes: 16384,
        }),
        ..Limits::default()
    });
    let (tx, source, dropped, reads) = upstream(200, "text/event-stream");
    tx.send(Ok(Bytes::from(frames()[..2].concat())))
        .await
        .unwrap();
    let response = bounded(response(
        &gate,
        source,
        true,
        Instant::now() + Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let mut body = response.into_body().into_data_stream();
    let mut prefix = vec![];
    while !String::from_utf8_lossy(&prefix).contains("old ") {
        prefix.extend_from_slice(&bounded(body.next()).await.unwrap().unwrap());
    }
    tx.send(Ok(frames()[2].clone())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    tx.send(Ok(frames()[2].clone())).await.unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    drop(body);
    bounded(dropped).await.unwrap();
    let _released = bounded(gate.state.permits.clone().acquire_owned())
        .await
        .unwrap();
}
#[tokio::test]
async fn attempt_wait_attribution_and_hold_deadline_are_explicit() {
    let gate = gateway(Limits::default());
    let entry = gate.state.entries[&(
        crate::protocol::ClientProtocol::Chat,
        "fixture-model".into(),
    )]
        .clone();
    let request = entry.client.decode_client_request(
        br#"{"model":"fixture-model","messages":[{"role":"user","content":"hello"}],"stream":true,"stream_options":{"include_obfuscation":false}}"#,
    ).unwrap();
    for downstream in [true, false] {
        let mut candidate = entry.candidates[0].as_ref().clone();
        candidate.endpoint.execution.timeout_ms = 50;
        let (input, source, dropped, _) = upstream(200, "text/event-stream");
        input
            .send(Ok(Bytes::from(frames()[..2].concat())))
            .await
            .unwrap();
        let state = Status::default();
        let (tx, mut rx) = mpsc::channel(1);
        let mut trace = Trace::new(None);
        tokio::time::pause();
        let lane = Lane {
            tx: &tx,
            state: &state,
        };
        let work = produce_chain(
            Upstreams::Observed {
                runtime: None,
                candidate: Arc::new(candidate),
                response: source,
            },
            &entry,
            &request,
            &gate.state.limits,
            Instant::now() + Duration::from_secs(60),
            &lane,
            &mut trace,
        );
        tokio::pin!(work);
        assert!(futures_util::poll!(&mut work).is_pending());
        assert!(state.published.load(Ordering::Acquire));
        if !downstream {
            // Acknowledgement is not a permanent Delivery stage: after every
            // handed-off frame, awaiting the next upstream chunk is upstream I/O.
            while let Ok(chunk) = rx.try_recv() {
                chunk.ack.send(()).unwrap();
                assert!(futures_util::poll!(&mut work).is_pending());
            }
        }
        tokio::time::advance(Duration::from_millis(50)).await;
        let error = work.await.unwrap_err();
        assert_eq!(error.code(), "upstream_timeout");
        assert_eq!(error.recovery.affects_health, !downstream);
        tokio::time::resume();
        bounded(dropped).await.unwrap();
    }
    // Lifecycle-only output must be released on a real timer even if the
    // upstream stays silent; there is no fabricated terminal or keepalive.
    let mut held_entry = entry.as_ref().clone();
    held_entry.client = crate::adapter::ClientAdapter::openai(
        crate::protocol::openai::GenerationCodec::new(
            GenerationApi::Responses,
            crate::protocol::openai::Dialect::Standard,
            None,
        ),
        crate::protocol::openai::TargetContract::full(),
    );
    let candidate = &entry.candidates[0];
    let (input, source, dropped, _) = upstream(200, "text/event-stream");
    input.send(Ok(frames()[0].clone())).await.unwrap();
    let state = Status::default();
    let (tx, mut rx) = mpsc::channel(1);
    let lane = Lane {
        tx: &tx,
        state: &state,
    };
    let mut trace = Trace::new(None);
    tokio::time::pause();
    {
        let observations = crate::generation::observations::Observations::default();
        let recovery = crate::generation::exchange::Recovery::Eligible(Duration::from_secs(30));
        let work = crate::generation::intake::produce_candidate(
            &held_entry,
            candidate,
            &request,
            &request,
            None,
            source.into(),
            &gate.state.limits,
            &lane,
            &recovery,
            &observations,
            &mut trace,
        );
        tokio::pin!(work);
        assert!(futures_util::poll!(&mut work).is_pending());
        assert!(rx.try_recv().is_err());
        // Cross the timer wheel's millisecond boundary as well as the deadline.
        tokio::time::advance(Duration::from_millis(20_001)).await;
        assert!(futures_util::poll!(&mut work).is_pending());
        let chunk = rx.try_recv().unwrap();
        assert!(!String::from_utf8_lossy(&chunk.bytes).contains("[DONE]"));
        assert!(state.published.load(Ordering::Acquire));
        assert!(!observations.timeout_error().recovery.affects_health);
    }
    tokio::time::resume();
    bounded(dropped).await.unwrap();
}

#[tokio::test]
async fn projected_content_and_http_eof_are_separate_from_handoff() {
    use axum::{Router, routing::post};

    use tower::ServiceExt;

    let (input, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let rx = Arc::new(std::sync::Mutex::new(Some(rx)));
    let router = Router::new().route(
        "/chat/completions",
        post(move || {
            let rx = rx.lock().unwrap().take().expect("one upstream send");
            async move {
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async {
                        rx.recv().await.map(|chunk| (chunk, rx))
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut gate = gateway(Limits::default());
    let (sink, records) = crate::diagnostics::Sink::memory_at(crate::LogLevel::Warn);
    let state = Arc::get_mut(&mut gate.state).unwrap();
    state.transport = crate::transport::http::HttpTransport::with_environment_proxy(None, false)
        .unwrap()
        .with_loopback_authority(&origin);
    state.diagnostics = Some(sink);

    let frames = frames();
    input.send(Ok(frames[0].clone())).await.unwrap();
    input.send(Ok(frames[1].clone())).await.unwrap();
    let response = bounded(
        gate.router().oneshot(
            axum::http::Request::post("/v1/chat/completions")
                .header(
                    "authorization",
                    format!("Bearer {}", crate::tests::support::KEY),
                )
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"fixture-model","stream":true,
                    "messages":[{"role":"user","content":"synthetic"}]}"#,
                ))
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body().into_data_stream();
    let mut received = Vec::new();
    while !String::from_utf8_lossy(&received).contains("old ") {
        received.extend_from_slice(&bounded(body.next()).await.unwrap().unwrap());
    }
    assert!(!String::from_utf8_lossy(&received).contains("[DONE]"));
    assert!(
        records
            .spans()
            .iter()
            .all(|span| span["name"] != "gateway.upstream.http"),
        "the client span must remain open after headers and content"
    );

    input
        .send(Ok(Bytes::from(
            [frames[2..].concat(), b"data: [DONE]\n\n".to_vec()].concat(),
        )))
        .await
        .unwrap();
    drop(input);
    while let Some(frame) = bounded(body.next()).await {
        received.extend_from_slice(&frame.unwrap());
    }
    server.abort();
    let _ = server.await;
    assert_eq!(
        String::from_utf8_lossy(&received).matches("[DONE]").count(),
        1
    );

    let spans = records.spans();
    let [client] = spans
        .iter()
        .filter(|span| span["name"] == "gateway.upstream.http")
        .collect::<Vec<_>>()[..]
    else {
        panic!("one client span per send")
    };
    let attempt = spans
        .iter()
        .find(|span| span["name"] == "gateway.attempt")
        .unwrap();
    assert_eq!(client["parent_span_id"], attempt["span_id"]);
    assert_eq!(client["trace_id"], attempt["trace_id"]);
    let milestones = records.milestones();
    let event = |name: &str| {
        let events: Vec<_> = milestones
            .iter()
            .filter(|event| event["span_id"] == attempt["span_id"] && event["name"] == name)
            .collect();
        assert_eq!(events.len(), 1, "{name}");
        events[0]["time_us"].as_u64().unwrap()
    };
    let client_end = client["time_us"].as_u64().unwrap() + client["duration_us"].as_u64().unwrap();
    let content = event("gateway.client.first_projected_content");
    let terminal = event("gateway.upstream.terminal");
    let validated_eof = event("gateway.upstream.eof");
    assert!(event("gateway.upstream.headers") <= content);
    assert!(content <= terminal && terminal <= client_end && client_end <= validated_eof);
    assert!(validated_eof <= event("gateway.client.final_handoff"));
}

#[tokio::test]
async fn invalid_heads_and_static_overflow_fail_without_exposing_provider_data() {
    // Error bodies are read for classification; redirects and bad media are not.
    for (status, media) in [
        (302, "application/json"),
        (401, "application/json"),
        (403, "application/json"),
        (200, "text/plain"),
        (200, "text/event-stream"),
    ] {
        let gate = gateway(Limits::default());
        let (_tx, upstream, _, reads) = upstream(status, media);
        let error = bounded(response(
            &gate,
            upstream,
            false,
            Instant::now() + Duration::from_secs(1),
        ))
        .await
        .unwrap_err();
        assert_eq!(error.status, 502);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
    // The broad media admission succeeds; the decoder rejects this charset.
    // Keep its typed failure instead of only the public upstream presentation.
    {
        let gate = gateway(Limits::default());
        let (_tx, upstream, _, reads) = upstream(200, "text/event-stream; charset=iso-8859-1");
        let entry = gate.state.entries[&(
            crate::protocol::ClientProtocol::Chat,
            "fixture-model".into(),
        )]
            .clone();
        let request=entry.client.as_openai().unwrap().0.decode_request(br#"{"model":"fixture-model","messages":[{"role":"user","content":"hello"}],"stream":true}"#).unwrap();
        let candidate = entry.candidates[0].clone();
        let trace = Trace::generation_trace(None);
        let report = trace.report.clone();
        let error = bounded(respond(
            entry,
            candidate,
            request,
            upstream,
            &gate.state.limits,
            Instant::now() + Duration::from_secs(1),
            gate.state.shutdown.clone(),
            gate.state.permits.clone().acquire_owned().await.unwrap(),
            trace,
        ))
        .await
        .unwrap_err();
        assert_eq!(error.status, 502);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(report.request_error(), Some((error.diagnostic_code(), 502)));
        let failure = report.attempt().failure.unwrap();
        assert!(matches!(
            failure.cause,
            crate::execution::AttemptError::Sse(crate::protocol::stream::SseError::Http)
        ));
        assert_eq!(
            failure.boundary,
            Some(crate::protocol::conversion::generation::ConversionBoundary::EventDecode)
        );
    }
    let gate = gateway(Limits {
        // Allow both startup discovery views while keeping the upstream body over budget.
        response_bytes: 16384,
        ..Limits::default()
    });
    let (tx, upstream, _, _) = upstream(200, "application/json");
    tx.send(Ok(Bytes::from(
        "synthetic-private-upstream-detail".repeat(1024),
    )))
    .await
    .unwrap();
    drop(tx);
    assert_eq!(
        bounded(response(
            &gate,
            upstream,
            false,
            Instant::now() + Duration::from_secs(1)
        ))
        .await
        .unwrap_err()
        .status,
        502
    );
}
