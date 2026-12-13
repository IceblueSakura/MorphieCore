//! Explicit OpenAI file authority. The SQLite index authorizes every public ID.
mod spool;
#[cfg(test)]
mod tests;

use super::{exchange::Receiver, images::BoundImage, lifecycle::Admission};
use crate::{
    ApiError, Gateway, Limits, Runtime, StartupError, body,
    diagnostics::{Stage, Trace, upstream::Response as ObservedResponse},
    error::ErrorKind,
    execution::UpstreamRequest,
    ingress::auth::AuthenticatedAgent,
    protocol::openai::files as wire,
    provider::{CredentialKind, ProviderDefinition, ProviderOperation},
    startup::credentials::Source,
};
use axum::{
    extract::{Path as RoutePath, Request, State},
    http::{Method, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use morphiecore_runtime::file_index::{
    self, DeleteLease, FileIndex, Key, Record, Reservation, UseLease,
};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use tokio::time::Instant;

const MODEL: &str = "gpt-image-2.6-flare";
const JSON_BYTES: usize = 64 << 10;
const TIMEOUT_MS: u64 = 60_000;
const OPERATION: ProviderOperation = ProviderOperation::Files;

pub(crate) struct Service {
    index: FileIndex,
    provider: ProviderDefinition,
    account: String,
    source: Source,
    scope: [u8; 32],
}

impl Gateway {
    pub(crate) fn configure_files(
        &mut self,
        accounts: &crate::account::BoundAccounts,
        name: &str,
        directory: &Path,
        activate: bool,
    ) -> Result<(), StartupError> {
        let configured = accounts
            .account("openai", name)
            .filter(|a| a.enabled)
            .ok_or(StartupError::Credentials)?;
        let crate::account::AccountCredential::ApiKey(access) = &configured.credential else {
            return Err(StartupError::Credentials);
        };
        let provider = &configured.provider;
        // This slice is qualified only at the native Platform API root.
        if provider.origin.as_str() != "https://api.openai.com"
            || provider.entry(OPERATION).is_none_or(|entry| {
                entry.path.as_str() != "/v1/files" || entry.auth.kind() != CredentialKind::ApiKey
            })
            || provider
                .entry(ProviderOperation::ImagesEdit)
                .is_none_or(|e| e.path.as_str() != "/v1/images/edits")
        {
            return Err(StartupError::Binding);
        }
        let source = Source::ManagedKey(access.clone());
        let scope = scope(provider, name, &source).ok_or(StartupError::Binding)?;
        let runtime = Arc::get_mut(&mut self.state).ok_or(StartupError::Binding)?;
        if !runtime.images.get(MODEL).is_some_and(
            |entries| matches!(entries.as_slice(), [entry] if image_scope(entry) == Some(scope)),
        ) {
            return Err(StartupError::Binding);
        }
        FileIndex::validate_path(directory)
            .map_err(|_| StartupError::Configuration("files.state_dir"))?;
        if activate {
            runtime.files = Some(Arc::new(Service {
                index: FileIndex::open(directory)
                    .map_err(|_| StartupError::Configuration("files.state_dir"))?,
                provider: provider.clone(),
                account: name.into(),
                source,
                scope,
            }));
        }
        Ok(())
    }
}

fn scope(provider: &ProviderDefinition, account: &str, source: &Source) -> Option<[u8; 32]> {
    let mut scope = Sha256::new();
    scope.update(b"morphiecore.files.binding.v1");
    for value in [
        provider.id.as_str(),
        provider.origin.as_str(),
        provider.entry(OPERATION)?.path.as_str(),
        provider.entry(ProviderOperation::ImagesEdit)?.path.as_str(),
        account,
        &source.provenance(),
    ] {
        scope.update((value.len() as u64).to_le_bytes());
        scope.update(value.as_bytes());
    }
    Some(scope.finalize().into())
}
fn image_scope(entry: &BoundImage) -> Option<[u8; 32]> {
    if entry.route.model.as_str() != MODEL
        || entry.route.endpoint.profile != crate::adapter::images::UpstreamAdapter::GptImage
    {
        return None;
    }
    scope(&entry.provider, entry.account.as_deref()?, &entry.secret)
}

pub(super) async fn authorize_edit(
    runtime: &Runtime,
    owner: Arc<str>,
    id: &str,
    entry: &BoundImage,
) -> Result<UseLease, ApiError> {
    let service = runtime.files.as_ref().ok_or_else(missing)?;
    if image_scope(entry) != Some(service.scope) {
        return Err(missing());
    }
    service
        .index
        .use_file(service.key(id, owner)?)
        .await
        .map_err(index_error)
}

impl Service {
    fn key(&self, id: &str, owner: Arc<str>) -> Result<Key, ApiError> {
        if !file_index::public_id(id) {
            return Err(missing());
        }
        Ok(Key {
            id: id.into(),
            owner,
            scope: self.scope,
        })
    }
    fn path(&self, id: Option<&str>) -> Result<String, ApiError> {
        let base = self
            .provider
            .entry(OPERATION)
            .ok_or_else(ApiError::upstream)?
            .path
            .as_str();
        match id {
            Some(id) if wire::valid_id(id) => Ok(format!("{base}/{id}")),
            Some(_) => Err(ApiError::upstream()),
            None => Ok(base.into()),
        }
    }
    async fn prepare(
        &self,
        path: String,
        method: &'static str,
        upload: Option<&spool::Upload>,
    ) -> Result<(UpstreamRequest, Vec<u8>), ApiError> {
        let (secret, _) = self.source.resolve_for_request().await?;
        let auth = self
            .provider
            .entry(OPERATION)
            .ok_or_else(ApiError::upstream)?
            .auth;
        let mut headers = vec![("accept".into(), "application/json".into())];
        let (body, trailer) = if let Some(upload) = upload {
            let boundary = random_id("morphiecore-")?;
            headers.push((
                "content-type".into(),
                format!("multipart/form-data; boundary={boundary}"),
            ));
            (
                wire::multipart_head(&boundary, &upload.name, upload.ttl).into_bytes(),
                format!("\r\n--{boundary}--\r\n").into_bytes(),
            )
        } else {
            (vec![], vec![])
        };
        Ok((
            UpstreamRequest {
                origin: self.provider.origin.as_str().into(),
                method,
                path,
                safe_headers: headers,
                auth_header: auth.auth_header(&secret),
                body,
            },
            trailer,
        ))
    }
}

pub(super) fn owner(request: &Request) -> Result<Arc<str>, ApiError> {
    request
        .extensions()
        .get::<AuthenticatedAgent>()
        .map(|a| a.agent_id.clone())
        .ok_or(ApiError::new(
            StatusCode::UNAUTHORIZED,
            ErrorKind::Unauthorized,
        ))
}
fn missing() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorKind::NotFound)
}
fn index_error(error: file_index::Error) -> ApiError {
    match error {
        file_index::Error::Missing => missing(),
        file_index::Error::Busy => ApiError::new(StatusCode::CONFLICT, ErrorKind::FileInUse),
        file_index::Error::Capacity => {
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, ErrorKind::GatewayBusy)
        }
        file_index::Error::Storage => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorKind::Unavailable)
        }
    }
}
fn random_id(prefix: &str) -> Result<String, ApiError> {
    let mut seed = [0; 16];
    getrandom::fill(&mut seed).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorKind::EntropyUnavailable,
        )
    })?;
    Ok(format!("{prefix}{:032x}", u128::from_be_bytes(seed)))
}

