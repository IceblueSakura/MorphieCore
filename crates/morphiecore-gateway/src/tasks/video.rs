//! A single-account async video job. IDs, polling leases and credentials are not codec state.
#[cfg(test)]
mod tests;
use super::{
    BoundTask, TaskRoute, exchange,
    lifecycle::{Admission, TaskOutput},
};
use crate::{
    ApiError, Credentials, Limits, Runtime, StartupError, VideoEntry, body,
    diagnostics::{Stage, Trace},
    error::ErrorKind,
    execution::task::PreparedTaskRequest,
    ingress::{admission, auth::AuthenticatedAgent},
    protocol::video as wire,
    provider::{
        CredentialBindingId, CredentialKind, EndpointPath, ProviderDefinition, ProviderId,
        ProviderOperation,
    },
    semantic::task::video_generation::JobState,
    topology::{
        CompiledTopology, ExecutionContract,
        video::{Profile, VideoRoute},
    },
    transport::http::OssVideoUrl,
};
use axum::{
    extract::{Path, Request, State},
    http::{Method, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use bytes::{Bytes, BytesMut};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

const OPERATION: ProviderOperation = ProviderOperation::Videos;
const JSON_LIMIT: usize = 64 << 10;
const JOB_TTL: Duration = Duration::from_secs(3600);
const POLL_INTERVAL: Duration = Duration::from_secs(10);
const MAX_JOBS: usize = 256;
pub(crate) type BoundVideo = BoundTask<VideoRoute>;

impl TaskRoute for VideoRoute {
    fn target(&self) -> (&ProviderId, &CredentialBindingId) {
        (&self.provider, &self.credential)
    }
    fn retarget(&mut self, provider: &ProviderDefinition) -> Result<(), StartupError> {
        if provider.id != self.provider
            || [OPERATION, self.profile.poll_operation()]
                .into_iter()
                .any(|operation| {
                    provider
                        .entry(operation)
                        .is_none_or(|e| e.auth.kind() != CredentialKind::ApiKey)
                })
        {
            return Err(StartupError::Binding);
        }
        Ok(())
    }
    fn delivery(&self) -> (&str, &str, &ExecutionContract) {
        (self.model.as_str(), self.upstream_model, &self.execution)
    }
}

pub(crate) fn bind(
    topology: &CompiledTopology,
    entries: Vec<VideoEntry>,
    credentials: &Credentials,
) -> Result<BTreeMap<String, Arc<BoundVideo>>, StartupError> {
    super::bind(
        topology,
        entries,
        credentials,
        |e: &VideoEntry| topology.video_route(&e.model),
        |e| &e.model,
    )
}

#[derive(Clone)]
pub(crate) struct Jobs {
    slots: Arc<Semaphore>,
    items: Arc<Mutex<BTreeMap<String, Arc<Job>>>>,
}
impl Default for Jobs {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_JOBS)),
            items: Arc::default(),
        }
    }
}
struct Job {
    id: String,
    upstream_id: String,
    agent: AuthenticatedAgent,
    entry: Arc<BoundVideo>,
    expires: Instant,
    view: Mutex<View>,
    _slot: OwnedSemaphorePermit,
}
struct View {
    state: JobState,
    artifact: Option<OssVideoUrl>,
    next_poll: Instant,
    polling: bool,
}
struct Poll(Arc<Job>);
impl Drop for Poll {
    fn drop(&mut self) {
        self.0.view.lock().expect("video view").polling = false;
    }
}
impl Job {
    fn status_or_poll(self: &Arc<Self>) -> Result<JobState, Poll> {
        let mut view = self.view.lock().expect("video view");
        let now = Instant::now();
        if view.state.is_terminal() || view.polling || now < view.next_poll {
            return Ok(view.state);
        }
        view.next_poll = now + POLL_INTERVAL;
        view.polling = true;
        Err(Poll(self.clone()))
    }
    fn update(&self, state: JobState, artifact: Option<OssVideoUrl>) -> JobState {
        let mut view = self.view.lock().expect("video view");
        if !(view.state == JobState::InProgress && state == JobState::Pending) {
            view.state = state;
            view.artifact = artifact;
        }
        view.state
    }
}

