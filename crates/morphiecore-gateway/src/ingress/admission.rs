//! Authenticated, bounded body collection and public-task admission before I/O.
use crate::{
    ApiError, BoundEntry, Runtime,
    protocol::{
        ClientProtocol, GenerationRequestEnvelope as Request,
        conversion::generation::ConversionBoundary,
    },
};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode},
};
use futures_util::StreamExt;
use std::sync::Arc;
pub(crate) fn acquire_permit(
    state: &Runtime,
) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    if state.shutdown.is_cancelled() {
        return Err(ApiError::shutdown());
    }
    state.permits.clone().try_acquire_owned().map_err(|_| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            crate::error::ErrorKind::GatewayBusy,
        )
    })
}
pub(crate) fn conversation(
    headers: &HeaderMap,
) -> Result<crate::semantic::context::ConversationContext, ApiError> {
    use crate::semantic::context::ConversationContext;
    // The neutral carrier wins, then generic Agent carriers. Native OpenCode
    // affinity precedes its session identity, which can differ for children/forks.
    let name = [
        "x-morphiecore-conversation-id",
        "x-session-id",
        "session_id",
        "session-id",
        "x-session-affinity",
        "x-opencode-session",
        "x-opencode-session-id",
    ]
    .into_iter()
    .find(|name| headers.contains_key(*name));
    if let Some(name) = name {
        let mut values = headers.get_all(name).iter();
        let value = values.next().expect("present");
        if values.next().is_some() || value.len() > 256 {
            return Err(ApiError::invalid());
        }
        return ConversationContext::conversation(value.to_str().map_err(|_| ApiError::invalid())?)
            .map_err(|_| ApiError::invalid());
    }
    // Authentication has already succeeded. This ID only groups this request;
    // it neither infers a conversation nor fills a cross-request cache key.
    let mut seed = [0_u8; 16];
    getrandom::fill(&mut seed).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            crate::error::ErrorKind::EntropyUnavailable,
        )
    })?;
    ConversationContext::independent_request(&format!("{:032x}", u128::from_be_bytes(seed)))
        .map_err(|_| ApiError::invalid())
}

