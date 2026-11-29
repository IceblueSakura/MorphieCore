//! The selected OpenRouter video binding, independent of Generation.
use super::{CompiledTopology, ExecutionContract, ModelId, TopologyError};
use crate::provider::{CredentialBindingId, CredentialKind, ProviderId, ProviderOperation};

pub const MODEL: &str = "grok-imagine-video-1.5-lite";
pub const BINDING: &str = "openrouter-grok-imagine-video-1-5-lite";
pub const REQUEST_BYTES: usize = 16 << 10;
const UPSTREAM: &str = "x-ai/grok-imagine-video-1.5-lite";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoRoute {
    pub model: ModelId,
    pub upstream_model: &'static str,
    pub provider: ProviderId,
    pub credential: CredentialBindingId,
    pub execution: ExecutionContract,
}

impl CompiledTopology {
    pub fn video_route(&self, model: &str) -> Option<&VideoRoute> {
        self.video_route
            .as_ref()
            .filter(|route| route.model.as_str() == model)
    }

    pub(super) fn with_video(mut self) -> Result<Self, TopologyError> {
        let provider = self
            .provider("openrouter")
            .ok_or(TopologyError::UnknownProvider)?;
        if self.model(MODEL).is_some()
            || provider
                .entry(ProviderOperation::Videos)
                .is_none_or(|entry| entry.auth.kind() != CredentialKind::ApiKey)
        {
            return Err(TopologyError::TargetMismatch);
        }
        self.video_route = Some(VideoRoute {
            model: ModelId::new(MODEL).expect("static video model"),
            upstream_model: UPSTREAM,
            provider: provider.id.clone(),
            credential: CredentialBindingId::new(BINDING).expect("static video binding"),
            execution: ExecutionContract {
                streaming: true,
                credential_kind: CredentialKind::ApiKey,
                request_body_limit: REQUEST_BYTES,
                response_body_limit: 32 << 20,
                timeout_ms: 60_000,
            },
        });
        Ok(self)
    }
}
