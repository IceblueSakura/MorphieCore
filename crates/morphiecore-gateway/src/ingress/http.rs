//! HTTP ingress owns authentication ordering, request deadlines and listener lifecycle.
use crate::{
    ApiError, Gateway, Runtime, diagnostics::Trace, generation::exchange, ingress::admission,
    protocol::ClientProtocol,
};
use Capture::{Eligible, Excluded, ImageEdit};
use Family::{Interactions, Messages, OpenAi, SystemOne};
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tracing::{Instrument, instrument::WithSubscriber};

#[derive(Clone, Copy)]
enum Family {
    OpenAi,
    Messages,
    Interactions,
    SystemOne,
}
impl Family {
    fn error(self, error: ApiError) -> Response {
        match self {
            OpenAi => error.into_response(),
            Messages => error.into_messages_response(),
            Interactions => error.into_interactions_response(),
            SystemOne => error.into_system_one_response(),
        }
    }
}
#[derive(Clone, Copy)]
enum Capture {
    Eligible,
    Excluded,
    ImageEdit,
}
#[derive(Clone, Copy)]
pub(crate) struct Policy(pub &'static str, Family, Capture);
const OTHER: Policy = Policy("other", OpenAi, Eligible);
const SYSTEM_ONE: Policy = Policy("other", SystemOne, Eligible);
const INTERACTIONS: Policy = Policy("interactions", Interactions, Eligible);
const FILES: Policy = Policy("files", OpenAi, Excluded);
const VIDEO: Policy = Policy("video", OpenAi, Excluded);

// Unknown descendants inherit the namespace's error and privacy boundaries.
fn fallback_policy(path: &str) -> Policy {
    match path {
        p if p.starts_with("/v1/messages/") => Policy("other", Messages, Eligible),
        p if p.starts_with("/typesafe/v1/") => SYSTEM_ONE,
        p if p.starts_with("/v1/interactions/") => INTERACTIONS,
        p if p.starts_with("/v1/files/") => FILES,
        p if p.starts_with("/v1/morphiecore/videos/") => VIDEO,
        _ => OTHER,
    }
}

// The same declarations register handlers and expose explicit methods to the
// OpenAPI parity test. Axum's implicit HEAD and fallbacks are not operations.
macro_rules! public_routes {
    ($consume:ident) => {
        $consume! {
            "/v1/morphiecore/capabilities" => OTHER; get(crate::ingress::capabilities::retrieve);
            "/v1/models" => OTHER; get(crate::ingress::models::list);
            "/typesafe/v1/models" => SYSTEM_ONE; get(crate::ingress::models::list_system_one);
            "/v1/morphiecore/models" => OTHER; get(crate::ingress::discovery::list);
            "/v1/morphiecore/models/{model}" => OTHER; get(crate::ingress::discovery::retrieve);
            "/v1/models/{model}" => OTHER; get(crate::ingress::models::retrieve), delete(crate::ingress::models::delete);
            "/v1/chat/completions" => Policy("chat", OpenAi, Eligible); post(chat);
            "/v1/responses" => Policy("responses", OpenAi, Eligible); post(responses);
            "/v1/responses/{response_id}" => OTHER; get(reject_stateful), delete(reject_stateful);
            "/v1/responses/{response_id}/input_items" => OTHER; get(reject_stateful);
            "/v1/messages" => Policy("messages", Messages, Eligible); post(messages);
            "/v1/interactions" => INTERACTIONS; post(interactions);
            "/v1/interactions/{id}" => INTERACTIONS; get(reject_interactions_stateful), delete(reject_interactions_stateful);
            "/v1/interactions/{id}/cancel" => INTERACTIONS; post(reject_interactions_stateful);
            "/v1/decisions" => Policy("decision", OpenAi, Eligible); post(crate::tasks::decisions::openai);
            "/typesafe/v1/systemone" => Policy("decision", SystemOne, Eligible); post(crate::tasks::decisions::system_one);
            "/v1/embeddings" => Policy("embeddings", OpenAi, Eligible); post(crate::tasks::embeddings::handle);
            "/v1/images/generations" => Policy("images", OpenAi, Eligible); post(crate::tasks::images::handle);
            "/v1/images/edits" => Policy("images", OpenAi, ImageEdit); post(crate::tasks::images::handle_edit);
            "/v1/audio/speech" => Policy("speech", OpenAi, Eligible); post(crate::tasks::speech::handle);
            "/v1/audio/transcriptions" => Policy("transcription", OpenAi, Eligible); post(crate::tasks::transcription::handle);
            "/v1/morphiecore/videos" => VIDEO; post(crate::tasks::video::submit);
            "/v1/morphiecore/videos/{id}" => VIDEO; get(crate::tasks::video::status);
            "/v1/morphiecore/videos/{id}/content" => VIDEO; get(crate::tasks::video::content);
            "/v1/files" => FILES; post(crate::tasks::files::create);
            "/v1/files/{id}" => FILES; get(crate::tasks::files::get), delete(crate::tasks::files::delete);
        }
    };
}

fn routes(state: Arc<Runtime>) -> Router {
    let auth = middleware::from_fn_with_state(state.clone(), authenticate);
    let fallback = Router::new()
        .fallback(|uri: axum::http::Uri| async move {
            let Policy(_, family, _) = fallback_policy(uri.path());
            family.error(ApiError::new(
                StatusCode::NOT_FOUND,
                crate::error::ErrorKind::NotFound,
            ))
        })
        .layer(auth.clone());
    // Axum applies layers outside-in, last added first. Install the policy
    // before authentication for every method, including the 405 fallback.
    macro_rules! register {
        ($($path:literal => $policy:expr; $($method:ident($handler:path)),+;)+) => {
            fallback$(.route($path, MethodRouter::new()$(.$method($handler))+
                .fallback(method_not_allowed)
                .layer::<_, std::convert::Infallible>(auth.clone())
                .layer(axum::Extension($policy))))+
        };
    }
    public_routes!(register).with_state(state)
}
async fn method_not_allowed(
    axum::Extension(Policy(_, family, _)): axum::Extension<Policy>,
) -> Response {
    family.error(ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        crate::error::ErrorKind::MethodNotAllowed,
    ))
}