pub(crate) fn headers(headers: &HeaderMap, limit: usize) -> Result<(), ApiError> {
    let mut types = headers.get_all("content-type").iter();
    let value = types.next().ok_or(ApiError::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        crate::error::ErrorKind::UnsupportedMediaType,
    ))?;
    if types.next().is_some() {
        return Err(ApiError::invalid());
    }
    let media: mime::Mime =
        value
            .to_str()
            .ok()
            .and_then(|v| v.parse().ok())
            .ok_or(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                crate::error::ErrorKind::UnsupportedMediaType,
            ))?;
    if media.type_() != mime::APPLICATION
        || media.subtype() != mime::JSON
        || media
            .params()
            .any(|(k, v)| k == mime::CHARSET && v != mime::UTF_8)
        || headers.contains_key("content-encoding")
    {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            crate::error::ErrorKind::UnsupportedMediaType,
        ));
    }
    if let Some(value) = headers.get("content-length") {
        let length = value
            .to_str()
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(ApiError::invalid())?;
        if length > limit as u64 {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                crate::error::ErrorKind::RequestTooLarge,
            ));
        }
    }
    Ok(())
}
pub(super) fn messages_version(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers.contains_key("anthropic-user-profile-id")
        || headers.contains_key("anthropic-workspace-id")
    {
        return Err(ApiError::invalid());
    }
    // The public contract selects the stable API, not caller-selected beta semantics.
    let mut versions = headers.get_all("anthropic-version").iter();
    if !versions.next().is_some_and(|v| {
        v.as_bytes() == b"2023-06-01"
            || v.as_bytes() == crate::protocol::anthropic::messages::API_VERSION.as_bytes()
    }) || versions.next().is_some()
    {
        return Err(ApiError::invalid());
    }
    Ok(())
}
pub(crate) async fn collect(body: Body, limit: usize) -> Result<Vec<u8>, ApiError> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| ApiError::invalid())?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                crate::error::ErrorKind::RequestTooLarge,
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
/// Ordinary codec admission without managed history.
pub(crate) fn prepare(
    state: &Runtime,
    protocol: ClientProtocol,
    bytes: &[u8],
    report: &crate::execution::report::Report,
) -> Result<(Arc<BoundEntry>, Request), ApiError> {
    prepare_in(state, protocol, bytes, report, |entry| {
        entry.client.decode_client_request(bytes)
    })
}
/// Admit stateless Responses; stateful requests require explicit rejection before dispatch.
pub(crate) fn prepare_responses(
    state: &Runtime,
    bytes: &[u8],
    report: &crate::execution::report::Report,
) -> Result<(Arc<BoundEntry>, Request), ApiError> {
    use crate::protocol::openai::{GenerationApi, responses::envelope};
    let value = crate::protocol::json::decode(bytes).map_err(invalid_request(report))?;
    if envelope::is_stateful_request(&value).map_err(invalid_request(report))? {
        return Err(ApiError::stateful_disabled());
    }
    prepare_in(state, ClientProtocol::Responses, bytes, report, |entry| {
        let request = entry.client.decode_client_request(bytes)?;
        request.task.fidelity.check_wire_item_ids(
            request.task.semantic.items(),
            false,
            GenerationApi::Responses,
        )?;
        Ok(request)
    })
}
/// Admit stateless Interactions; stateful requests require explicit rejection before dispatch.
pub(crate) fn prepare_interactions(
    state: &Runtime,
    bytes: &[u8],
    report: &crate::execution::report::Report,
) -> Result<(Arc<BoundEntry>, Request), ApiError> {
    use crate::protocol::google::interactions::client;
    if client::is_stateful_request(bytes).map_err(invalid_request(report))? {
        return Err(ApiError::stateful_disabled());
    }
    prepare_in(
        state,
        ClientProtocol::Interactions,
        bytes,
        report,
        |entry| entry.client.decode_client_request(bytes),
    )
}
fn prepare_in(
    state: &Runtime,
    family: crate::protocol::ClientProtocol,
    bytes: &[u8],
    report: &crate::execution::report::Report,
    decode: impl FnOnce(&BoundEntry) -> Result<Request, crate::protocol::CodecError>,
) -> Result<(Arc<BoundEntry>, Request), ApiError> {
    // Only envelope identity is inspected here; semantic interpretation starts
    // after resolving the trusted Public Model/task. Duplicate keys remain errors.
    let value = crate::protocol::json::decode(bytes).map_err(invalid_request(report))?;
    let model = value
        .get("model")
        .and_then(serde_json::Value::as_str)
        .ok_or(ApiError::invalid())?;
    let entry = state
        .entries
        .get(&(family, model.into()))
        .ok_or(ApiError::new(
            StatusCode::NOT_FOUND,
            crate::error::ErrorKind::ModelNotFound,
        ))?
        .clone();
    let mut request = decode(&entry).map_err(invalid_request(report))?;
    crate::execution::replay::open_from_client(&mut request).map_err(invalid_request(report))?;
    // Decode/replay validation is one checked intake unit. Later public
    // admission cannot erase it or assign it to a candidate attempt.
    report.intake(std::mem::take(&mut request.task.evidence));
    crate::execution::admit(&entry.public, &request).map_err(|error| {
        report.failure(Some(ConversionBoundary::RequestProject), &error);
        ApiError::invalid()
    })?;
    Ok((entry, request))
}
/// Record an undecodable request and answer with the generic invalid-request error.
fn invalid_request(
    report: &crate::execution::report::Report,
) -> impl Fn(crate::protocol::CodecError) -> ApiError + '_ {
    |error| {
        report.failure(
            Some(ConversionBoundary::RequestDecode),
            &crate::execution::AttemptError::Codec(error),
        );
        ApiError::invalid()
    }
}