pub(crate) async fn create(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    create_file(runtime, request)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn create_file(runtime: Arc<Runtime>, request: Request) -> Result<Response, ApiError> {
    let service = runtime.files.clone().ok_or_else(missing)?;
    let owner = owner(&request)?;
    let admitted = Admission::begin(&runtime, &request)?;
    let body_deadline = Instant::now() + runtime.limits.body_timeout;
    let exchange_deadline = admitted.deadline(&runtime.limits, TIMEOUT_MS);
    let upload = tokio::select! {
        biased;
        _ = runtime.shutdown.cancelled() => return Err(ApiError::shutdown()),
        result = tokio::time::timeout_at(body_deadline.min(exchange_deadline),
            spool::collect(request, service.index.directory(), runtime.limits.request_bytes.min(wire::MAX_UPLOAD_BYTES))) => {
            result.map_err(|_| if body_deadline < exchange_deadline {
                ApiError::new(StatusCode::REQUEST_TIMEOUT, ErrorKind::RequestTimeout)
            } else { ApiError::timeout() })??
        }
    };
    let key = service.key(&random_id("file-mc_")?, owner)?;
    let reservation = service.index.reserve().await.map_err(index_error)?;
    admitted
        .respond_with(
            &runtime,
            TIMEOUT_MS,
            body::ResponseType::Json,
            Exchange {
                runtime: runtime.clone(),
                service,
                operation: Operation::Create {
                    key,
                    upload,
                    reservation,
                },
            },
        )
        .await
}

pub(crate) async fn get(
    State(runtime): State<Arc<Runtime>>,
    RoutePath(id): RoutePath<String>,
    request: Request,
) -> Response {
    get_file(runtime, request, &id)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn get_file(runtime: Arc<Runtime>, request: Request, id: &str) -> Result<Response, ApiError> {
    let service = runtime.files.as_ref().ok_or_else(missing)?;
    if request.method() != Method::GET {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorKind::MethodNotAllowed,
        ));
    }
    let key = service.key(id, owner(&request)?)?;
    let (_admission, _, _) = Admission::upload(&runtime, request, 0, |_, _| Ok(())).await?;
    let record = service.index.get(key).await.map_err(index_error)?;
    let bytes = metadata(&record, runtime.limits.response_bytes)?;
    Ok((
        [(CACHE_CONTROL, "no-store")],
        [("content-type", "application/json")],
        bytes,
    )
        .into_response())
}

