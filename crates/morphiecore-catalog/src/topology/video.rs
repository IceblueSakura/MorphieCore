//! Explicit video model bindings, independent of Generation.
use super::{CompiledTopology, ExecutionContract, ModelId, ModelMetadata, TopologyError};
use crate::provider::{CredentialBindingId, CredentialKind, ProviderId, ProviderOperation};

pub const REQUEST_BYTES: usize = 16 << 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    OpenRouter,
    TokenPlan,
}

impl Profile {
    pub fn poll_operation(self) -> ProviderOperation {
        match self {
            Self::OpenRouter => ProviderOperation::Videos,
            Self::TokenPlan => ProviderOperation::VideoTasks,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoRoute {
    pub model: ModelId,
    pub upstream_model: &'static str,
    pub provider: ProviderId,
    pub credential: CredentialBindingId,
    pub execution: ExecutionContract,
    pub profile: Profile,
    pub minimum_seconds: u8,
}

struct Binding {
    model: &'static str,
    upstream: &'static str,
    binding: &'static str,
    provider: &'static str,
    profile: Profile,
    minimum_seconds: u8,
    released_at: u64,
    developer: &'static str,
}
const BINDINGS: &[Binding] = &[
    Binding {
        model: "grok-imagine-video-1.5-lite",
        upstream: "x-ai/grok-imagine-video-1.5-lite",
        binding: "openrouter-grok-imagine-video-1-5-lite",
        provider: "openrouter",
        profile: Profile::OpenRouter,
        minimum_seconds: 1,
        released_at: 1_790_812_800,
        developer: "xAI",
    },
    Binding {
        model: "wan3.0-video",
        upstream: "wan3.0-video",
        binding: "tokenplan-wan3-video",
        provider: "aliyun-tokenplan-cn",
        profile: Profile::TokenPlan,
        minimum_seconds: 2,
        released_at: 1_787_443_200,
        developer: "Alibaba",
    },
    Binding {
        model: "happyhorse-1.1-t2v",
        upstream: "happyhorse-1.1-t2v",
        binding: "tokenplan-happyhorse-1-1-t2v",
        provider: "aliyun-tokenplan-cn",
        profile: Profile::TokenPlan,
        minimum_seconds: 3,
        released_at: 1_782_086_400,
        developer: "Alibaba",
    },
];

pub(super) fn metadata() -> impl Iterator<Item = (ModelId, ModelMetadata)> {
    BINDINGS.iter().map(|binding| {
        (
            ModelId::new(binding.model).expect("static video model"),
            ModelMetadata::new(binding.released_at, binding.developer)
                .expect("static video metadata"),
        )
    })
}

impl CompiledTopology {
    pub fn video_route(&self, model: &str) -> Option<&VideoRoute> {
        self.video_routes.get(model)
    }

    pub fn video_routes(&self) -> impl Iterator<Item = &VideoRoute> {
        self.video_routes.values()
    }

    pub(super) fn with_video(mut self) -> Result<Self, TopologyError> {
        for binding in BINDINGS {
            let provider = self
                .provider(binding.provider)
                .ok_or(TopologyError::UnknownProvider)?;
            if self.model(binding.model).is_some()
                || [ProviderOperation::Videos, binding.profile.poll_operation()]
                    .into_iter()
                    .any(|operation| {
                        !provider
                            .entry(operation)
                            .is_some_and(|entry| entry.auth.kind() == CredentialKind::ApiKey)
                    })
            {
                return Err(TopologyError::TargetMismatch);
            }
            let route = VideoRoute {
                model: ModelId::new(binding.model).expect("static video model"),
                upstream_model: binding.upstream,
                provider: provider.id.clone(),
                credential: CredentialBindingId::new(binding.binding)
                    .expect("static video binding"),
                profile: binding.profile,
                minimum_seconds: binding.minimum_seconds,
                execution: ExecutionContract {
                    streaming: true,
                    credential_kind: CredentialKind::ApiKey,
                    request_body_limit: REQUEST_BYTES,
                    response_body_limit: 32 << 20,
                    timeout_ms: 60_000,
                },
            };
            if self
                .video_routes
                .insert(binding.model.into(), route)
                .is_some()
            {
                return Err(TopologyError::DuplicateRoute);
            }
        }
        Ok(self)
    }
}