impl Jobs {
    fn reserve(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        let now = Instant::now();
        self.items
            .lock()
            .expect("video jobs")
            .retain(|_, j| now < j.expires);
        self.slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, ErrorKind::GatewayBusy))
    }
    fn insert(&self, job: Job) -> Result<(), ApiError> {
        let mut items = self.items.lock().expect("video jobs");
        let Entry::Vacant(slot) = items.entry(job.id.clone()) else {
            return Err(entropy_error());
        };
        slot.insert(Arc::new(job));
        Ok(())
    }
    fn find(&self, id: &str, agent: &AuthenticatedAgent) -> Result<Arc<Job>, ApiError> {
        if id.len() != 36 || !id.starts_with("vid_") {
            return Err(not_found());
        }
        self.items
            .lock()
            .expect("video jobs")
            .get(id)
            .filter(|job| job.agent == *agent && Instant::now() < job.expires)
            .cloned()
            .ok_or_else(not_found)
    }
}
fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorKind::NotFound)
}
fn entropy_error() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        ErrorKind::EntropyUnavailable,
    )
}
fn agent(request: &Request) -> Result<AuthenticatedAgent, ApiError> {
    request
        .extensions()
        .get::<AuthenticatedAgent>()
        .cloned()
        .ok_or(ApiError::new(
            StatusCode::UNAUTHORIZED,
            ErrorKind::Unauthorized,
        ))
}

pub(crate) async fn submit(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    submit_job(runtime, request)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn submit_job(runtime: Arc<Runtime>, request: Request) -> Result<Response, ApiError> {
    if runtime.videos.is_empty() {
        return Err(not_found());
    }
    let agent = agent(&request)?;
    let limit = runtime
        .limits
        .request_bytes
        .min(crate::topology::video::REQUEST_BYTES);
    let (admitted, _, bytes) =
        Admission::upload(&runtime, request, limit, admission::headers).await?;
    let request = wire::decode_request(&bytes).map_err(|_| ApiError::invalid())?;
    let entry = runtime
        .videos
        .get(&request.model)
        .cloned()
        .ok_or(ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorKind::ModelNotFound,
        ))?;
    if request.task.seconds < entry.route.minimum_seconds {
        return Err(ApiError::invalid());
    }
    let mut headers = vec![
        ("accept".into(), "application/json".into()),
        ("content-type".into(), "application/json".into()),
    ];
    let native = match entry.route.profile {
        Profile::OpenRouter => wire::openrouter_request(request.task, entry.route.upstream_model),
        Profile::TokenPlan => {
            headers.push(("x-dashscope-async".into(), "enable".into()));
            wire::token_plan_request(request.task, entry.route.upstream_model)
        }
    };
    let body = serde_json::to_vec(&native).map_err(|_| ApiError::invalid())?;
    if body.len() > limit {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorKind::RequestTooLarge,
        ));
    }
    let path = entry
        .provider
        .entry(OPERATION)
        .ok_or_else(ApiError::upstream)?
        .path
        .clone();
    let prepared = PreparedTaskRequest::new(&entry.provider, path, OPERATION, headers, body);
    let mut seed = [0; 16];
    getrandom::fill(&mut seed).map_err(|_| entropy_error())?;
    let output = Output::Submit {
        id: format!("vid_{:032x}", u128::from_be_bytes(seed)),
        agent,
        slot: runtime.video_jobs.reserve()?,
        jobs: runtime.video_jobs.clone(),
        entry: entry.clone(),
    };
    admitted.respond(runtime, entry, prepared, output).await
}

