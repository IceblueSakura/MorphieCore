//! Explicit static image bindings, compiled alongside conversation routes.
//! A task-specific binding avoids meaningless Generation contracts on image tasks.
use super::{
    CompiledTopology, EndpointId, EndpointTarget, ExecutionContract, ModelId, RouteId,
    TopologyError,
};
use crate::provider::{CredentialBindingId, CredentialKind, EndpointPath, ProviderId};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderEntry {
    pub provider: ProviderId,
    pub path: EndpointPath,
    pub edit_path: EndpointPath,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageEndpoint {
    pub id: EndpointId,
    pub provider: ProviderId,
    pub target: EndpointTarget,
    pub edit_path: EndpointPath,
    pub upstream_model: String,
    pub canonical_model: ModelId,
    pub profile: crate::adapter::images::UpstreamAdapter,
    pub credential: CredentialBindingId,
    pub execution: ExecutionContract,
}
impl ImageEndpoint {
    pub fn request_path(&self, edit: bool) -> Result<EndpointPath, crate::provider::ProviderError> {
        let base = if edit {
            &self.edit_path
        } else {
            &self.target.path
        };
        Ok(base.clone())
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageRoute {
    pub id: RouteId,
    pub model: ModelId,
    pub canonical_model: ModelId,
    pub accounting: crate::protocol::image::projection::AccountingPolicy,
    /// One target's contract; a configured model may select several bindings.
    pub endpoint: ImageEndpoint,
}
impl CompiledTopology {
    pub fn image_route(&self, model: &str) -> Option<&ImageRoute> {
        let mut routes = self.image_bindings(model);
        let route = routes.next()?;
        routes.next().is_none().then_some(route)
    }
    pub fn image_bindings<'a, 'm>(
        &'a self,
        model: &'m str,
    ) -> impl Iterator<Item = &'a ImageRoute> + use<'a, 'm> {
        self.image_routes
            .iter()
            .filter(move |r| r.model.as_str() == model)
    }
    /// A deployment may skip bindings, but never repeat or reverse the catalog's
    /// subscription/metered priority. A failed lookup exhausts this cursor.
    pub fn image_binding_cursor<'a, 'm>(
        &'a self,
        model: &'m str,
    ) -> impl FnMut(&str) -> Option<&'a ImageRoute> + use<'a, 'm> {
        let mut routes = self.image_bindings(model);
        move |binding| routes.find(|route| route.endpoint.id.as_str() == binding)
    }
    /// Trusted startup input explicitly selects a static image wire profile.
    /// No existing Chat/Responses registration implies an Images operation.
    pub fn with_images(
        mut self,
        entries: Vec<ProviderEntry>,
        routes: Vec<ImageRoute>,
    ) -> Result<Self, TopologyError> {
        if !self.image_routes.is_empty() || routes.len() > 64 || entries.len() > 64 {
            return Err(TopologyError::InvalidRoutePolicy);
        }
        let mut paths = BTreeMap::new();
        for entry in entries {
            if self.provider(entry.provider.as_str()).is_none() {
                return Err(TopologyError::UnknownProvider);
            }
            if paths
                .insert(entry.provider, (entry.path, entry.edit_path))
                .is_some()
            {
                return Err(TopologyError::DuplicateProvider);
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut endpoints = std::collections::BTreeSet::new();
        for route in routes {
            let endpoint = &route.endpoint;
            let provider = self
                .provider(endpoint.provider.as_str())
                .ok_or(TopologyError::UnknownProvider)?;
            let kind = if endpoint.profile == crate::adapter::images::UpstreamAdapter::GrokImage {
                CredentialKind::OAuth("grok")
            } else {
                CredentialKind::ApiKey
            };
            if endpoint.target.origin != provider.origin
                || paths.get(&endpoint.provider)
                    != Some(&(endpoint.target.path.clone(), endpoint.edit_path.clone()))
                || provider
                    .entry(crate::provider::ProviderOperation::Images)
                    .is_some_and(|entry| {
                        entry.path != &endpoint.target.path || entry.auth.kind() != kind
                    })
                || provider
                    .entry(crate::provider::ProviderOperation::ImagesEdit)
                    .is_some_and(|entry| {
                        entry.path != &endpoint.edit_path || entry.auth.kind() != kind
                    })
                || provider.auth.kind() != kind
                || endpoint.execution.credential_kind != kind
            {
                return Err(TopologyError::TargetMismatch);
            }
            if self.canonical_model(&route.canonical_model).is_some()
                || self
                    .embedding_routes
                    .values()
                    .any(|r| r.canonical_model == route.canonical_model)
                || self
                    .transcription_routes
                    .values()
                    .any(|r| r.canonical_model == route.canonical_model)
                || self
                    .speech_routes
                    .values()
                    .any(|r| r.canonical_model == route.canonical_model)
            {
                return Err(TopologyError::TaskMismatch);
            }
            if endpoint.canonical_model != route.canonical_model {
                return Err(TopologyError::CanonicalModelMismatch);
            }
            if endpoint.request_path(false).is_err()
                || endpoint.request_path(true).is_err()
                || endpoint.upstream_model.is_empty()
                || endpoint.upstream_model.len() > 256
                || endpoint
                    .upstream_model
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(TopologyError::InvalidModelBinding);
            }
            if endpoint.execution.streaming != endpoint.profile.supports_streaming()
                || endpoint.execution.request_body_limit == 0
                || endpoint.execution.response_body_limit == 0
                || endpoint.execution.timeout_ms == 0
            {
                return Err(TopologyError::InvalidExecutionLimits);
            }
            if self.route(&route.id).is_some()
                || self.embedding_routes.values().any(|r| r.id == route.id)
                || self.transcription_routes.values().any(|r| r.id == route.id)
                || self.speech_routes.values().any(|r| r.id == route.id)
                || !ids.insert(route.id.clone())
            {
                return Err(TopologyError::DuplicateRoute);
            }
            if self.endpoint(&endpoint.id).is_some()
                || self
                    .embedding_routes
                    .values()
                    .any(|r| r.endpoint.id == endpoint.id)
                || self
                    .transcription_routes
                    .values()
                    .any(|r| r.endpoint.id == endpoint.id)
                || self
                    .speech_routes
                    .values()
                    .any(|r| r.endpoint.id == endpoint.id)
                || !endpoints.insert(endpoint.id.clone())
            {
                return Err(TopologyError::DuplicateEndpoint);
            }
            if self.model(route.model.as_str()).is_some()
                || self.embedding_route(route.model.as_str()).is_some()
                || self.transcription_model(route.model.as_str()).is_some()
                || self.speech_route(route.model.as_str()).is_some()
                || self.image_bindings(route.model.as_str()).any(|existing| {
                    existing.canonical_model != route.canonical_model
                        || existing.endpoint.provider == endpoint.provider
                        || existing.endpoint.upstream_model != endpoint.upstream_model
                        || existing.endpoint.profile != endpoint.profile
                        || existing.accounting != route.accounting
                })
            {
                return Err(TopologyError::DuplicateModel);
            }
            self.image_routes.push(route);
        }
        Ok(self)
    }
}