#[test]
fn public_routes_match_openapi_in_both_directions() {
    use std::collections::BTreeSet;

    macro_rules! explicit_operations {
        ($($path:literal => $policy:expr; $($method:ident($handler:path)),+;)+) => {
            [$($(($path, stringify!($method)),)+)+]
        };
    }
    let registered = BTreeSet::from(public_routes!(explicit_operations));
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../../../docs/openapi.json")).unwrap();
    let mut documented = BTreeSet::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            if item.get(method).is_some() {
                documented.insert((path.as_str(), method));
            }
        }
    }
    assert_eq!(
        registered,
        documented,
        "missing from OpenAPI: {:?}; not registered: {:?}",
        registered.difference(&documented).collect::<Vec<_>>(),
        documented.difference(&registered).collect::<Vec<_>>(),
    );
}

impl Gateway {
    /// Embedding callers own listener security; `serve` enforces loopback itself.
    pub fn router(&self) -> Router {
        routes(self.state.clone())
    }
    pub fn shutdown(&self) {
        self.state.shutdown.cancel();
    }
    /// Own one listener and its credential maintenance for this runtime.
    pub async fn serve(
        self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err(std::io::Error::other("listener must be loopback"));
        }
        // Listener-future cancellation must also release detached body workers.
        let _owner = self.state.shutdown.clone().drop_guard();
        let router = self.router();
        let maintenance = self.clone();
        let storage_tasks = tokio_util::task::TaskTracker::new();
        let server = serve_connections(listener, router, ConnectionLimits::DEFAULT, async move {
            tokio::select! {
                _ = shutdown => {},
                _ = self.state.shutdown.cancelled() => {},
            }
            self.shutdown();
        });
        tokio::pin!(server);
        tokio::select! {
            biased;
            () = &mut server => {}
            _ = maintenance.renew_credentials(&storage_tasks) => server.await,
        };
        maintenance.shutdown();
        maintenance.state.request_tasks.close();
        maintenance.state.request_tasks.wait().await;
        // Cancellation stops Provider I/O, but queued filesystem commits must
        // preserve rotated material and release account locks before we return.
        storage_tasks.close();
        storage_tasks.wait().await;
        Ok(())
    }
}
/// Listener bounds that hold before request admission, independent of request permits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnectionLimits {
    /// Bounds a partial or idle keep-alive request head. It exceeds common client
    /// and proxy idle timeouts so the peer normally closes idle connections first.
    pub header_read: Duration,
    /// Accepted sockets, idle keep-alive included; excess peers wait in the backlog.
    pub connections: usize,
    /// Grace after shutdown before connections that are still open are dropped.
    pub drain: Duration,
}
impl ConnectionLimits {
    pub(crate) const DEFAULT: Self = Self {
        header_read: Duration::from_secs(90),
        // Above the largest request concurrency, below the usual 1024 descriptor limit.
        connections: 512,
        drain: Duration::from_secs(5),
    };
}
/// HTTP/1 accept loop. `axum::serve` installs no timer, which disables hyper's
/// header-read timeout and lets one partial head block graceful shutdown forever.
pub(crate) async fn serve_connections(
    mut listener: TcpListener,
    router: Router,
    limits: ConnectionLimits,
    shutdown: impl Future<Output = ()>,
) {
    use tokio_util::{sync::CancellationToken, task::TaskTracker};
    let slots = Arc::new(tokio::sync::Semaphore::new(limits.connections));
    let connections = TaskTracker::new();
    let draining = CancellationToken::new();
    let abort = CancellationToken::new();
    tokio::pin!(shutdown);
    loop {
        let slot = tokio::select! {
            biased;
            () = &mut shutdown => break,
            slot = slots.clone().acquire_owned() => slot,
        };
        let Ok(slot) = slot else { break };
        let (io, _) = tokio::select! {
            biased;
            () = &mut shutdown => break,
            // Retries transient accept errors, including descriptor exhaustion.
            accepted = axum::serve::Listener::accept(&mut listener) => accepted,
        };
        let service = hyper_util::service::TowerToHyperService::new(router.clone());
        let (draining, abort) = (draining.clone(), abort.clone());
        connections.spawn(async move {
            let _slot = slot;
            let mut builder = hyper::server::conn::http1::Builder::new();
            builder
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(limits.header_read);
            let connection = builder.serve_connection(hyper_util::rt::TokioIo::new(io), service);
            tokio::pin!(connection);
            // Connection errors are peer I/O outcomes; requests own their diagnostics.
            tokio::select! {
                biased;
                () = abort.cancelled() => {}
                _ = connection.as_mut() => {}
                () = draining.cancelled() => {
                    connection.as_mut().graceful_shutdown();
                    tokio::select! {
                        biased;
                        () = abort.cancelled() => {}
                        _ = connection.as_mut() => {}
                    }
                }
            }
        });
    }
    drop(listener);
    draining.cancel();
    connections.close();
    if tokio::time::timeout(limits.drain, connections.wait())
        .await
        .is_err()
    {
        abort.cancel();
        connections.wait().await;
    }
}
/// Keep experimental resource handlers unreachable after ingress authentication.
async fn reject_stateful() -> Response {
    ApiError::stateful_disabled().into_response()
}
/// Reject experimental stateful Interactions resources after ingress authentication.
async fn reject_interactions_stateful() -> Response {
    ApiError::stateful_disabled().into_interactions_response()
}
pub(crate) async fn authenticate(
    State(state): State<Arc<Runtime>>,
    mut request: Request,
    next: Next,
) -> Response {
    let policy = request
        .extensions()
        .get::<Policy>()
        .copied()
        .unwrap_or_else(|| fallback_policy(request.uri().path()));
    let request_id = state.request_ids.next();
    request.extensions_mut().insert(state.request_tasks.clone());
    if let Some(id) = &request_id {
        request.extensions_mut().insert(id.clone());
    }
    let Some(sink) = &state.diagnostics else {
        return authenticated(state, request, next, policy).await;
    };
    let observation = crate::diagnostics::request::RequestTrace::new(
        sink,
        policy.0,
        request_id.as_ref().map(|id| id.0.as_ref()),
    );
    let response = authenticated(state.clone(), request, next, policy)
        .instrument(observation.span())
        .with_subscriber(sink.dispatch())
        .await;
    observation.response(response)
}
async fn authenticated(
    state: Arc<Runtime>,
    mut request: Request,
    next: Next,
    Policy(operation, family, capture_policy): Policy,
) -> Response {
    let Some(agent) = state.auth.authenticate(request.headers()) else {
        tracing::warn!(name: "gateway.auth.rejected", target: "morphiecore.request",
            { error.type = "gateway.unauthorized" }, "authentication rejected");
        return family.error(ApiError::new(
            StatusCode::UNAUTHORIZED,
            crate::error::ErrorKind::Unauthorized,
        ));
    };
    request.extensions_mut().insert(agent.clone());
    let Some(diagnostics) = &state.diagnostics else {
        return next.run(request).await;
    };
    let request_id = request
        .extensions()
        .get::<crate::ingress::correlation::RequestId>()
        .cloned();
    let emitted = crate::diagnostics::Emitted::default();
    request.extensions_mut().insert(emitted.clone());
    let capture = state
        .capture
        .as_ref()
        .filter(|_| match capture_policy {
            Eligible => true,
            Excluded => false,
            ImageEdit => !crate::tasks::images::json_edit(request.headers()),
        })
        .map(|sink| sink.exchange());
    use crate::capture::Boundary;
    if let Some(capture) = &capture {
        let content_type = request
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let observation = capture.body(Boundary::ClientRequest, None, content_type);
        request.extensions_mut().insert(capture.clone());
        let (parts, body) = request.into_parts();
        request = Request::from_parts(parts, crate::capture::observe(body, observation));
    }
    let response = next.run(request).await;
    let error = response.extensions().get::<ApiError>();
    if response.status().as_u16() >= 400
        && !emitted.observed()
        && !error.is_some_and(|error| error.kind == crate::error::ErrorKind::Shutdown)
    {
        Trace::rejected(
            diagnostics,
            request_id.as_ref(),
            &agent,
            capture.clone(),
            operation,
            error.map_or("gateway.http_rejected", ApiError::diagnostic_code),
            response.status().as_u16(),
        );
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let observation = capture
        .as_ref()
        .map(|capture| capture.body(Boundary::ClientResponse, None, content_type));
    let (parts, body) = response.into_parts();
    let body = match observation {
        Some(capture) => crate::capture::observe(body, capture),
        None => body,
    };
    Response::from_parts(parts, body)
}
async fn chat(State(state): State<Arc<Runtime>>, request: Request) -> Response {
    handle(state, ClientProtocol::Chat, request)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn responses(State(state): State<Arc<Runtime>>, request: Request) -> Response {
    handle(state, ClientProtocol::Responses, request)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
/// Anthropic Messages clients (Claude Code); errors use Anthropic's envelope.
async fn messages(State(state): State<Arc<Runtime>>, request: Request) -> Response {
    handle(state, ClientProtocol::Messages, request)
        .await
        .unwrap_or_else(ApiError::into_messages_response)
}
/// Google Interactions clients (`google-genai`); errors use Google's Interactions envelope.
async fn interactions(State(state): State<Arc<Runtime>>, request: Request) -> Response {
    handle(state, ClientProtocol::Interactions, request)
        .await
        .unwrap_or_else(ApiError::into_interactions_response)
}
/// A request admitted before any upstream I/O.
struct Admitted {
    permit: tokio::sync::OwnedSemaphorePermit,
    conversation: crate::semantic::context::ConversationContext,
    entry: Arc<crate::BoundEntry>,
    request: crate::protocol::GenerationRequestEnvelope,
}
/// Bounded admission: concurrency, headers, body, then codec and task checks.
async fn admit(
    state: &Runtime,
    protocol: ClientProtocol,
    request: Request,
    deadline: tokio::time::Instant,
    trace: &mut Trace,
) -> Result<Admitted, ApiError> {
    let permit = admission::acquire_permit(state)?;
    admission::headers(request.headers(), state.limits.request_bytes)?;
    if protocol == ClientProtocol::Messages {
        admission::messages_version(request.headers())?;
    }
    let conversation = admission::conversation(request.headers())?;
    trace.generation_session(&conversation);
    let bytes = read_body(
        state,
        request.into_body(),
        state.limits.request_bytes,
        deadline,
        trace,
    )
    .await?;
    let (entry, request) = match protocol {
        ClientProtocol::Responses => admission::prepare_responses(state, &bytes, &trace.report)?,
        ClientProtocol::Interactions => {
            admission::prepare_interactions(state, &bytes, &trace.report)?
        }
        protocol => admission::prepare(state, protocol, &bytes, &trace.report)?,
    };
    Ok(Admitted {
        permit,
        conversation,
        entry,
        request,
    })
}
/// Collect within the earlier of the upload ceiling and total request deadline.
pub(crate) async fn read_body(
    state: &Runtime,
    body: axum::body::Body,
    limit: usize,
    deadline: tokio::time::Instant,
    trace: &mut Trace,
) -> Result<Vec<u8>, ApiError> {
    use crate::diagnostics::Outcome;
    use crate::execution::{AttemptError, attempt::DeadlineReason};
    let collect = admission::collect(body, limit);
    let body_deadline = tokio::time::Instant::now() + state.limits.body_timeout;
    let (until, reason, error) = if deadline <= body_deadline {
        (deadline, DeadlineReason::Exchange, ApiError::timeout())
    } else {
        (
            body_deadline,
            DeadlineReason::RequestBody,
            ApiError::new(
                StatusCode::REQUEST_TIMEOUT,
                crate::error::ErrorKind::RequestTimeout,
            ),
        )
    };
    let result = tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => {
            trace.outcome(Outcome::Shutdown);
            Err(ApiError::shutdown())
        }
        _ = tokio::time::sleep_until(until) => {
            trace.report.failure(None, &AttemptError::Deadline(reason));
            trace.outcome(Outcome::Timeout);
            Err(error)
        }
        result = collect => result,
    };
    if let Err(error) = &result {
        trace
            .report
            .request_failure(error.diagnostic_code(), error.status.as_u16());
    }
    result
}
pub(crate) async fn handle(
    state: Arc<Runtime>,
    protocol: ClientProtocol,
    request: Request,
) -> Result<Response, ApiError> {
    let started = tokio::time::Instant::now();
    let service_deadline = started + state.limits.exchange_timeout;
    let mut trace = Trace::for_request(state.diagnostics.as_ref(), &request);

    let Admitted {
        permit,
        conversation,
        entry,
        request: mut semantic,
    } = match admit(&state, protocol, request, service_deadline, &mut trace).await {
        Ok(admitted) => admitted,
        Err(error) => {
            if error.kind == crate::error::ErrorKind::Shutdown {
                trace.outcome(crate::diagnostics::Outcome::Shutdown);
            }
            trace
                .report
                .request_failure(error.diagnostic_code(), error.status.as_u16());
            return Err(error);
        }
    };
    semantic.conversation = Some(conversation);
    semantic.ignored_fields.clear();

    let timeout = entry
        .policy
        .total_timeout_ms
        .map(std::time::Duration::from_millis)
        .map_or(state.limits.exchange_timeout, |timeout| {
            timeout.min(state.limits.exchange_timeout)
        });
    let deadline = started + timeout;
    // Synchronous decoding and an immediately ready body can finish after the
    // clock expired without yielding to the deadline branch.
    if tokio::time::Instant::now() >= deadline {
        trace.outcome(crate::diagnostics::Outcome::Timeout);
        trace
            .report
            .request_failure(ApiError::timeout().diagnostic_code(), 504);
        return Err(ApiError::timeout());
    }
    let failed = (protocol == ClientProtocol::Responses && semantic.delivery.streaming())
        .then(|| entry.clone());
    match exchange::run(state, entry, semantic, deadline, permit, trace).await {
        Err(error) if error.streams_as_failed() && failed.is_some() => {
            failed_stream(&failed.expect("checked"), &error)
        }
        result => result,
    }
    .map(crate::ingress::capabilities::notice)
}
/// A Responses stream that failed before its first frame still answers as a
/// stream with a standard error event, without manufacturing a failed Response.
fn failed_stream(entry: &crate::BoundEntry, error: &ApiError) -> Result<Response, ApiError> {
    let mut delivery = crate::execution::ResponseDelivery::new(
        entry.client.clone(),
        entry.public.id.as_str(),
        Default::default(),
        Default::default(),
        crate::protocol::openai::obfuscation::Obfuscation::Disabled,
        true,
    );
    let frames = delivery
        .fail_stream(&error.body(), Default::default())
        .map_err(|_| *error)?;
    Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(frames.concat()))
        .map_err(|_| *error)
}
