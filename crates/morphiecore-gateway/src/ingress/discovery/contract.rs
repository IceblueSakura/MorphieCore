//! Finite source-domain declarations checked by the real admission and target projectors.
//! A declaration covers the documented simple domain, not arbitrary schemas or combinations.
use crate::{
    BoundCandidate, BoundEntry, execution,
    execution::attempt::RequestProjection,
    protocol::{
        ClientProtocol, GenerationRequestEnvelope,
        conversion::generation::{Change, Field},
    },
};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Faithful,
    ApprovedAdaptation,
    Unavailable,
    NonUniform,
    NotAssessed,
}
#[derive(Clone, Eq, PartialEq, Serialize)]
pub(crate) struct Capability {
    state: State,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    rules: BTreeSet<&'static str>,
}
impl Capability {
    pub(crate) fn state(&self) -> State {
        self.state
    }
    pub(crate) fn rules(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.rules.iter().copied()
    }
    fn new(state: State) -> Self {
        Self {
            state,
            rules: BTreeSet::new(),
        }
    }
    pub(super) fn positive(&self) -> bool {
        matches!(self.state, State::Faithful | State::ApprovedAdaptation)
    }
    fn common(values: impl IntoIterator<Item = Self>) -> Self {
        let values: Vec<_> = values.into_iter().collect();
        if values.is_empty() || values.iter().any(|v| v.state == State::NotAssessed) {
            return Self::new(State::NotAssessed);
        }
        if values.iter().all(Self::positive) {
            let rules = values
                .into_iter()
                .flat_map(|v| v.rules)
                .collect::<BTreeSet<_>>();
            Self {
                state: if rules.is_empty() {
                    State::Faithful
                } else {
                    State::ApprovedAdaptation
                },
                rules,
            }
        } else if values.iter().all(|v| v.state == State::Unavailable) {
            Self::new(State::Unavailable)
        } else {
            Self::new(State::NonUniform)
        }
    }
}
#[derive(Serialize)]
struct Choices {
    #[serde(flatten)]
    capability: Capability,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    values: Vec<&'static str>,
    /// Accepted source aliases, excluded from the model's selectable native domain.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    compatibility_values: Vec<&'static str>,
}
impl Choices {
    fn new(choices: impl IntoIterator<Item = (&'static str, Capability)>) -> Self {
        let (positive, negative): (Vec<_>, Vec<_>) =
            choices.into_iter().partition(|(_, c)| c.positive());
        if positive.is_empty() {
            Self {
                capability: Capability::common(negative.into_iter().map(|(_, c)| c)),
                values: vec![],
                compatibility_values: vec![],
            }
        } else {
            let (values, capabilities): (Vec<_>, Vec<_>) = positive.into_iter().unzip();
            Self {
                capability: Capability::common(capabilities),
                values,
                compatibility_values: vec![],
            }
        }
    }
}
#[derive(Serialize)]
pub(crate) struct Interface {
    task: &'static str,
    protocol: &'static str,
    delivery_modes: Vec<&'static str>,
    #[serde(skip)]
    request_cases: BTreeMap<&'static str, (&'static str, Capability)>,
    generation: Generation,
}
#[derive(Serialize)]
struct Generation {
    scope: &'static str,
    composition: &'static str,
    agent_defaults: DefaultRequests,
    delivery_adaptations: BTreeMap<&'static str, BTreeMap<&'static str, Capability>>,
    input: super::media::Input,
    output: super::media::Output,
    token_limits: TokenLimits,
    features: BTreeMap<&'static str, Capability>,
    reasoning: Reasoning,
}
#[derive(Serialize)]
pub(crate) struct DefaultRequests {
    scope: &'static str,
    source: &'static str,
    history_loop: &'static str,
    profiles: BTreeMap<&'static str, BTreeMap<&'static str, Capability>>,
    #[serde(skip)]
    qualified_candidates: Vec<bool>,
}
impl DefaultRequests {
    fn from_bound(entry: &BoundEntry, modes: &[&'static str], request_bytes: usize) -> Self {
        let mut profiles = BTreeMap::new();
        let mut qualified_candidates = vec![true; entry.candidates.len()];
        for profile in ["text", "tools", "reasoning"] {
            let mut assessments = BTreeMap::new();
            for mode in ["json", "sse"] {
                let body = super::defaults::request(
                    entry.client.protocol(),
                    profile,
                    entry.public.id.as_str(),
                    mode == "sse",
                );
                let body = body.to_string();
                let request =
                    entry
                        .client
                        .decode_client_request(body.as_bytes())
                        .map(|mut request| {
                            request.conversation = Some(
                                crate::semantic::context::ConversationContext::independent_request(
                                    "text-discovery",
                                )
                                .expect("static request identity"),
                            );
                            request
                        });
                let capability = Capability::common(entry.candidates.iter().enumerate().map(
                    |(index, candidate)| {
                        let assessment = (|| {
                            if body.len() > request_bytes {
                                return Capability::new(State::Unavailable);
                            }
                            if mode == "sse" && !candidate.endpoint.execution.streaming {
                                return Capability::new(State::Unavailable);
                            }
                            let Ok(request) = &request else {
                                return Capability::new(State::Unavailable);
                            };
                            if execution::admit(&entry.public, request).is_err() {
                                return Capability::new(State::Unavailable);
                            }
                            let Ok(projection) = execution::plan::project_candidate(
                                &candidate.endpoint,
                                request,
                                Some(&entry.client),
                            ) else {
                                return Capability::new(State::Unavailable);
                            };
                            let rules = projection
                                .evidence()
                                .iter()
                                .filter(|effect| effect.change().is_loss())
                                .map(|effect| effect.rule())
                                .collect::<BTreeSet<_>>();
                            Capability {
                                state: if rules.is_empty() {
                                    State::Faithful
                                } else {
                                    State::ApprovedAdaptation
                                },
                                rules,
                            }
                        })();
                        qualified_candidates[index] &= assessment.positive();
                        assessment
                    },
                ));
                if modes.contains(&mode) {
                    assessments.insert(mode, capability);
                }
            }
            profiles.insert(profile, assessments);
        }
        Self {
            scope: "request_preflight",
            source: super::defaults::source(),
            history_loop: "not_asserted",
            profiles,
            qualified_candidates,
        }
    }
}
#[derive(Serialize)]
struct TokenLimits {
    purpose: &'static str,
    context_window_tokens: Option<u64>,
    max_input_tokens: Option<u64>,
    max_output_tokens: Option<u64>,
    output_token_accounting: &'static str,
}
#[derive(Serialize)]
struct Reasoning {
    history: &'static str,
    activation: Choices,
    effort: BTreeMap<&'static str, Choices>,
}
impl Interface {
    pub(super) fn qualified_candidates(&self) -> &[bool] {
        &self.generation.agent_defaults.qualified_candidates
    }
    pub(crate) fn delivery_modes(&self) -> &[&'static str] {
        &self.delivery_modes
    }
    pub(crate) fn request_cases(
        &self,
    ) -> impl Iterator<Item = (&'static str, &'static str, &Capability)> {
        self.request_cases
            .iter()
            .map(|(name, (domain, capability))| (*name, *domain, capability))
    }
    pub(crate) fn defaults(&self) -> &DefaultRequests {
        &self.generation.agent_defaults
    }
    pub(crate) fn delivery_adaptations(
        &self,
    ) -> impl Iterator<Item = (&'static str, &'static str, &Capability)> {
        self.generation
            .delivery_adaptations
            .iter()
            .flat_map(|(mode, facts)| {
                facts
                    .iter()
                    .map(move |(fact, capability)| (*mode, *fact, capability))
            })
    }
    pub(super) fn from_bound(entry: &BoundEntry, request_bytes: usize) -> Self {
        let streaming = entry
            .candidates
            .iter()
            .all(|c| c.endpoint.execution.streaming);
        let delivery_modes = if streaming {
            vec!["json", "sse"]
        } else {
            vec!["json"]
        };
        let modes: Vec<_> = delivery_modes
            .iter()
            .map(|mode| ProbeMode::new(entry, *mode == "sse"))
            .collect();
        let assess = |case| assess_case(entry, &modes, case);
        let mut features = BTreeMap::new();
        let mut request_cases = BTreeMap::new();
        for (name, case) in [
            ("function_tools", Case::Tools(false)),
            ("strict_tool_schema", Case::Tools(true)),
            ("parallel_tool_calls", Case::Parallel),
            ("serial_tool_calls", Case::SerialTools),
            ("named_tool_choice", Case::NamedTool),
            ("allowed_tool_subset", Case::AllowedTools),
            ("ordered_tool_declarations", Case::OrderedTools),
            ("json_object_output", Case::JsonObject),
            ("json_schema_output", Case::JsonSchema),
            ("max_output_tokens", Case::MaximumOutput),
        ] {
            let (effective, admission, _) = assess(case);
            features.insert(name, effective);
            request_cases.insert(name, (case.domain(entry.client.protocol()), admission));
        }
        let effort_scope = if entry.client.protocol() == ClientProtocol::Messages {
            "response"
        } else {
            "reasoning"
        };
        let effort = ["response", "reasoning"]
            .into_iter()
            .map(|scope| {
                let assessments =
                    ["minimal", "low", "medium", "high", "xhigh", "max"].map(|level| {
                        let (accepted, _, native) = if scope == effort_scope {
                            assess(Case::Effort(level))
                        } else {
                            let absent = Capability::new(State::Unavailable);
                            (absent.clone(), absent.clone(), absent)
                        };
                        (level, accepted, native)
                    });
                let mut values = Choices::new(
                    assessments
                        .iter()
                        .map(|(level, _, native)| (*level, native.clone())),
                );
                values.compatibility_values = assessments
                    .into_iter()
                    .filter(|(_, accepted, native)| accepted.positive() && !native.positive())
                    .map(|(level, _, _)| level)
                    .collect();
                (scope, values)
            })
            .collect();
        let activation = Choices::new(
            ["enabled", "disabled", "adaptive"]
                .map(|mode| (mode, assess(Case::Activation(mode)).0)),
        );
        let history = entry
            .candidates
            .iter()
            .map(|candidate| candidate.endpoint.representation.reasoning_history())
            .collect::<Option<Vec<_>>>();
        let history = match history.as_deref() {
            Some([first, rest @ ..]) if rest.iter().all(|fact| fact == first) => first.name(),
            Some([_, ..]) => "non_uniform",
            _ => "not_assessed",
        };
        // Only complete comparable declarations produce a route-common planning ceiling.
        let common_limit =
            |select: fn(&crate::protocol::model_limits::ModelLimits) -> Option<u64>| {
                entry
                    .candidates
                    .iter()
                    .try_fold(u64::MAX, |minimum, candidate| {
                        select(candidate.endpoint.representation.model_limits())
                            .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                            .map(|n| minimum.min(n))
                    })
            };
        let token_limits = TokenLimits {
            purpose: "planning",
            context_window_tokens: common_limit(|limits| limits.context_window_tokens),
            max_input_tokens: common_limit(|limits| limits.maximum_input_tokens),
            max_output_tokens: common_limit(|limits| limits.maximum_output_tokens),
            output_token_accounting: "not_assessed",
        };
        let text = assess(Case::Text).0;
        let input = super::media::input(text.clone(), |case| assess(Case::Image(case)).0);
        let output = super::media::Output { text };
        let agent_defaults = DefaultRequests::from_bound(entry, &delivery_modes, request_bytes);
        let delivery_adaptations = delivery_modes
            .iter()
            .map(|mode| {
                (
                    *mode,
                    entry
                        .client
                        .delivery_dispositions(*mode == "sse")
                        .rules()
                        .map(|(fact, rule)| {
                            (
                                fact.name(),
                                Capability {
                                    state: State::ApprovedAdaptation,
                                    rules: BTreeSet::from([rule.name()]),
                                },
                            )
                        })
                        .collect(),
                )
            })
            .collect();
        Self {
            task: "generation",
            protocol: super::protocol_name(entry.client.protocol()),
            delivery_modes,
            request_cases,
            generation: Generation {
                scope: "route_common",
                composition: "not_asserted",
                agent_defaults,
                delivery_adaptations,
                input,
                output,
                token_limits,
                features,
                reasoning: Reasoning {
                    history,
                    activation,
                    effort,
                },
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Case {
    Text,
    Image(super::media::ImageCase),
    Tools(bool),
    Parallel,
    SerialTools,
    NamedTool,
    AllowedTools,
    OrderedTools,
    JsonObject,
    JsonSchema,
    MaximumOutput,
    Activation(&'static str),
    Effort(&'static str),
}
impl Case {
    fn domain(self, protocol: ClientProtocol) -> &'static str {
        match self {
            Self::SerialTools => "auto_function_choice_with_explicit_seriality",
            Self::NamedTool if protocol == ClientProtocol::Messages => "named_function_one_or_more",
            Self::NamedTool => "named_function_exactly_one",
            Self::AllowedTools => "required_flat_singleton_subset_of_two_root_functions",
            Self::OrderedTools => "root_function_then_distinct_inline_function_addition",
            _ => "simple_source_domain",
        }
    }
    fn protected_field(self) -> Option<Field> {
        match self {
            Self::MaximumOutput => Some(Field::MaximumOutput),
            Self::Activation(_) | Self::Effort(_) => Some(Field::Effort),
            Self::Tools(_) => Some(Field::Tools),
            Self::OrderedTools => Some(Field::Tools),
            Self::NamedTool | Self::AllowedTools => Some(Field::ToolChoice),
            Self::SerialTools => Some(Field::ParallelTools),
            _ => None,
        }
    }
    fn admitted_request(
        self,
        entry: &BoundEntry,
        stream: bool,
    ) -> Option<GenerationRequestEnvelope> {
        let protocol = entry.client.protocol();
        // Messages requires an output cap even for a plain text request.
        let cap = entry
            .candidates
            .iter()
            .filter_map(|c| {
                c.endpoint
                    .representation
                    .model_limits()
                    .maximum_output_tokens
            })
            .min()
            .unwrap_or(4096)
            .min(4096);
        let mut value = match protocol {
            ClientProtocol::Chat => json!({"messages":[{"role":"user","content":"text"}]}),
            ClientProtocol::Responses => json!({"input":"text"}),
            ClientProtocol::Messages => {
                json!({"messages":[{"role":"user","content":"text"}],"max_tokens":cap})
            }
            ClientProtocol::Interactions => json!({"input":"text"}),
        };
        value["model"] = json!(entry.public.id.as_str());
        value["stream"] = json!(stream);
        // A small closed object is a common declaration domain, not all JSON Schema.
        let schema = json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"],"additionalProperties":false});
        match self {
            Self::Text => {}
            Self::Image(image) => image.apply(&mut value, protocol)?,
            Self::Tools(_)
            | Self::Parallel
            | Self::SerialTools
            | Self::NamedTool
            | Self::AllowedTools
            | Self::OrderedTools => {
                let strict = matches!(self, Self::Tools(true));
                let function = json!({"name":"lookup","description":"Look up a value","parameters":schema,"strict":strict});
                value["tools"] = match protocol {
                    ClientProtocol::Chat => json!([{"type":"function","function":function}]),
                    ClientProtocol::Responses => {
                        json!([{"type":"function","name":"lookup","description":"Look up a value","parameters":schema,"strict":strict}])
                    }
                    ClientProtocol::Messages => {
                        json!([{"name":"lookup","description":"Look up a value","input_schema":schema,"strict":strict}])
                    }
                    ClientProtocol::Interactions => {
                        json!([{"type":"function","name":"lookup","description":"Look up a value","parameters":schema}])
                    }
                };
                if protocol == ClientProtocol::Interactions && strict {
                    value["generation_config"] = json!({"tool_choice":"validated"});
                }
                if matches!(self, Self::Parallel | Self::SerialTools) {
                    let serial = matches!(self, Self::SerialTools);
                    match protocol {
                        ClientProtocol::Messages => {
                            value["tool_choice"] =
                                json!({"type":"auto","disable_parallel_tool_use":serial})
                        }
                        ClientProtocol::Interactions => return None,
                        _ => value["parallel_tool_calls"] = json!(!serial),
                    }
                }
                if matches!(self, Self::NamedTool) {
                    value["tool_choice"] = match protocol {
                        ClientProtocol::Chat => {
                            json!({"type":"function","function":{"name":"lookup"}})
                        }
                        ClientProtocol::Responses => json!({"type":"function","name":"lookup"}),
                        // This is intentionally one-or-more, unlike OpenAI's exactly-one choice.
                        ClientProtocol::Messages => json!({"type":"tool","name":"lookup"}),
                        ClientProtocol::Interactions => return None,
                    };
                }
                if matches!(self, Self::AllowedTools) {
                    if protocol == ClientProtocol::Messages {
                        return None;
                    }
                    let mut second = value["tools"][0].clone();
                    if protocol == ClientProtocol::Chat {
                        second["function"]["name"] = json!("inspect");
                    } else {
                        second["name"] = json!("inspect");
                    }
                    value["tools"].as_array_mut()?.push(second);
                    match protocol {
                        ClientProtocol::Chat => {
                            value["tool_choice"] = json!({"type":"allowed_tools","allowed_tools":{"mode":"required",
                                "tools":[{"type":"function","function":{"name":"lookup"}}]}});
                        }
                        ClientProtocol::Responses => {
                            value["tool_choice"] = json!({"type":"allowed_tools","mode":"required",
                                "tools":[{"type":"function","name":"lookup"}]});
                        }
                        ClientProtocol::Interactions => {
                            value["generation_config"] = json!({"tool_choice":{"allowed_tools":{"mode":"any","tools":["lookup"]}}});
                        }
                        ClientProtocol::Messages => return None,
                    }
                }
                if matches!(self, Self::OrderedTools) {
                    match protocol {
                        ClientProtocol::Chat | ClientProtocol::Interactions => return None,
                        ClientProtocol::Responses => {
                            value["input"] = json!([{"role":"user","content":"text"},
                                {"type":"additional_tools","role":"developer","tools":[
                                    {"type":"function","name":"inspect","parameters":schema,"strict":false}]}]);
                        }
                        ClientProtocol::Messages => {
                            value["messages"].as_array_mut()?.push(json!({"role":"system","content":[
                                {"type":"tool_addition","tool":{"type":"tool_definition",
                                    "definition":{"name":"inspect","input_schema":schema,"strict":false}}}]}));
                        }
                    }
                }
            }
            Self::JsonObject | Self::JsonSchema => {
                let format = if matches!(self, Self::JsonObject) {
                    match protocol {
                        ClientProtocol::Interactions => {
                            json!({"type":"text","mime_type":"application/json"})
                        }
                        _ => json!({"type":"json_object"}),
                    }
                } else {
                    match protocol {
                        ClientProtocol::Chat => {
                            json!({"type":"json_schema","json_schema":{"name":"result","schema":schema,"strict":true}})
                        }
                        ClientProtocol::Responses => {
                            json!({"type":"json_schema","name":"result","schema":schema,"strict":true})
                        }
                        ClientProtocol::Messages => json!({"type":"json_schema","schema":schema}),
                        ClientProtocol::Interactions => {
                            json!({"type":"text","mime_type":"application/json","schema":schema})
                        }
                    }
                };
                match protocol {
                    ClientProtocol::Chat => value["response_format"] = format,
                    ClientProtocol::Responses => value["text"] = json!({"format":format}),
                    ClientProtocol::Messages if matches!(self, Self::JsonSchema) => {
                        value["output_config"] = json!({"format":format})
                    }
                    ClientProtocol::Messages => return None,
                    ClientProtocol::Interactions => value["response_format"] = format,
                }
            }
            Self::MaximumOutput => match protocol {
                ClientProtocol::Chat => value["max_completion_tokens"] = json!(cap),
                ClientProtocol::Responses => value["max_output_tokens"] = json!(cap),
                ClientProtocol::Messages => value["max_tokens"] = json!(cap),
                ClientProtocol::Interactions => {
                    value["generation_config"] = json!({"max_output_tokens":cap})
                }
            },
            Self::Effort(level) => match protocol {
                ClientProtocol::Chat => value["reasoning_effort"] = json!(level),
                ClientProtocol::Responses => value["reasoning"] = json!({"effort":level}),
                ClientProtocol::Messages => value["output_config"] = json!({"effort":level}),
                ClientProtocol::Interactions => {
                    value["generation_config"] = json!({"thinking_level":level})
                }
            },
            Self::Activation(mode) => match protocol {
                ClientProtocol::Messages => {
                    value["thinking"] = if mode == "enabled" {
                        json!({"type":"enabled","budget_tokens":1024})
                    } else {
                        json!({"type":mode})
                    }
                }
                ClientProtocol::Chat if mode == "disabled" => {
                    value["reasoning_effort"] = json!("none")
                }
                ClientProtocol::Responses if mode == "disabled" => {
                    value["reasoning"] = json!({"effort":"none"})
                }
                _ => return None,
            },
        }
        let mut request = entry
            .client
            .decode_client_request(&serde_json::to_vec(&value).ok()?)
            .ok()?;
        // Normal ingress always supplies request identity before candidate preflight.
        // This local placeholder creates neither a runtime session nor an affinity entry.
        request.conversation = Some(
            crate::semantic::context::ConversationContext::independent_request("text-discovery")
                .ok()?,
        );
        execution::admit(&entry.public, &request).ok()?;
        Some(request)
    }
}

/// Plain text is the control for every feature probe. Keep its result attached
/// to this exact candidate and mode, only while constructing one interface.
struct ProbeMode<'a> {
    stream: bool,
    candidates: Vec<(&'a BoundCandidate, Option<RequestProjection>)>,
}
impl<'a> ProbeMode<'a> {
    fn new(entry: &'a BoundEntry, stream: bool) -> Self {
        let base = Case::Text.admitted_request(entry, stream);
        let candidates = entry
            .candidates
            .iter()
            .map(|candidate| {
                let baseline = base.as_ref().and_then(|base| {
                    execution::plan::project_candidate(
                        &candidate.endpoint,
                        base,
                        Some(&entry.client),
                    )
                    .ok()
                });
                (candidate.as_ref(), baseline)
            })
            .collect();
        Self { stream, candidates }
    }
}
/// Derive effective support and request admission from the same projection.
fn assess_case(
    entry: &BoundEntry,
    modes: &[ProbeMode<'_>],
    case: Case,
) -> (Capability, Capability, Capability) {
    let negative = |state| {
        (
            Capability::new(state),
            Capability::new(state),
            Capability::new(state),
        )
    };
    let assessments: Vec<_> = modes
        .iter()
        .flat_map(|mode| {
            let request = match case {
                Case::Text => None,
                _ => case.admitted_request(entry, mode.stream),
            };
            mode.candidates.iter().map(move |(candidate, baseline)| {
                // A blocked plain request must not make every unrelated feature look unavailable.
                let Some(baseline) = baseline else {
                    return negative(State::NotAssessed);
                };
                let projection = if matches!(case, Case::Text) {
                    baseline
                } else {
                    let Some(request) = &request else {
                        return negative(State::Unavailable);
                    };
                    &match execution::plan::project_candidate(
                        &candidate.endpoint,
                        request,
                        Some(&entry.client),
                    ) {
                        Ok(projection) => projection,
                        Err(_) => return negative(State::Unavailable),
                    }
                };
                let mut ineffective = matches!(case, Case::Activation(_) | Case::Effort(_))
                    && baseline.value() == projection.value();
                let mut rules = BTreeSet::new();
                for effect in projection
                    .evidence()
                    .iter()
                    .filter(|e| e.change().is_loss())
                {
                    // Dropped control intent is not effective control support. Parallel permission
                    // is different: the existing named omission preserves always-enabled permission.
                    if effect.change() == Change::Omit
                        && (Some(effect.semantic_field()) == case.protected_field()
                            || matches!(case, Case::Activation(_) | Case::Effort(_))
                                && effect.semantic_field() == Field::ReasoningAllocation)
                    {
                        ineffective = true;
                    }
                    rules.insert(effect.rule());
                }
                let admission = Capability {
                    state: if rules.is_empty() {
                        State::Faithful
                    } else {
                        State::ApprovedAdaptation
                    },
                    rules,
                };
                let delegated_strict = matches!(case, Case::Tools(true))
                    && candidate
                        .endpoint
                        .representation
                        .dispositions()
                        .get(crate::semantic::task::generation::Feature::StrictTools)
                        == crate::lowering::disposition::Disposition::Delegate;
                let effective = if delegated_strict {
                    Capability::new(State::NotAssessed)
                } else if ineffective {
                    Capability::new(State::Unavailable)
                } else {
                    admission.clone()
                };
                // Native names survive the actual target projection unchanged. Scope-only
                // substitutions keep the level; quantization, aliases and budget presets do not.
                let renamed = matches!(case, Case::Effort(_))
                    && projection.evidence().iter().any(|effect| match effect {
                        crate::protocol::conversion::generation::Effect::EffortMapping {
                            input,
                            output,
                            ..
                        } => input.level != output.level,
                        crate::protocol::conversion::generation::Effect::Reasoning {
                            input,
                            output,
                            ..
                        } => {
                            input.effort.map(|effort| effort.level)
                                != output.effort.map(|effort| effort.level)
                        }
                        _ => false,
                    });
                let native = if renamed {
                    Capability::new(State::Unavailable)
                } else {
                    effective.clone()
                };
                (effective, admission, native)
            })
        })
        .collect();
    (
        Capability::common(
            assessments
                .iter()
                .map(|(effective, _, _)| effective.clone()),
        ),
        Capability::common(
            assessments
                .iter()
                .map(|(_, admission, _)| admission.clone()),
        ),
        Capability::common(assessments.into_iter().map(|(_, _, native)| native)),
    )
}
