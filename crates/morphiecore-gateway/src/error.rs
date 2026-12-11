//! Stable client errors never include upstream bodies, URLs, credentials or parser input.
use crate::{execution::failure::RecoveryDecision, protocol::failure::SourceFailureEvidence};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
/// Gateway failure meaning. Native wire spelling is a presentation, never policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ErrorKind {
    InvalidRequest,
    DecisionBlocked,
    DecisionRefused,
    VideoNotReady,
    FileInUse,
    StatefulApiDisabled,
    ReasoningHistoryRequired,
    Upstream,
    Timeout,
    Shutdown,
    ContextOverflow,
    Quota,
    RateLimit,
    Overloaded,
    Unavailable,
    CredentialUnavailable,
    EntropyUnavailable,
    GatewayBusy,
    UnsupportedMediaType,
    RequestTooLarge,
    RequestTimeout,
    ModelNotFound,
    NotFound,
    MethodNotAllowed,
    Unauthorized,
    ModelDeletionForbidden,
}
impl ErrorKind {
    pub const fn diagnostic_code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "gateway.invalid_request",
            Self::DecisionBlocked => "gateway.decision_blocked",
            Self::DecisionRefused => "gateway.decision_refused",
            Self::VideoNotReady => "gateway.video_not_ready",
            Self::FileInUse => "gateway.file_in_use",
            Self::StatefulApiDisabled => "gateway.stateful_api_disabled",
            Self::ReasoningHistoryRequired => "gateway.reasoning_history_required",
            Self::Upstream => "gateway.upstream",
            Self::Timeout => "gateway.timeout",
            Self::Shutdown => "gateway.shutdown",
            Self::ContextOverflow => "gateway.context_overflow",
            Self::Quota => "gateway.quota",
            Self::RateLimit => "gateway.rate_limit",
            Self::Overloaded => "gateway.overloaded",
            Self::Unavailable => "gateway.unavailable",
            Self::CredentialUnavailable => "gateway.credential_unavailable",
            Self::EntropyUnavailable => "gateway.entropy_unavailable",
            Self::GatewayBusy => "gateway.gateway_busy",
            Self::UnsupportedMediaType => "gateway.unsupported_media_type",
            Self::RequestTooLarge => "gateway.request_too_large",
            Self::RequestTimeout => "gateway.request_timeout",
            Self::ModelNotFound => "gateway.model_not_found",
            Self::NotFound => "gateway.not_found",
            Self::MethodNotAllowed => "gateway.method_not_allowed",
            Self::Unauthorized => "gateway.unauthorized",
            Self::ModelDeletionForbidden => "gateway.model_deletion_forbidden",
        }
    }
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::DecisionBlocked => "decision_blocked",
            Self::DecisionRefused => "decision_refused",
            Self::VideoNotReady => "video_not_ready",
            Self::FileInUse => "file_in_use",
            Self::StatefulApiDisabled => "stateful_api_disabled",
            Self::ReasoningHistoryRequired => "reasoning_history_required",
            Self::Upstream => "upstream_error",
            Self::Timeout => "upstream_timeout",
            Self::Shutdown => "shutting_down",
            Self::ContextOverflow => "context_length_exceeded",
            Self::Quota => "insufficient_quota",
            Self::RateLimit => "rate_limit_exceeded",
            Self::Overloaded => "server_is_overloaded",
            Self::Unavailable => "upstream_unavailable",
            Self::CredentialUnavailable => "credential_unavailable",
            Self::EntropyUnavailable => "entropy_unavailable",
            Self::GatewayBusy => "gateway_busy",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::RequestTooLarge => "request_too_large",
            Self::RequestTimeout => "request_timeout",
            Self::ModelNotFound => "model_not_found",
            Self::NotFound => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::Unauthorized => "unauthorized",
            Self::ModelDeletionForbidden => "model_deletion_forbidden",
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ApiError {
    pub status: StatusCode,
    pub kind: ErrorKind,
    /// Pure policy decision, independent of protocol presentation.
    pub recovery: RecoveryDecision,
    /// Upstream wait in seconds; Generation replaces downstream hints with route
    /// availability, and standalone tasks bound them by kind and horizon.
    pub retry_after: Option<u64>,
}
impl ApiError {
    pub const fn diagnostic_code(&self) -> &'static str {
        self.kind.diagnostic_code()
    }
    pub const fn code(&self) -> &'static str {
        self.kind.code()
    }
    pub const fn new(status: StatusCode, kind: ErrorKind) -> Self {
        Self {
            status,
            kind,
            recovery: RecoveryDecision {
                class: None,
                affects_health: false,
                retryable: false,
            },
            retry_after: None,
        }
    }
    pub const fn invalid() -> Self {
        Self::new(StatusCode::BAD_REQUEST, ErrorKind::InvalidRequest)
    }
    pub const fn stateful_disabled() -> Self {
        Self::new(StatusCode::BAD_REQUEST, ErrorKind::StatefulApiDisabled)
    }
    pub const fn upstream() -> Self {
        Self::new(StatusCode::BAD_GATEWAY, ErrorKind::Upstream)
    }
    pub const fn malformed() -> Self {
        Self {
            recovery: RecoveryDecision {
                class: Some(crate::provider::RecoveryClass::Malformed),
                affects_health: false,
                retryable: false,
            },
            ..Self::upstream()
        }
    }
    pub const fn timeout() -> Self {
        Self {
            recovery: RecoveryDecision {
                class: None,
                affects_health: false,
                retryable: false,
            },
            ..Self::new(StatusCode::GATEWAY_TIMEOUT, ErrorKind::Timeout)
        }
    }
    pub const fn shutdown() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, ErrorKind::Shutdown)
    }
    pub fn transport_fact(fact: crate::transport::http::TransportError) -> Self {
        use crate::transport::http::TransportError;
        let mut error = if matches!(
            fact,
            TransportError::Timeout | TransportError::ConnectTimeout
        ) {
            Self::timeout()
        } else {
            Self::upstream()
        };
        error.recovery = RecoveryDecision {
            class: fact
                .affects_health()
                .then_some(crate::provider::RecoveryClass::Transient),
            affects_health: fact.affects_health(),
            retryable: fact.retryable(),
        };
        error
    }
    pub fn interpret_source(
        provider: &str,
        status: u16,
        source: SourceFailureEvidence,
        retry_after: Option<u64>,
        observed_http: bool,
    ) -> (Self, SourceFailureEvidence) {
        let (recovery, source) =
            crate::execution::failure::classify_source(provider, status, source, observed_http);
        let mut error = Self::classified(status, source.kind, retry_after);
        error.recovery = recovery;
        (error, source)
    }
    pub fn status(status: u16) -> Self {
        Self::failure(status, b"", None)
    }
    /// A failed upstream reply, rendered as the class agents act on (roadmap Phase 2).
    pub fn failure(status: u16, body: &[u8], retry_after: Option<u64>) -> Self {
        Self::classified(
            status,
            crate::protocol::failure::classify_failure(status, body),
            retry_after,
        )
    }
    pub(super) fn classified(
        status: u16,
        kind: crate::protocol::failure::SourceFailureKind,
        retry_after: Option<u64>,
    ) -> Self {
        use crate::protocol::failure::SourceFailureKind;
        let mut error = match kind {
            SourceFailureKind::ContextOverflow => {
                Self::new(StatusCode::BAD_REQUEST, ErrorKind::ContextOverflow)
            }
            SourceFailureKind::Quota => Self::new(StatusCode::TOO_MANY_REQUESTS, ErrorKind::Quota),
            SourceFailureKind::RateLimit => Self {
                retry_after,
                ..Self::new(StatusCode::TOO_MANY_REQUESTS, ErrorKind::RateLimit)
            },
            SourceFailureKind::Overloaded => {
                Self::new(StatusCode::SERVICE_UNAVAILABLE, ErrorKind::Overloaded)
            }
            SourceFailureKind::Other => Self::upstream(),
        };
        error.recovery = RecoveryDecision::source(status, kind);
        error.retry_after = retry_after;
        error
    }
}
impl ApiError {
    /// Standalone tasks have no route availability to report, so only a
    /// rate-limit or overload hint within the horizon reaches the client.
    pub fn bound_task_retry_hint(mut self, horizon: std::time::Duration) -> Self {
        self.retry_after = self.retry_after.filter(|seconds| {
            matches!(self.kind, ErrorKind::RateLimit | ErrorKind::Overloaded)
                && *seconds > 0
                && std::time::Duration::from_secs(*seconds) <= horizon
        });
        self
    }
    /// Classified request failures returned as standard Responses error events.
    pub fn streams_as_failed(&self) -> bool {
        matches!(self.kind, ErrorKind::ContextOverflow | ErrorKind::Quota)
    }
    /// The OpenAI error envelope, for HTTP bodies and stream failure frames.
    pub fn body(&self) -> serde_json::Value {
        // OpenAI's codes and wording; pi matches the message, opencode the body.
        let (kind, message) = match self.kind {
            ErrorKind::FileInUse => (
                "invalid_request_error",
                "The file is currently in use.".into(),
            ),
            ErrorKind::VideoNotReady => (
                "invalid_request_error",
                "Video content is only available for completed jobs.".into(),
            ),
            ErrorKind::ReasoningHistoryRequired => (
                "invalid_request_error",
                "This target requires reasoning history for thinking-enabled tool use, but Standard Chat cannot return it. The gateway will not disable thinking automatically. Explicitly set reasoning_effort to none, or select a compatible model/API.".into(),
            ),
            ErrorKind::ContextOverflow => (
                "invalid_request_error",
                "Your input exceeds the context window of this model. Please adjust your input and try again.".into(),
            ),
            ErrorKind::Quota => (
                "insufficient_quota",
                "The upstream quota is exhausted; check the plan and billing details.".into(),
            ),
            ErrorKind::RateLimit => (
                "rate_limit_error",
                match self.retry_after {
                    Some(seconds) => format!("Rate limit reached. Please try again in {seconds}s."),
                    None => "Rate limit reached. Please try again later.".into(),
                },
            ),
            ErrorKind::Overloaded => (
                "server_error",
                "The upstream is overloaded. Please retry your request.".into(),
            ),
            ErrorKind::ModelNotFound => (
                "invalid_request_error",
                "The requested model does not exist or is not available for this endpoint.".into(),
            ),
            ErrorKind::Unauthorized => (
                "invalid_request_error",
                "Invalid or missing authentication credentials.".into(),
            ),
            ErrorKind::UnsupportedMediaType => (
                "invalid_request_error",
                "Unsupported media type or Content-Type header.".into(),
            ),
            ErrorKind::RequestTooLarge => (
                "invalid_request_error",
                "Request payload exceeds the maximum permitted size limit.".into(),
            ),
            ErrorKind::RequestTimeout => (
                "invalid_request_error",
                "Request intake timed out before completion.".into(),
            ),
            ErrorKind::Timeout => (
                "api_error",
                "The upstream request timed out.".into(),
            ),
            ErrorKind::Unavailable => (
                "api_error",
                "The upstream provider is temporarily unavailable.".into(),
            ),
            ErrorKind::CredentialUnavailable => (
                "api_error",
                "No valid credentials available for the target route.".into(),
            ),
            ErrorKind::Shutdown => (
                "server_error",
                "The gateway is shutting down and cannot accept new requests.".into(),
            ),
            ErrorKind::GatewayBusy => (
                "server_error",
                "The gateway is currently handling too many concurrent requests.".into(),
            ),
            ErrorKind::NotFound => (
                "invalid_request_error",
                "The requested resource was not found.".into(),
            ),
            ErrorKind::MethodNotAllowed => (
                "invalid_request_error",
                "HTTP method not allowed for this route.".into(),
            ),
            ErrorKind::ModelDeletionForbidden => (
                "invalid_request_error",
                "Model deletion is not permitted.".into(),
            ),
            ErrorKind::StatefulApiDisabled => (
                "invalid_request_error",
                "Stateful APIs are experimental and disabled. Submit complete history with store:false and no previous_response_id.".into(),
            ),
            _ if self.status.is_client_error() => (
                "invalid_request_error",
                format!("The request could not be completed ({}).", self.code()),
            ),
            _ => (
                "api_error",
                format!("The request could not be completed ({}).", self.code()),
            ),
        };
        json!({"error":{"message":message,"type":kind,"param":null,"code":self.code()}})
    }
}
impl ApiError {
    /// Anthropic's error envelope for Messages clients, with the wording Claude
    /// Code reacts to (context overflow reads "prompt is too long").
    pub fn into_messages_response(self) -> Response {
        let (status, body) = self.messages_error();
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                "www-authenticate",
                axum::http::HeaderValue::from_static("Bearer"),
            );
        }
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from(seconds));
        }
        response.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-store"),
        );
        response.extensions_mut().insert(self);
        response
    }
    /// Anthropic's status and `{"type":"error","error":…}` body.
    pub fn messages_error(&self) -> (StatusCode, serde_json::Value) {
        let (status, kind, message): (StatusCode, &str, String) = match self.kind {
            ErrorKind::ContextOverflow => (
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "prompt is too long: the input exceeds the context window of this model".into(),
            ),
            ErrorKind::Quota => (
                StatusCode::PAYMENT_REQUIRED,
                "billing_error",
                "The upstream credit balance is too low; check the plan and billing details."
                    .into(),
            ),
            ErrorKind::RateLimit => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "Rate limit reached. Please retry later.".into(),
            ),
            ErrorKind::Overloaded => (
                StatusCode::from_u16(529).expect("valid status"),
                "overloaded_error",
                "Overloaded".into(),
            ),
            ErrorKind::ModelNotFound => (
                StatusCode::NOT_FOUND,
                "not_found_error",
                "model_not_found: The requested model does not exist or is not available for this endpoint.".into(),
            ),
            ErrorKind::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid or missing authentication credentials.".into(),
            ),
            _ => {
                // https://platform.claude.com/docs/en/api/errors
                let kind = match self.status.as_u16() {
                    401 => "authentication_error",
                    403 => "permission_error",
                    404 => "not_found_error",
                    413 => "request_too_large",
                    429 => "rate_limit_error",
                    400..=499 => "invalid_request_error",
                    504 => "timeout_error",
                    _ => "api_error",
                };
                // The fixed class is the only diagnosis Messages clients can show.
                (
                    self.status,
                    kind,
                    format!("The request could not be completed ({}).", self.code()),
                )
            }
        };
        (
            status,
            json!({"type":"error","error":{"type":kind,"message":message}}),
        )
    }
    /// Google Interactions error envelope: `{"error":{"code":...,"message":...}}`.
    pub fn into_interactions_response(self) -> Response {
        let (status, body) = self.interactions_error();
        let mut response = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                "www-authenticate",
                axum::http::HeaderValue::from_static("Bearer"),
            );
        }
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from(seconds));
        }
        response.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-store"),
        );
        response.extensions_mut().insert(self);
        response
    }
    pub fn interactions_error(&self) -> (StatusCode, serde_json::Value) {
        let message = match self.kind {
            ErrorKind::ContextOverflow => {
                "The input exceeds the context window of this model.".into()
            }
            ErrorKind::Quota => "Insufficient quota to complete the request.".into(),
            ErrorKind::RateLimit => "Rate limit exceeded. Please retry later.".into(),
            ErrorKind::Overloaded => "The service is temporarily overloaded. Please retry later.".into(),
            ErrorKind::ModelNotFound => {
                "The requested model does not exist or is not available for this endpoint.".into()
            }
            ErrorKind::Unauthorized => "Invalid or missing authentication credentials.".into(),
            ErrorKind::StatefulApiDisabled => {
                "Stateful APIs are experimental and disabled. Submit complete history with store:false and no previous_interaction_id, background:true, or continuation_token.".into()
            }
            _ => format!("The request could not be completed ({}).", self.code()),
        };
        (
            self.status,
            json!({"error":{"code":self.code(),"message":message}}),
        )
    }
}
impl ApiError {
    pub fn into_system_one_response(self) -> Response {
        let mut response = self.into_response();
        let detail = match self.kind {
            ErrorKind::InvalidRequest => {
                *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
                json!([{"loc":["body"],"msg":"Invalid Decision request.","type":"value_error"}])
            }
            ErrorKind::Overloaded => {
                *response.status_mut() = StatusCode::from_u16(529).expect("valid status");
                json!("Overloaded.")
            }
            _ => json!(format!(
                "The request could not be completed ({}).",
                self.code()
            )),
        };
        *response.body_mut() = Json(json!({"detail":detail})).into_response().into_body();
        response
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(self.body())).into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from(seconds));
        }
        response.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-store"),
        );
        if self.status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                "www-authenticate",
                axum::http::HeaderValue::from_static("Bearer"),
            );
        }
        response.extensions_mut().insert(self);
        response
    }
}
/// Upstream `Retry-After` in seconds (delta or HTTP date), without policy caps.
pub(super) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    retry_after_at(headers, std::time::SystemTime::now())
}
fn retry_after_at(headers: &reqwest::header::HeaderMap, now: std::time::SystemTime) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .and_then(|v| {
            if v.bytes().all(|b| b.is_ascii_digit()) {
                // Overflow is still a valid wait that cannot fit this request's budget.
                Some(v.parse::<u64>().unwrap_or(u64::MAX))
            } else {
                httpdate::parse_http_date(v).ok().map(|date| {
                    let wait = date.duration_since(now).unwrap_or_default();
                    // A dispatch gate must not round a not-before date down.
                    wait.as_secs() + u64::from(wait.subsec_nanos() != 0)
                })
            }
        })
}

