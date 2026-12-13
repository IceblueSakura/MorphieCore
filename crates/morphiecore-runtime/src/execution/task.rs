//! Frozen standalone request bytes and trusted authorization, without I/O.
use super::{AttemptError, UpstreamRequest, attempt::ProtocolReason};
use crate::provider::{
    AuthScheme, EndpointPath, ProviderDefinition, ProviderId, ProviderOperation, SecretMaterial,
    TrustedOrigin,
};

/// Native IDs authorized by the task owner, never client paths or artifact URLs.
pub enum TaskResource<'a> {
    VideoStatus(crate::topology::video::Profile, &'a str),
    VideoContent(&'a str),
    FileMetadata(&'a str),
    DeleteFile(&'a str),
}

pub struct PreparedTaskRequest {
    provider: ProviderId,
    origin: TrustedOrigin,
    operation: ProviderOperation,
    route_only: bool,
    base: EndpointPath,
    resource_path: Option<EndpointPath>,
    auth: AuthScheme,
    method: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl PreparedTaskRequest {
    pub fn post(
        provider: &ProviderDefinition,
        operation: ProviderOperation,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<Self, AttemptError> {
        Self::new(provider, operation, None, "POST", headers, body)
    }
    /// Embedded topologies can declare the operation through a task-specific
    /// ProviderEntry. Only typed route preparation may supply that path.
    pub(super) fn bound_post(
        provider: &ProviderDefinition,
        operation: ProviderOperation,
        path: &EndpointPath,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<Self, AttemptError> {
        Self::new(provider, operation, Some(path), "POST", headers, body)
    }
    fn new(
        provider: &ProviderDefinition,
        operation: ProviderOperation,
        route_path: Option<&EndpointPath>,
        method: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<Self, AttemptError> {
        let entry = provider.entry(operation);
        let (base, auth) = match (entry, route_path) {
            (Some(entry), _) => (entry.path, entry.auth),
            (None, Some(path)) => (path, provider.auth),
            (None, None) => {
                return Err(AttemptError::Protocol(ProtocolReason::UndeclaredOperation));
            }
        };
        if route_path.is_some_and(|path| path != base) || auth.kind() != provider.auth.kind() {
            return Err(AttemptError::Protocol(
                ProtocolReason::ProviderEndpointMismatch,
            ));
        }
        Ok(Self {
            provider: provider.id.clone(),
            origin: provider.origin.clone(),
            operation,
            route_only: entry.is_none(),
            base: base.clone(),
            resource_path: None,
            auth,
            method,
            headers,
            body,
        })
    }
    pub fn resource(
        provider: &ProviderDefinition,
        resource: TaskResource<'_>,
    ) -> Result<Self, AttemptError> {
        use crate::protocol::{openai::files, video};
        use TaskResource::*;
        let json = "application/json";
        let (operation, method, id, suffix, accept) = match resource {
            VideoStatus(profile, id) if video::valid_job_id(id) => {
                (profile.poll_operation(), "GET", id, "", json)
            }
            VideoContent(id) if video::valid_job_id(id) => (
                ProviderOperation::Videos,
                "GET",
                id,
                "/content",
                "video/mp4",
            ),
            FileMetadata(id) if files::valid_id(id) => {
                (ProviderOperation::Files, "GET", id, "", json)
            }
            DeleteFile(id) if files::valid_id(id) => {
                (ProviderOperation::Files, "DELETE", id, "", json)
            }
            _ => return Err(AttemptError::Protocol(ProtocolReason::InvalidEndpoint)),
        };
        let mut request = Self::new(
            provider,
            operation,
            None,
            method,
            vec![("accept".into(), accept.into())],
            Vec::new(),
        )?;
        request.resource_path = Some(
            EndpointPath::new(&format!("{}/{id}{suffix}", request.base.as_str()))
                .map_err(|_| AttemptError::Protocol(ProtocolReason::InvalidEndpoint))?,
        );
        Ok(request)
    }
    /// Resolving a secret never re-encodes the task or changes its trusted target.
    pub fn authorize(
        self,
        provider: &ProviderDefinition,
        secret: &SecretMaterial,
    ) -> Result<UpstreamRequest, AttemptError> {
        let matches_operation = match provider.entry(self.operation) {
            Some(entry) => !self.route_only && entry.path == &self.base && entry.auth == self.auth,
            None => self.route_only && provider.auth == self.auth,
        };
        if provider.id != self.provider || provider.origin != self.origin || !matches_operation {
            return Err(AttemptError::Protocol(
                ProtocolReason::ProviderEndpointMismatch,
            ));
        }
        Ok(UpstreamRequest {
            origin: self.origin.as_str().into(),
            path: self
                .resource_path
                .as_ref()
                .unwrap_or(&self.base)
                .as_str()
                .into(),
            method: self.method,
            safe_headers: self.headers,
            auth_header: self.auth.auth_header(secret),
            body: self.body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preparation_freezes_wire_and_authorization_rejects_foreign_targets() {
        let topology = crate::topology::catalog::default_topology().unwrap();
        let mut route = topology
            .speech_route("qwen-audio-3.0-tts-plus")
            .unwrap()
            .clone();
        let provider = topology.provider("aliyun-tokenplan-cn").unwrap();
        let mut request = crate::protocol::speech::Request::new(
            route.model.as_str(),
            crate::semantic::task::speech_synthesis::SpeechRequest::new(
                "original",
                "longanlingxin",
            )
            .unwrap(),
        );
        let prepare = || super::super::speech::prepare(&route, provider, &request).unwrap();
        let mut other_root = provider.clone();
        other_root
            .endpoints
            .get_mut(&ProviderOperation::Speech)
            .unwrap()
            .path = EndpointPath::new("/other-root/speech").unwrap();
        let mut other_auth = provider.clone();
        other_auth
            .endpoints
            .get_mut(&ProviderOperation::Speech)
            .unwrap()
            .auth = Some(AuthScheme::ApiKeyHeader("x-alternate-key"));
        let mut missing = provider.clone();
        missing.endpoints.remove(&ProviderOperation::Speech);
        assert!(super::super::speech::prepare(&route, &other_root, &request).is_err());
        assert!(matches!(
            PreparedTaskRequest::post(&missing, ProviderOperation::Speech, vec![], vec![]),
            Err(AttemptError::Protocol(ProtocolReason::UndeclaredOperation))
        ));
        for foreign in [
            ProviderDefinition {
                id: ProviderId::new("foreign").unwrap(),
                ..provider.clone()
            },
            ProviderDefinition {
                origin: TrustedOrigin::parse("https://foreign.invalid").unwrap(),
                ..provider.clone()
            },
            other_root,
            other_auth,
            missing,
        ] {
            assert!(
                prepare()
                    .authorize(&foreign, &SecretMaterial::new("synthetic").unwrap())
                    .is_err()
            );
        }
        let prepared = prepare();
        request.task =
            crate::semantic::task::speech_synthesis::SpeechRequest::new("changed", "longanlingxin")
                .unwrap();
        route.endpoint.target.path = EndpointPath::new("/changed").unwrap();
        let wire = prepared
            .authorize(provider, &SecretMaterial::new("synthetic").unwrap())
            .unwrap();
        assert_ne!(wire.path, route.endpoint.target.path.as_str());
        let json: serde_json::Value = serde_json::from_slice(&wire.body).unwrap();
        assert_eq!(json["input"]["text"], "original");
        assert_ne!(json["input"]["text"], request.task.input());
    }

    #[test]
    fn resource_ids_cannot_introduce_an_extra_path_segment() {
        let topology = crate::topology::catalog::default_topology().unwrap();
        let provider = topology.provider("openai").unwrap();
        assert!(
            PreparedTaskRequest::resource(provider, TaskResource::DeleteFile("file-ok")).is_ok()
        );
        assert!(matches!(
            PreparedTaskRequest::resource(provider, TaskResource::DeleteFile("file-ok/other")),
            Err(AttemptError::Protocol(ProtocolReason::InvalidEndpoint))
        ));
    }
}
