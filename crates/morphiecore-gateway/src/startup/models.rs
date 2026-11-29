//! Explicit model contracts over account-bound catalog targets.
use super::{
    entries::{
        DecisionEntry, EmbeddingEntry, Entry, ImageEntry, SpeechEntry, TaskEntries,
        TranscriptionEntry, VideoEntry,
    },
    error::StartupError,
};
use crate::{
    Credentials,
    account::BoundAccounts,
    lowering::target::TargetContract,
    protocol::{
        ClientProtocol,
        reasoning::{ReasoningConversion, ReasoningRequestPolicy, SHARED_BUDGETS, ThinkingBudgets},
    },
    semantic::task::generation::{EffortLevel, EffortScope},
    topology::{self, CompiledTopology, Endpoint, EndpointId, GenerationProtocol},
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Models {
    version: u32,
    pub models: BTreeMap<String, Model>,
    #[serde(default)]
    decisions: BTreeMap<String, Decision>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    account: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Model {
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    binding: Option<String>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    account: Option<String>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    candidates: Option<Vec<Candidate>>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    total_timeout_ms: Option<u64>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    thinking_tokens: Option<ThinkingTokens>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    binding: String,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    account: Option<String>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    allowed_effort: Option<Vec<String>>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    context_window_tokens: Option<u64>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    maximum_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    maximum_output_tokens: Option<u64>,
    #[serde(default)]
    default_output_tokens: crate::semantic::value::Presence<u64>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    upstream_model: Option<String>,
    #[serde(default, deserialize_with = "crate::configuration::optional")]
    thinking_conversion: Option<ThinkingConversion>,
}
impl Candidate {
    fn image_account(&self) -> Option<&str> {
        (self.allowed_effort.is_none()
            && self.context_window_tokens.is_none()
            && self.maximum_input_tokens.is_none()
            && self.maximum_output_tokens.is_none()
            && self.default_output_tokens.is_absent()
            && self.upstream_model.is_none()
            && self.thinking_conversion.is_none())
        .then_some(self.account.as_deref())
        .flatten()
    }
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ThinkingConversion {
    BudgetToEffort,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThinkingTokens {
    minimal: u64,
    low: u64,
    medium: u64,
    high: u64,
    xhigh: u64,
    max: u64,
}
impl ThinkingTokens {
    fn table(&self) -> ThinkingBudgets {
        ThinkingBudgets {
            entries: vec![
                (EffortLevel::Minimal, self.minimal),
                (EffortLevel::Low, self.low),
                (EffortLevel::Medium, self.medium),
                (EffortLevel::High, self.high),
                (EffortLevel::XHigh, self.xhigh),
                (EffortLevel::Max, self.max),
            ]
            .into(),
        }
    }
}
pub(super) struct Plan {
    pub topology: CompiledTopology,
    pub entries: TaskEntries,
    pub credentials: Credentials,
    pub explanation: Vec<serde_json::Value>,
}
fn invalid() -> StartupError {
    StartupError::Configuration("models")
}

impl Models {
    pub fn bind(self, accounts: &BoundAccounts) -> Result<Plan, StartupError> {
        if self.version != 1 || !(1..=64).contains(&(self.models.len() + self.decisions.len())) {
            return Err(invalid());
        }
        let catalog = topology::catalog::default_topology().map_err(|_| StartupError::Binding)?;
        let mut credentials = Credentials::from(accounts);
        let mut entries = TaskEntries::default();
        let mut endpoints = Vec::new();
        let mut routes = Vec::new();
        let mut public_models = Vec::new();
        let mut explanation = Vec::new();
        for (model_index, (label, config)) in self.models.into_iter().enumerate() {
            let invalid = || {
                crate::configuration::ConfigurationError::new(
                "models", format!("models[{model_index}]"),
                "invalid model fields or task selection; choose a catalog model and its supported fields").into()
            };
            let Some(public) = catalog.model(&label) else {
                if let Some(candidates) = config.candidates.as_ref() {
                    if config.account.is_some()
                        || config.binding.is_some()
                        || config.total_timeout_ms.is_some()
                        || config.thinking_tokens.is_some()
                        || candidates.is_empty()
                    {
                        return Err(invalid());
                    }
                    let mut routes = catalog.image_bindings(&label);
                    let mut selected = Vec::new();
                    for candidate in candidates {
                        // Accept an ordered subsequence of the trusted catalog. Never let
                        // a deployment silently reverse the subscription/metered priority.
                        let route = routes
                            .find(|route| route.endpoint.id.as_str() == candidate.binding)
                            .ok_or_else(invalid)?;
                        let name = candidate.image_account().ok_or_else(invalid)?;
                        let provider = route.endpoint.provider.as_str();
                        let account = accounts
                            .account(provider, name)
                            .ok_or(StartupError::Credentials)?;
                        if !account.enabled
                            || account.provider.auth.kind()
                                != route.endpoint.execution.credential_kind
                        {
                            return Err(StartupError::Credentials);
                        }
                        let mut described = super::inspection::task(
                            &label,
                            provider,
                            route.endpoint.id.as_str(),
                            &route.endpoint.execution,
                            "images",
                        );
                        described["selection"] = serde_json::json!("candidates");
                        described["account"] = serde_json::json!(name);
                        explanation.push(described);
                        selected.push((route.endpoint.id.clone(), account.binding_id()));
                    }
                    drop(routes);
                    entries.images.push(ImageEntry {
                        model: label.clone(),
                    });
                    credentials.select_image(label, selected);
                    continue;
                }
                if config.total_timeout_ms.is_some() || config.thinking_tokens.is_some() {
                    return Err(invalid());
                }
                let name = config.account.as_deref().ok_or_else(invalid)?;
                let (provider, binding, execution, task) =
                    if let Some(route) = catalog.image_route(&label) {
                        if config.binding.is_some() {
                            return Err(invalid());
                        }
                        entries.images.push(ImageEntry {
                            model: label.clone(),
                        });
                        (
                            &route.endpoint.provider,
                            route.endpoint.id.as_str(),
                            &route.endpoint.execution,
                            "images",
                        )
                    } else if let Some(route) = catalog.speech_route(&label) {
                        if config.binding.is_some() {
                            return Err(invalid());
                        }
                        entries.speech.push(SpeechEntry {
                            model: label.clone(),
                        });
                        (
                            &route.endpoint.provider,
                            route.endpoint.id.as_str(),
                            &route.endpoint.execution,
                            "speech",
                        )
                    } else if catalog.transcription_model(&label).is_some() {
                        let route = match config.binding.as_deref() {
                            Some(binding) => catalog.transcription_binding(
                                &label,
                                &EndpointId::new(binding).map_err(|_| invalid())?,
                            ),
                            None => catalog.transcription_route(&label),
                        }
                        .ok_or(StartupError::Binding)?;
                        entries.transcriptions.push(TranscriptionEntry {
                            model: label.clone(),
                            binding: Some(route.endpoint.id.clone()),
                        });
                        (
                            &route.endpoint.provider,
                            route.endpoint.id.as_str(),
                            &route.endpoint.execution,
                            "transcription",
                        )
                    } else if let Some(route) = catalog.embedding_route(&label) {
                        if config.binding.is_some() {
                            return Err(invalid());
                        }
                        entries.embeddings.push(EmbeddingEntry {
                            model: label.clone(),
                        });
                        (
                            &route.endpoint.provider,
                            route.endpoint.id.as_str(),
                            &route.endpoint.execution,
                            "embeddings",
                        )
                    } else if let Some(route) = catalog.video_route(&label) {
                        if config.binding.is_some() {
                            return Err(invalid());
                        }
                        entries.videos.push(VideoEntry {
                            model: label.clone(),
                        });
                        (
                            &route.provider,
                            route.credential.as_str(),
                            &route.execution,
                            "video",
                        )
                    } else {
                        return Err(StartupError::Binding);
                    };
                let account = accounts
                    .account(provider.as_str(), name)
                    .ok_or(StartupError::Credentials)?;
                if !account.enabled || account.provider.auth.kind() != execution.credential_kind {
                    return Err(StartupError::Credentials);
                }
                let mut described =
                    super::inspection::task(&label, provider.as_str(), binding, execution, task);
                described["account"] = serde_json::json!(name);
                explanation.push(described);
                credentials.select_task(label, account.binding_id());
                continue;
            };
            let candidates = config.candidates.ok_or_else(invalid)?;
            if config.binding.is_some()
                || config.account.is_some()
                || candidates.is_empty()
                || candidates.len() > 64
                || config.thinking_tokens.is_some()
                    && candidates.iter().all(|c| c.thinking_conversion.is_none())
            {
                return Err(invalid());
            }
            let template_route = catalog.route(&public.route).ok_or(StartupError::Binding)?;
            let mut route = template_route.clone();
            route.endpoints.clear();
            route.policy.candidates = topology::CandidatePolicy::SkipUnrepresentable;
            route.policy.total_timeout_ms = config.total_timeout_ms;
            let table = config
                .thinking_tokens
                .as_ref()
                .map_or(SHARED_BUDGETS, ThinkingTokens::table);
            table.validate().map_err(|_| invalid())?;
            let mut deployments = BTreeSet::new();
            for (candidate_index, candidate) in candidates.into_iter().enumerate() {
                if candidate.account.is_some() {
                    return Err(invalid());
                }
                let problem = |reason| -> StartupError {
                    crate::configuration::ConfigurationError::new(
                        "models",
                        format!("models[{model_index}].candidates[{candidate_index}]"),
                        reason,
                    )
                    .into()
                };
                let invalid =
                    || problem("invalid candidate controls; check limits and reasoning conversion");
                let binding = EndpointId::new(&candidate.binding).map_err(|_| invalid())?;
                if !template_route.endpoints.contains(&binding) {
                    return Err(problem(
                        "binding is not registered for this public model; use --catalog",
                    ));
                }
                let template = catalog.endpoint(&binding).ok_or(StartupError::Binding)?;
                let configured = accounts.provider(template.provider.as_str());
                if configured.is_empty() {
                    return Err(StartupError::Credentials);
                }
                for (account_index, account) in configured.iter().enumerate() {
                    let mut endpoint = template.clone();
                    let provider = account.provider.clone();
                    let operation = provider
                        .generation_entry(endpoint.protocol.operation())
                        .ok_or(StartupError::Binding)?;
                    endpoint.credential = account.binding_id();
                    endpoint.id = EndpointId::new(&format!(
                        "configured-{model_index}-{candidate_index}-{account_index}"
                    ))
                    .map_err(|_| invalid())?;
                    endpoint.target.origin = provider.origin.clone();
                    if let Some(model) = &candidate.upstream_model {
                        endpoint.upstream_model = model.clone();
                    }
                    endpoint.target.path = endpoint
                        .declared_path(operation.path)
                        .map_err(|_| invalid())?;
                    if endpoint.target != template.target
                        || endpoint.upstream_model != template.upstream_model
                    {
                        let limits = endpoint.representation.model_limits_mut();
                        limits.context_window_tokens = None;
                        limits.maximum_input_tokens = None;
                    }
                    reasoning(&mut endpoint, candidate.thinking_conversion, &table)?;
                    let limits = crate::protocol::model_limits::ModelLimits {
                        reject_disabled_reasoning: false,
                        allowed_effort: candidate
                            .allowed_effort
                            .as_ref()
                            .map(|levels| {
                                if levels.is_empty() || levels.len() > 6 {
                                    return Err(invalid());
                                }
                                levels
                                    .iter()
                                    .map(|level| level.parse().map_err(|_| invalid()))
                                    .collect::<Result<Box<[_]>, _>>()
                            })
                            .transpose()?,
                        context_window_tokens: candidate.context_window_tokens,
                        maximum_input_tokens: candidate.maximum_input_tokens,
                        maximum_output_tokens: candidate.maximum_output_tokens,
                    };
                    *endpoint.representation.model_limits_mut() = endpoint
                        .representation
                        .model_limits()
                        .narrowed(limits)
                        .map_err(|_| invalid())?;
                    match (
                        &mut endpoint.representation,
                        &candidate.default_output_tokens,
                    ) {
                        (TargetContract::AnthropicMessages(caps), configured) => {
                            use crate::semantic::value::Presence;
                            match configured {
                                Presence::Absent => {}
                                Presence::Null => caps.default_output_tokens = None,
                                Presence::Value(value) => caps.default_output_tokens = Some(*value),
                            }
                            caps.validate().map_err(|_| problem("invalid Messages output default; set default_output_tokens within the effective maximum or clear it with null"))?;
                        }
                        (_, crate::semantic::value::Presence::Absent) => {}
                        _ => {
                            return Err(problem(
                                "default_output_tokens is only supported by Messages bindings",
                            ));
                        }
                    }
                    endpoint.validate().map_err(|_| invalid())?;
                    let mut described = super::inspection::endpoint(&endpoint);
                    described["model"] = serde_json::json!(label);
                    described["binding"] = serde_json::json!(candidate.binding);
                    described["account"] = serde_json::json!(account.name);
                    described["enabled"] = serde_json::json!(account.enabled);
                    described["output_default_source"] =
                        serde_json::json!(if candidate.default_output_tokens.is_absent() {
                            "catalog"
                        } else {
                            "configured"
                        });
                    described["model_timeout_ms"] = serde_json::json!(config.total_timeout_ms);
                    explanation.push(described);
                    if !account.enabled {
                        continue;
                    }
                    if route.endpoints.len() >= crate::execution::plan::MAX_CANDIDATES {
                        return Err(problem("enabled account expansion exceeds 64 candidates"));
                    }
                    if !deployments.insert((
                        provider.id.as_str().to_owned(),
                        endpoint.target.origin.as_str().to_owned(),
                        endpoint.target.path.as_str().to_owned(),
                        endpoint.upstream_model.clone(),
                        endpoint.protocol.identity_tag(),
                        credentials
                            .get(&endpoint.credential)
                            .expect("enabled account binding")
                            .source
                            .provenance(),
                    )) {
                        return Err(StartupError::Binding);
                    }
                    route.endpoints.push(endpoint.id.clone());
                    entries
                        .generation
                        .extend(ClientProtocol::ALL.map(|protocol| Entry {
                            model: label.clone(),
                            protocol,
                            endpoint: endpoint.id.clone(),
                        }));
                    endpoints.push((endpoint, provider));
                }
            }
            if route.endpoints.is_empty() {
                return Err(StartupError::Credentials);
            }
            routes.push(route);
            public_models.push(public.clone());
        }
        let mut decision_routes = Vec::with_capacity(self.decisions.len());
        for (label, config) in self.decisions {
            let binding = topology::catalog::decision_bindings()
                .iter()
                .find(|candidate| candidate.model == label)
                .ok_or(StartupError::Binding)?;
            let account = accounts
                .account(binding.provider, &config.account)
                .filter(|account| account.enabled)
                .ok_or(StartupError::Credentials)?;
            let route = binding.route(account.binding_id());
            if binding.client == crate::protocol::decision::Native::OpenAi
                && catalog.model_metadata(&route.model).is_none()
            {
                return Err(StartupError::Binding);
            }
            let mut described = super::inspection::task(
                &label,
                binding.provider,
                binding.id,
                &route.execution,
                "decision",
            );
            described["account"] = serde_json::json!(config.account);
            explanation.push(described);
            entries.decisions.push(DecisionEntry { model: label });
            decision_routes.push(route);
        }
        let topology = catalog
            .with_generation(endpoints, routes, public_models)
            .and_then(|topology| topology.with_decisions(decision_routes))
            .map_err(|_| StartupError::Binding)?;
        Ok(Plan {
            topology,
            entries,
            credentials,
            explanation,
        })
    }
}

fn reasoning(
    endpoint: &mut Endpoint,
    conversion: Option<ThinkingConversion>,
    table: &ThinkingBudgets,
) -> Result<(), StartupError> {
    let policy = conversion.map(|conversion| {
        let (rule, conversion) = match conversion {
            ThinkingConversion::BudgetToEffort => (
                "configured.budget-to-effort.v1",
                ReasoningConversion::BudgetToEffort {
                    scope: if endpoint.protocol == GenerationProtocol::AnthropicMessages {
                        EffortScope::Response
                    } else {
                        EffortScope::Reasoning
                    },
                    table: table.clone(),
                },
            ),
        };
        ReasoningRequestPolicy {
            canonical_model: endpoint.canonical_model.as_str().to_owned().into(),
            rule,
            conversion,
        }
    });
    match &mut endpoint.representation {
        TargetContract::OpenAi(caps) => {
            if policy.is_some() && caps.adaptation.effort_mapping.is_some() {
                return Err(invalid());
            }
            caps.adaptation.reasoning_policy = policy;
        }
        TargetContract::AnthropicMessages(caps) => {
            caps.reasoning_policy = policy;
        }
        TargetContract::GoogleInteractions(caps) => {
            if policy.is_some() {
                caps.reasoning_policy = policy;
            }
        }
    }
    Ok(())
}
