//! Credential-free catalog inspection and redacted effective binding descriptions.
use super::error::StartupError;
use crate::{
    lowering::target::TargetContract,
    protocol::decision::{Native, Target},
    topology::{Endpoint, GenerationProtocol, catalog, decisions::DecisionRoute},
};
use serde_json::{Value, json};

pub(super) fn endpoint(endpoint: &Endpoint, binding: &str) -> Value {
    // Keep the inspection vocabulary independent of Rust Debug and client API names.
    let protocol = match endpoint.protocol {
        GenerationProtocol::OpenAiChat => "OpenAiChat",
        GenerationProtocol::OpenAiResponses => "OpenAiResponses",
        GenerationProtocol::AnthropicMessages => "AnthropicMessages",
        GenerationProtocol::GoogleInteractions => "GoogleInteractions",
    };
    let limits = endpoint.representation.model_limits();
    let default = match &endpoint.representation {
        TargetContract::AnthropicMessages(caps) => caps.default_output_tokens,
        _ => None,
    };
    json!({
        "provider":endpoint.provider.as_str(),
        "binding":binding,"protocol":protocol,
        "planning":{"context_window_tokens":limits.context_window_tokens,
                    "maximum_input_tokens":limits.maximum_input_tokens},
        "maximum_output_tokens":limits.maximum_output_tokens,
        "default_output_tokens":default,
        "allowed_effort":limits.allowed_effort.as_ref().map(|levels| levels.iter()
            .map(|level| <&'static str>::from(*level)).collect::<Vec<_>>()),
        "endpoint_timeout_ms":endpoint.execution.timeout_ms,
        "request_bytes":endpoint.execution.request_body_limit,
        "response_bytes":endpoint.execution.response_body_limit,
    })
}

pub(super) fn task(
    model: &str,
    provider: &str,
    binding: &str,
    policy: &crate::topology::ExecutionContract,
    task: &str,
) -> Value {
    json!({"model":model,"provider":provider,"binding":binding,"task":task,
        "selection":if task == "transcription" {"account; binding required when ambiguous"} else {"account"},
        "endpoint_timeout_ms":policy.timeout_ms,
        "request_bytes":policy.request_body_limit,"response_bytes":policy.response_body_limit})
}

pub(super) fn decision(binding: &catalog::DecisionBinding, route: &DecisionRoute) -> Value {
    let mut row = task(
        binding.model,
        binding.provider,
        binding.id,
        &route.execution,
        "decision",
    );
    let name = |protocol| match protocol {
        Native::OpenAi => "openai_decisions",
        Native::SystemOne => "typesafe_system_one",
    };
    row["protocol"] = json!(name(binding.client));
    if route.target != Target::Native(binding.client) {
        row["upstream_protocol"] = json!(match route.target {
            Target::Gemini => "google_decisions",
            Target::Native(native) => name(native),
        });
    }
    row
}

/// Reads only compiled declarations, without home-directory lookup or credential access.
pub fn catalog() -> Result<Value, StartupError> {
    let topology = catalog::default_topology().map_err(|_| StartupError::Binding)?;
    let mut models = Vec::new();
    for model in topology.models() {
        let candidates: Vec<_> = topology
            .route_endpoints(&model.route)
            .iter()
            .map(|target| endpoint(target, target.id.as_str()))
            .collect();
        models.push(json!({"model":model.id.as_str(),"task":"generation","candidates":candidates}));
    }
    for binding in catalog::image_bindings() {
        let rows: Vec<_> = topology
            .image_bindings(binding.model)
            .map(|route| {
                task(
                    binding.model,
                    route.endpoint.provider.as_str(),
                    route.endpoint.id.as_str(),
                    &route.endpoint.execution,
                    "images",
                )
            })
            .collect();
        if let [row] = rows.as_slice() {
            models.push(row.clone());
        } else {
            models.push(json!({"model":binding.model,"task":"images","selection":"candidates","candidates":rows}));
        }
    }
    for binding in catalog::speech_bindings() {
        let route = topology
            .speech_route(binding.model)
            .ok_or(StartupError::Binding)?;
        models.push(task(
            binding.model,
            route.endpoint.provider.as_str(),
            route.endpoint.id.as_str(),
            &route.endpoint.execution,
            "speech",
        ));
    }
    for binding in catalog::embedding_bindings() {
        let route = topology
            .embedding_route(binding.model)
            .ok_or(StartupError::Binding)?;
        models.push(task(
            binding.model,
            route.endpoint.provider.as_str(),
            route.endpoint.id.as_str(),
            &route.endpoint.execution,
            "embeddings",
        ));
    }
    for binding in catalog::transcription_bindings() {
        let id = crate::topology::EndpointId::new(binding.endpoint_id)
            .map_err(|_| StartupError::Binding)?;
        let route = topology
            .transcription_binding(binding.model, &id)
            .ok_or(StartupError::Binding)?;
        models.push(task(
            binding.model,
            route.endpoint.provider.as_str(),
            route.endpoint.id.as_str(),
            &route.endpoint.execution,
            "transcription",
        ));
    }
    for route in topology.video_routes() {
        models.push(task(
            route.model.as_str(),
            route.provider.as_str(),
            route.credential.as_str(),
            &route.execution,
            "video",
        ));
    }
    for binding in catalog::decision_bindings() {
        let id = crate::provider::CredentialBindingId::new(binding.id)
            .map_err(|_| StartupError::Binding)?;
        models.push(decision(binding, &binding.route(id)));
    }
    Ok(json!({"models":models,
        "semantics":"Context/input are planning metadata. Output maximum clamps a present ceiling; only Messages defaults fill absence. Endpoint ceilings intersect with deployment budgets."}))
}