pub(crate) async fn status(
    State(runtime): State<Arc<Runtime>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    read_job(runtime, &id, request, false)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
pub(crate) async fn content(
    State(runtime): State<Arc<Runtime>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    read_job(runtime, &id, request, true)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn read_job(
    runtime: Arc<Runtime>,
    id: &str,
    request: Request,
    content: bool,
) -> Result<Response, ApiError> {
    // Axum can route HEAD through GET. HEAD never starts an upstream request.
    if request.method() != Method::GET {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorKind::MethodNotAllowed,
        ));
    }
    let job = runtime.video_jobs.find(id, &agent(&request)?)?;
    let (admitted, _, _) = Admission::upload(&runtime, request, 0, |_, _| Ok(())).await?;
    let entry = job.entry.clone();
    let output = if content {
        let artifact = {
            let view = job.view.lock().expect("video view");
            if view.state != JobState::Completed {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorKind::VideoNotReady,
                ));
            }
            view.artifact.clone()
        };
        if entry.route.profile == Profile::TokenPlan {
            let url = artifact.ok_or_else(ApiError::upstream)?;
            return admitted
                .respond_with(
                    &runtime,
                    entry.route.execution.timeout_ms,
                    body::ResponseType::Mp4,
                    OssDownload {
                        runtime: runtime.clone(),
                        entry,
                        url,
                    },
                )
                .await;
        }
        Output::Content
    } else {
        match job.status_or_poll() {
            Ok(state) => {
                return Ok((
                    [(CACHE_CONTROL, "no-store")],
                    [("content-type", "application/json")],
                    job_json(&job.id, &job.entry, state, runtime.limits.response_bytes)?,
                )
                    .into_response());
            }
            Err(poll) => Output::Poll(poll),
        }
    };
    let operation = entry.route.profile.poll_operation();
    let base = entry
        .provider
        .entry(operation)
        .ok_or_else(ApiError::upstream)?
        .path;
    let suffix = if content { "/content" } else { "" };
    let path = EndpointPath::new(&format!("{}/{}{suffix}", base.as_str(), job.upstream_id))
        .map_err(|_| ApiError::upstream())?;
    let accept = if content {
        "video/mp4"
    } else {
        "application/json"
    };
    let prepared = PreparedTaskRequest::get(
        &entry.provider,
        path,
        operation,
        vec![("accept".into(), accept.into())],
    );
    admitted.respond(runtime, entry, prepared, output).await
}

fn job_json(
    id: &str,
    entry: &BoundVideo,
    state: JobState,
    limit: usize,
) -> Result<Bytes, ApiError> {
    let body = serde_json::to_vec(&wire::job_response(id, entry.route.model.as_str(), state))
        .map_err(|_| ApiError::upstream())?;
    if body.len() > limit {
        return Err(ApiError::upstream());
    }
    Ok(body.into())
}

enum Output {
    Submit {
        id: String,
        agent: AuthenticatedAgent,
        slot: OwnedSemaphorePermit,
        jobs: Jobs,
        entry: Arc<BoundVideo>,
    },
    Poll(Poll),
    Content,
}
impl TaskOutput for Output {
    type Route = VideoRoute;
    fn response_type(&self) -> body::ResponseType {
        match self {
            Self::Submit { .. } => body::ResponseType::AcceptedJson,
            Self::Poll(_) => body::ResponseType::Json,
            Self::Content => body::ResponseType::Mp4,
        }
    }
    fn expected_status(&self, entry: &BoundVideo) -> u16 {
        if matches!(self, Self::Submit { .. }) && entry.route.profile == Profile::OpenRouter {
            202
        } else {
            200
        }
    }
    fn receive_limit(&self, _: &BoundVideo, _: &Limits, wire_limit: usize) -> usize {
        if matches!(self, Self::Content) {
            wire_limit
        } else {
            JSON_LIMIT.min(wire_limit)
        }
    }
    async fn publish(
        self,
        receiver: exchange::Receiver,
        entry: &BoundVideo,
        limits: &Limits,
        lane: &body::Lane<'_>,
        trace: &mut Trace,
    ) -> Result<(), ApiError> {
        if matches!(self, Self::Content) {
            return publish_mp4(receiver, false, lane, trace).await;
        }
        receiver.require_media("application/json")?;
        let bytes = receiver.collect(trace).await?;
        let result = match self {
            Self::Submit {
                id,
                agent,
                slot,
                jobs,
                entry: target,
            } => {
                let (observed, artifact) = observe(entry.route.profile, &bytes, None)?;
                let body = job_json(&id, entry, observed.state, limits.response_bytes)?;
                let now = Instant::now();
                jobs.insert(Job {
                    id,
                    upstream_id: observed.id,
                    agent,
                    entry: target,
                    expires: now + JOB_TTL,
                    view: Mutex::new(View {
                        state: observed.state,
                        artifact,
                        next_poll: now + POLL_INTERVAL,
                        polling: false,
                    }),
                    _slot: slot,
                })?;
                body
            }
            Self::Poll(poll) => {
                let job = &poll.0;
                let (observed, artifact) =
                    observe(entry.route.profile, &bytes, Some(&job.upstream_id))?;
                job_json(
                    &job.id,
                    entry,
                    job.update(observed.state, artifact),
                    limits.response_bytes,
                )?
            }
            Self::Content => unreachable!("handled above"),
        };
        body::send_final_frame(lane, result, trace).await
    }
}