#[cfg(test)]
#[test]
fn retry_after_preserves_long_hints_without_rounding_dispatch_earlier() {
    use std::time::{Duration, UNIX_EPOCH};
    let mut headers = reqwest::header::HeaderMap::new();
    for (value, expected) in [
        ("0", Some(0)),
        ("86400", Some(86400)),
        ("86401", Some(86401)),
        ("000001", Some(1)),
        ("18446744073709551615", Some(u64::MAX)),
        ("18446744073709551616", Some(u64::MAX)),
        ("12x", None),
        ("-1", None),
    ] {
        headers.insert("retry-after", value.parse().unwrap());
        assert_eq!(retry_after_at(&headers, UNIX_EPOCH), expected);
    }
    headers.insert("retry-after", "9".repeat(129).parse().unwrap());
    assert_eq!(retry_after_at(&headers, UNIX_EPOCH), Some(u64::MAX));
    headers.insert(
        "retry-after",
        "Fri, 02 Jan 1970 00:00:00 GMT".parse().unwrap(),
    );
    assert_eq!(
        retry_after_at(&headers, UNIX_EPOCH + Duration::from_millis(86_398_500)),
        Some(2)
    );
    assert_eq!(
        retry_after_at(&headers, UNIX_EPOCH + Duration::from_secs(86401)),
        Some(0)
    );
    headers.insert(
        "retry-after",
        "Sat, 03 Jan 1970 00:00:00 GMT".parse().unwrap(),
    );
    assert_eq!(retry_after_at(&headers, UNIX_EPOCH), Some(172800));
}

