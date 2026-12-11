//! Downstream Google Interactions API (`POST /v1beta/interactions`) client boundary.
//! Distinct from upstream native `TargetContract` and `GenerationSseDecoder`.
pub mod projection;
mod request;
mod response;
pub mod sse;

pub use projection::{
    encode_usage, format_iso8601_utc, metadata_losses, project_metadata, service_tier_wire,
    validate_metadata, validate_tool_calls,
};
pub use request::{decode_client_request, is_stateful_request};
pub use response::encode_client_response;
pub use sse::ClientEventEncoder;
pub use sse::schedule::Schedule;