pub(crate) async fn delete(
    State(runtime): State<Arc<Runtime>>,
    RoutePath(id): RoutePath<String>,
    request: Request,
) -> Response {
    delete_file(runtime, request, &id)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn delete_file(
    runtime: Arc<Runtime>,
    request: Request,
    id: &str,
) -> Result<Response, ApiError> {
    let service = runtime.files.clone().ok_or_else(missing)?;
    let key = service.key(id, owner(&request)?)?;
    let (admitted, _, _) = Admission::upload(&runtime, request, 0, |_, _| Ok(())).await?;
    admitted
        .respond_with(
            &runtime,
            TIMEOUT_MS,
            body::ResponseType::Json,
            Exchange {
                runtime: runtime.clone(),
                service,
                operation: Operation::Delete(key),
            },
        )
        .await
}

enum Operation {
    Create {
        key: Key,
        upload: spool::Upload,
        reservation: Reservation,
    },
    Delete(Key),
}
struct Exchange {
    runtime: Arc<Runtime>,
    service: Arc<Service>,
    operation: Operation,
}
impl body::Produce for Exchange {
    async fn produce(
        self,
        limits: &Limits,
        deadline: Instant,
        lane: &body::Lane<'_>,
        trace: &mut Trace,
    ) -> Result<(), ApiError> {
        let Self {
            runtime,
            service,
            operation,
        } = self;
        trace.begin_candidate(1);
        trace.executor(service.provider.id.as_str());
        trace.named_account(Some(service.account.as_str()));
        let result = async {
            let bytes = match operation {
                Operation::Create {
                    key,
                    upload,
                    reservation,
                } => {
                    let (prepared, trailer) = service
                        .prepare(service.path(None)?, "POST", Some(&upload))
                        .await?;
                    let timeout = remaining(deadline)?;
                    trace.stage(Stage::Connect);
                    trace.sent();
                    let response = trace
                        .observe_http(runtime.transport.send_file(
                            prepared,
                            upload.file,
                            upload.bytes,
                            trailer,
                            timeout,
                        ))
                        .await
                        .map_err(ApiError::transport_fact)?;
                    let body = collect(response, limits, trace).await?;
                    let native = wire::decode_metadata(&body).map_err(|_| ApiError::malformed())?;
                    if native.name != upload.name
                        || native.bytes != upload.bytes
                        || native.expires.checked_sub(native.created) != Some(upload.ttl)
                    {
                        return Err(ApiError::malformed());
                    }
                    let record = Record::new(
                        key.id.clone(),
                        native.id,
                        native.name,
                        native.bytes,
                        native.created,
                        native.expires,
                        native.processed,
                    );
                    let bytes = metadata(&record, limits.response_bytes)?;
                    service
                        .index
                        .insert(key, record, reservation)
                        .await
                        .map_err(index_error)?;
                    bytes
                }
                Operation::Delete(key) => {
                    let lease = service.index.begin_delete(key).await.map_err(index_error)?;
                    delete_native(&runtime, &service, &lease, deadline, trace).await?;
                    let id = service
                        .index
                        .finish_delete(lease)
                        .await
                        .map_err(index_error)?;
                    encode(wire::encode_deleted(&id), limits.response_bytes)?
                }
            };
            body::send_final_frame(lane, bytes, trace).await
        }
        .await;
        trace.end_candidate(result.as_ref().err().map(ApiError::diagnostic_code), false);
        result.map_err(|e| e.bound_task_retry_hint(limits.retry_hint_horizon))
    }
}
async fn delete_native(
    runtime: &Runtime,
    service: &Service,
    lease: &DeleteLease,
    deadline: Instant,
    trace: &mut Trace,
) -> Result<(), ApiError> {
    let path = service.path(Some(&lease.record.upstream))?;
    if lease.reconcile {
        let response = send(runtime, service, path.clone(), "GET", deadline, trace).await?;
        if response.status() == StatusCode::NOT_FOUND {
            trace.head(404);
            return Ok(());
        }
        let body = collect(response, &runtime.limits, trace).await?;
        let native = wire::decode_metadata(&body).map_err(|_| ApiError::malformed())?;
        if native.id != lease.record.upstream
            || native.name != lease.record.name
            || native.bytes != lease.record.bytes
            || native.created != lease.record.created
            || native.expires != lease.record.expires
        {
            return Err(ApiError::malformed());
        }
    }
    let response = send(runtime, service, path, "DELETE", deadline, trace).await?;
    let body = collect(response, &runtime.limits, trace).await?;
    wire::confirm_delete(&body, &lease.record.upstream).map_err(|_| ApiError::malformed())
}
async fn send(
    runtime: &Runtime,
    service: &Service,
    path: String,
    method: &'static str,
    deadline: Instant,
    trace: &mut Trace,
) -> Result<ObservedResponse, ApiError> {
    let (prepared, _) = service.prepare(path, method, None).await?;
    let timeout = remaining(deadline)?;
    trace.stage(Stage::Connect);
    trace.sent();
    trace
        .send_http(&runtime.transport, prepared, timeout)
        .await
        .map_err(ApiError::transport_fact)
}
fn remaining(deadline: Instant) -> Result<std::time::Duration, ApiError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(ApiError::timeout)
}
async fn collect(
    response: ObservedResponse,
    limits: &Limits,
    trace: &mut Trace,
) -> Result<Vec<u8>, ApiError> {
    let receiver = Receiver::new(response, limits.response_bytes.min(JSON_BYTES), trace)?;
    receiver.require_media("application/json")?;
    receiver.collect(trace).await
}
fn metadata(record: &Record, limit: usize) -> Result<bytes::Bytes, ApiError> {
    encode(
        wire::encode_metadata(
            &record.id,
            &record.name,
            record.bytes,
            record.created,
            record.expires,
            record.processed,
        ),
        limit,
    )
}
fn encode(value: serde_json::Value, limit: usize) -> Result<bytes::Bytes, ApiError> {
    let bytes = serde_json::to_vec(&value).map_err(|_| ApiError::upstream())?;
    if bytes.len() > limit {
        return Err(ApiError::upstream());
    }
    Ok(bytes.into())
}