#[cfg(test)]
#[test]
fn recovery_is_independent_of_native_error_presentation() {
    use crate::{protocol::failure::SourceFailureKind, provider::RecoveryClass};
    for (status, kind, class, messages_status, messages_type) in [
        (
            429,
            SourceFailureKind::Quota,
            RecoveryClass::Quota,
            402,
            "billing_error",
        ),
        (
            429,
            SourceFailureKind::RateLimit,
            RecoveryClass::RateLimit,
            429,
            "rate_limit_error",
        ),
        (
            503,
            SourceFailureKind::Overloaded,
            RecoveryClass::Transient,
            529,
            "overloaded_error",
        ),
    ] {
        let error = ApiError::classified(status, kind, Some(7));
        let before = error.recovery;
        assert_eq!(before.class, Some(class));
        let (status, body) = error.messages_error();
        assert_eq!(status.as_u16(), messages_status);
        assert_eq!(body["error"]["type"], messages_type);
        assert_eq!(error.recovery, before);
        assert_eq!(error.retry_after, Some(7));
    }
    for (status, class) in [(401, RecoveryClass::Auth), (403, RecoveryClass::Permission)] {
        let error = ApiError::failure(status, br#"{"error":{"code":"insufficient_quota"}}"#, None);
        assert_eq!(error.recovery.class, Some(class));
        assert!(!error.streams_as_failed());
    }
}

#[cfg(test)]
#[test]
fn task_retry_hints_are_limited_to_rate_and_overload_within_the_horizon() {
    use crate::protocol::failure::SourceFailureKind;
    let horizon = std::time::Duration::from_secs(60);
    for (status, kind, hint, expected) in [
        (429, SourceFailureKind::RateLimit, 60, Some(60)),
        (503, SourceFailureKind::Overloaded, 5, Some(5)),
        (429, SourceFailureKind::RateLimit, 61, None),
        (429, SourceFailureKind::RateLimit, 0, None),
        (429, SourceFailureKind::Quota, 5, None),
        (500, SourceFailureKind::Other, 5, None),
        (400, SourceFailureKind::ContextOverflow, 5, None),
    ] {
        let error = ApiError::classified(status, kind, Some(hint)).bound_task_retry_hint(horizon);
        assert_eq!(error.retry_after, expected, "{status} {kind:?} {hint}");
    }
}

#[cfg(test)]
#[test]
fn messages_errors_use_documented_timeout_and_size_types() {
    for (error, status, kind) in [
        (ApiError::timeout(), 504, "timeout_error"),
        (
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, ErrorKind::RequestTooLarge),
            413,
            "request_too_large",
        ),
        (ApiError::upstream(), 502, "api_error"),
    ] {
        let (rendered, body) = error.messages_error();
        assert_eq!(rendered.as_u16(), status);
        assert_eq!(body["error"]["type"], kind);
    }
}

#[cfg(test)]
#[test]
fn interactions_errors_preserve_status_and_google_error_envelope() {
    use crate::protocol::failure::SourceFailureKind;
    for (error, status, code) in [
        (ApiError::stateful_disabled(), 400, "stateful_api_disabled"),
        (
            ApiError::new(StatusCode::UNAUTHORIZED, ErrorKind::Unauthorized),
            401,
            "unauthorized",
        ),
        (
            ApiError::new(StatusCode::NOT_FOUND, ErrorKind::ModelNotFound),
            404,
            "model_not_found",
        ),
        (
            ApiError::classified(429, SourceFailureKind::RateLimit, Some(5)),
            429,
            "rate_limit_exceeded",
        ),
        (ApiError::timeout(), 504, "upstream_timeout"),
        (ApiError::upstream(), 502, "upstream_error"),
    ] {
        let (rendered, body) = error.interactions_error();
        assert_eq!(rendered.as_u16(), status);
        assert_eq!(body["error"]["code"], code);
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(body.get("type").is_none());
    }
}