fn observe(
    profile: Profile,
    bytes: &[u8],
    id: Option<&str>,
) -> Result<(wire::UpstreamJob, Option<OssVideoUrl>), ApiError> {
    let mut observed = match profile {
        Profile::OpenRouter => wire::decode_openrouter_job(bytes, id),
        Profile::TokenPlan => wire::decode_token_plan_job(bytes, id),
    }
    .map_err(|_| ApiError::malformed())?;
    let artifact = observed
        .artifact_url
        .take()
        .map(|url| OssVideoUrl::parse(&url).ok_or_else(ApiError::malformed))
        .transpose()?;
    Ok((observed, artifact))
}

struct OssDownload {
    runtime: Arc<Runtime>,
    entry: Arc<BoundVideo>,
    url: OssVideoUrl,
}

impl body::Produce for OssDownload {
    async fn produce(
        self,
        limits: &Limits,
        deadline: Instant,
        lane: &body::Lane<'_>,
        trace: &mut Trace,
    ) -> Result<(), ApiError> {
        let (model, upstream, execution) = self.entry.route.delivery();
        trace.begin_candidate(1);
        trace.models(model, upstream);
        trace.executor(self.entry.provider.id.as_str());
        trace.named_account(self.entry.account.as_deref());
        trace.stage(Stage::Connect);
        trace.sent();
        let result = async {
            let response =
                trace
                    .observe_http(self.runtime.transport.get_oss_video(
                        self.url,
                        deadline.saturating_duration_since(Instant::now()),
                    ))
                    .await
                    .map_err(ApiError::transport_fact)?;
            let receiver = exchange::Receiver::new(
                response,
                limits.response_bytes.min(execution.response_body_limit),
                trace,
            )?;
            publish_mp4(receiver, true, lane, trace).await
        }
        .await;
        trace.end_candidate(result.as_ref().err().map(ApiError::diagnostic_code), false);
        result.map_err(|error| error.bound_task_retry_hint(limits.retry_hint_horizon))
    }
}

async fn publish_mp4(
    mut receiver: exchange::Receiver,
    oss: bool,
    lane: &body::Lane<'_>,
    trace: &mut Trace,
) -> Result<(), ApiError> {
    if !(oss && receiver.require_media("application/octet-stream").is_ok()) {
        receiver.require_media("video/mp4")?;
    }
    // Verify the ISO BMFF file-type marker before publishing any bytes. Retain
    // only a small split prefix and one upstream frame; EOF settles the last one.
    let mut prefix = BytesMut::with_capacity(8);
    let mut tail = loop {
        let mut chunk = receiver
            .next(trace)
            .await?
            .ok_or_else(ApiError::malformed)?;
        if prefix.is_empty() && chunk.len() >= 8 {
            if &chunk[4..8] != b"ftyp" {
                return Err(ApiError::malformed());
            }
            break chunk;
        }
        prefix.extend_from_slice(&chunk.split_to((8 - prefix.len()).min(chunk.len())));
        if prefix.len() == 8 {
            if &prefix[4..] != b"ftyp" {
                return Err(ApiError::malformed());
            }
            if chunk.is_empty() {
                break prefix.freeze();
            }
            body::send_frame(lane, prefix.freeze(), trace).await?;
            break chunk;
        }
    };
    while let Some(chunk) = receiver.next(trace).await? {
        if !chunk.is_empty() {
            body::send_frame(lane, std::mem::replace(&mut tail, chunk), trace).await?;
        }
    }
    body::send_final_frame(lane, tail, trace).await
}
