//! Documented Bailian wire carriers; effective admission belongs to target dispositions.
//! OpenAI-compatible Chat/Responses, not the native DashScope RPC protocol.
use crate::{
    GenerationRequestEnvelope as Request,
    failure::CarrierReason,
    lowering::capabilities::ModelRequestPolicy,
    openai::{
        CodecError, GenerationApi, RequestRepresentation, dialect::adaptation::WireRules,
        function_tools, reasoning, shape::object,
    },
    semantic::{task::generation::*, value::Presence},
};
use serde_json::{Map, Value, json};

mod models;
pub use models::{effort_mapping, function_strictness};
pub(crate) use models::{rejects_budget, request_policy, sampling_values};
use models::{rejects_logprobs, total_output_ceiling};

pub(in crate::openai) const CONTROL_FIELDS: &[&str] =
    &["enable_thinking", "thinking_budget", "top_k"];
const MAX_TOP_K: u32 = 100;
pub(crate) const RESPONSES_MIN_OUTPUT: u64 = 16;
const UNOWNED: &[&str] = &[
    "extra_body",
    "parameters",
    "repetition_penalty",
    "tool_stream",
    "thinking",
    "chat_template_kwargs",
    "enable_search",
    "search_options",
    "enable_search_extension",
    "enable_code_interpreter",
    "use_multichannel",
    "vl_high_resolution_images",
    "ocr_options",
];

/// Registered controls cannot disappear under the unknown-field policy.
pub(in crate::openai) fn source(
    value: &Value,
    profile: GenerationApi,
    native: bool,
) -> Result<(), CodecError> {
    let o = object(value)?;
    if native {
        let model = o.get("model").and_then(Value::as_str).unwrap_or("");
        let effort = if profile == GenerationApi::Chat {
            o.get("reasoning_effort")
        } else {
            o.get("reasoning")
                .and_then(Value::as_object)
                .and_then(|r| r.get("effort"))
        };
        if request_policy(model, profile).reject_reasoning_off
            && effort.is_some_and(|v| v.as_str() == Some("none"))
        {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        // The IR ceiling counts total output. A native reply-only source cap
        // cannot be reinterpreted as that stronger bound without a selected
        // source-direction conversion. Target approximation is separate.
        if profile == GenerationApi::Responses
            && !model.is_empty()
            && !total_output_ceiling(model, profile)
            && o.get("max_output_tokens").is_some_and(|v| !v.is_null())
            && o.get("enable_thinking") != Some(&json!(false))
            && effort.and_then(Value::as_str) != Some("none")
        {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        if profile == GenerationApi::Responses && o.contains_key("stream_options")
            || profile == GenerationApi::Chat
                && o.get("stream_options")
                    .and_then(Value::as_object)
                    .is_some_and(|o| o.contains_key("include_obfuscation"))
        {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
    }
    for key in UNOWNED {
        if o.contains_key(*key) {
            return Err(CodecError::Unsupported(CarrierReason::UnknownField));
        }
    }
    for message in o
        .get(if profile == GenerationApi::Chat {
            "messages"
        } else {
            "input"
        })
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(message) = message.as_object() else {
            continue;
        };
        if message.contains_key("partial") || message.contains_key("prefix") {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        for part in message
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(part) = part.as_object() else {
                continue;
            };
            if [
                "cache_control",
                "min_pixels",
                "max_pixels",
                "total_pixels",
                "fps",
            ]
            .iter()
            .any(|k| part.contains_key(*k))
            {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            if native
                && part
                    .get("image_url")
                    .and_then(Value::as_object)
                    .is_some_and(|image| image.contains_key("detail"))
            {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
        }
    }
    if native && profile == GenerationApi::Chat && o.get("max_tokens").is_some_and(|v| !v.is_null())
    {
        let model = o.get("model").and_then(Value::as_str).unwrap_or("");
        let disabled = o.get("enable_thinking") == Some(&json!(false))
            || o.get("reasoning_effort") == Some(&json!("none"));
        if !total_output_ceiling(model, profile) && !disabled {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
    }
    Ok(())
}

pub(in crate::openai) fn read_controls(
    o: &Map<String, Value>,
    settings: &mut GenerationSettings,
    profile: GenerationApi,
) -> Result<(), CodecError> {
    if let Some(value) = o.get("enable_thinking") {
        let enabled = value.as_bool().ok_or(CodecError::invalid())?;
        let activation = if enabled {
            ReasoningActivation::Enabled
        } else {
            ReasoningActivation::Disabled
        };
        if !settings.reasoning.activation.is_none()
            && settings.reasoning.activation != Some(activation)
        {
            return Err(CodecError::invalid());
        }
        settings.reasoning.presence = ReasoningPresence::Present;
        settings.reasoning.activation = Some(activation);
    }
    if let Some(value) = o.get("thinking_budget") {
        if profile != GenerationApi::Chat {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        let budget = value
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or(CodecError::invalid())?;
        if !settings.effort.is_none() {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        if settings
            .controls
            .max_output_tokens
            .is_some_and(|cap| budget > cap)
        {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        settings.reasoning.presence = ReasoningPresence::Present;
        settings.reasoning.mode = Presence::Value(ReasoningMode::Budgeted);
        settings.reasoning.budget_tokens = Some(budget);
    }
    if let Some(value) = o.get("top_k") {
        if profile != GenerationApi::Chat {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        settings.controls.top_k = Some(
            value
                .as_u64()
                .filter(|v| (1..=u64::from(MAX_TOP_K)).contains(v))
                .ok_or(CodecError::Unsupported(CarrierReason::Unavailable))? as u32,
        );
    }
    settings.validate()?;
    Ok(())
}

/// Remove only fields with their own exact native carrier before the standard writer.
pub(in crate::openai) fn standard_reasoning(
    settings: &GenerationSettings,
    profile: GenerationApi,
) -> GenerationSettings {
    let mut standard = settings.clone();
    standard.reasoning.activation = None;
    if profile == GenerationApi::Chat {
        standard.reasoning.budget_tokens = None;
        if standard.reasoning.mode == Presence::Value(ReasoningMode::Budgeted) {
            standard.reasoning.mode = Presence::Absent;
        }
    }
    standard
}
pub(in crate::openai) fn extended(
    settings: &GenerationSettings,
    profile: GenerationApi,
    native: bool,
) -> bool {
    if native {
        reasoning::requires_extended_controls(&standard_reasoning(settings, profile))
    } else {
        reasoning::requires_extended_controls(settings)
    }
}
pub(in crate::openai) fn write_reasoning(
    settings: &GenerationSettings,
    o: &mut Map<String, Value>,
    profile: GenerationApi,
) -> Result<(), CodecError> {
    if let Some(activation) = settings.reasoning.activation.as_ref() {
        o.insert(
            "enable_thinking".into(),
            json!(*activation == ReasoningActivation::Enabled),
        );
    }
    if profile == GenerationApi::Chat
        && let Some(budget) = settings.reasoning.budget_tokens
    {
        o.insert("thinking_budget".into(), json!(budget));
    }
    let standard = standard_reasoning(settings, profile);
    reasoning::write_request(&standard, o, profile)?;
    if profile == GenerationApi::Responses && o.get("reasoning") == Some(&json!({})) {
        o.shift_remove("reasoning");
    }
    Ok(())
}

pub(in crate::openai) fn check_bound_request(
    target: &RequestRepresentation<'_>,
    profile: GenerationApi,
    model: &str,
) -> Result<(), CodecError> {
    check_semantic(target.semantic(), profile, model, &target.adaptation.rules)?;
    if let (Some(mapping), Some(control)) = (
        effort_mapping(model, profile),
        target.semantic().settings().effort.as_ref(),
    ) && (!mapping.native_levels.contains(&control.level) || control.scope != mapping.scope)
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    Ok(())
}
pub fn responses_reasoning_carrier(reasoning: &ReasoningItem, rules: &WireRules) -> bool {
    reasoning.replay.as_ref().is_none_or(|replay| {
        rules.reasoning.qwen4_responses_reasoning
            && reasoning.status == ItemLifecycle::Completed
            && replay.format() == ReplayFormat::ResponsesEncrypted
            && replay.replay_token().is_some()
    }) && reasoning
        .parts
        .iter()
        .all(|(_, part)| matches!(part, ReasoningContent::Summary(_)))
}

pub(in crate::openai) fn check_native_input(
    request: &Request,
    profile: GenerationApi,
    rules: &WireRules,
) -> Result<(), CodecError> {
    check_semantic(&request.task.semantic, profile, &request.model, rules)?;
    check_context(&request.context, &request.service_policy, profile)
}
pub(in crate::openai) fn check_context(
    ctx: &crate::semantic::context::ExecutionHints,
    service: &Option<crate::semantic::context::ServicePolicy>,
    profile: GenerationApi,
) -> Result<(), CodecError> {
    if !ctx.metadata.is_absent()
        || !ctx.max_tool_calls.is_none()
        || service.is_some()
        || profile == GenerationApi::Responses && !ctx.background.is_none()
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    Ok(())
}

// Native validation rejects these values. Public projection applies its own
// dispositions to the same fields before the writer sees them.
pub(crate) fn invalid_sampling(c: &GenerationControls) -> impl Iterator<Item = Feature> {
    [
        (
            Feature::Temperature,
            c.temperature().is_some_and(|v| !(0.0..2.0).contains(&v)),
        ),
        (Feature::TopP, c.top_p().is_some_and(|v| v <= 0.0)),
    ]
    .into_iter()
    .filter_map(|(feature, invalid)| invalid.then_some(feature))
}

pub(crate) fn invalid_integer_controls(c: &GenerationControls) -> impl Iterator<Item = Feature> {
    [
        (Feature::TopK, c.top_k.is_some_and(|v| v > MAX_TOP_K)),
        (
            Feature::Seed,
            c.seed
                .is_some_and(|v| !(0..=i64::from(i32::MAX)).contains(&v)),
        ),
    ]
    .into_iter()
    .filter_map(|(feature, invalid)| invalid.then_some(feature))
}

pub(crate) fn supports_function(tool: &FunctionTool) -> bool {
    tool.output_schema.is_none() && tool.dispatch.is_inactive()
}

fn check_root_tools(request: &GenerationRequest, profile: GenerationApi) -> Result<(), CodecError> {
    for tool in request.tools() {
        let ToolDefinition::Function(function) = tool else {
            return Err(CodecError::Unsupported(match profile {
                GenerationApi::Chat => CarrierReason::Tools,
                GenerationApi::Responses => CarrierReason::Unavailable,
            }));
        };
        if function.description.is_none() || !supports_function(function) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
    }
    Ok(())
}

pub(crate) fn unsupported_chat_choice(choice: Option<&ToolChoice>) -> bool {
    matches!(
        choice,
        Some(ToolChoice::Allowed { .. } | ToolChoice::Custom(_) | ToolChoice::Qualified(_))
    )
}

pub(crate) fn check_chat_forcing(
    request: &GenerationRequest,
    policy: ModelRequestPolicy,
) -> Result<(), CarrierReason> {
    match request.tool_choice() {
        Some(ToolChoice::Required) if policy.reject_required_tools => Err(CarrierReason::Tools),
        Some(ToolChoice::Specific(_))
            if request.reasoning().activation != Some(ReasoningActivation::Disabled) =>
        {
            Err(CarrierReason::Unavailable)
        }
        _ => Ok(()),
    }
}

pub(crate) fn responses_forced_choice(request: &GenerationRequest) -> bool {
    matches!(
        request.tool_choice(),
        Some(
            ToolChoice::Required
                | ToolChoice::Specific(_)
                | ToolChoice::Allowed { required: true, .. }
        )
    )
}

// An inline declaration can be active without occupying the sole root slot
// required by the selected wire carrier. Never move history in the writer.
pub(crate) fn supports_forced_choice(
    request: &GenerationRequest,
    policy: ModelRequestPolicy,
) -> bool {
    request.tools().len() == 1 && !policy.forced_tools_unavailable(request.reasoning())
}

pub(in crate::openai) fn check_semantic(
    semantic: &GenerationRequest,
    profile: GenerationApi,
    model: &str,
    rules: &WireRules,
) -> Result<(), CodecError> {
    let s = semantic.settings();
    let r = &s.reasoning;
    let c = &s.controls;
    let policy = request_policy(model, profile);
    if invalid_sampling(c).next().is_some()
        || sampling_values(model)
            .incompatible(semantic)
            .next()
            .is_some()
        || policy.reject_reasoning_off && r.activation == Some(ReasoningActivation::Disabled)
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if r.budget_tokens.is_some() && (rejects_budget(model) || !s.effort.is_none()) {
        return Err(CodecError::Unsupported(CarrierReason::Reasoning));
    }
    if invalid_integer_controls(c).next().is_some()
        || c.top_logprobs.is_some_and(|n| n > 5)
        || rejects_logprobs(model) && c.logprobs == Some(true)
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    if r.presence == ReasoningPresence::Null
        || r.replay_mismatch.is_some()
        || !r.presentation.is_absent() && !rules.qwen4_auto_summary(r)
        || !r.context.is_absent()
        || !r.mode.is_absent() && r.mode != Presence::Value(ReasoningMode::Budgeted)
    {
        return Err(CodecError::Unsupported(CarrierReason::Reasoning));
    }
    if profile == GenerationApi::Chat {
        if policy.text_output_only && !matches!(s.output(), OutputConstraint::Text) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        check_root_tools(semantic, profile)?;
        if unsupported_chat_choice(semantic.tool_choice()) {
            return Err(CodecError::Unsupported(CarrierReason::Tools));
        }
        if c.frequency_penalty().is_some() || !s.text.verbosity.is_none() {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        check_chat_forcing(semantic, policy).map_err(CodecError::Unsupported)?;
    } else {
        if c.has_extended_controls()
            || c.truncation.is_some()
            || s.text.verbosity.is_some()
            || r.encrypted_output()
            || r.budget_tokens.is_some()
            || !r.read_history.is_none()
            || c.max_output_tokens
                .is_some_and(|n| n < RESPONSES_MIN_OUTPUT)
        {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        check_root_tools(semantic, profile)?;
        if responses_forced_choice(semantic) && !supports_forced_choice(semantic, policy) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        for (_, item) in semantic.items() {
            // Phase omission is a public projection, not a native default.
            if matches!(item, Item::Message(m) if m.phase.is_some()) {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            if responses_item_rejection(item, policy, rules).is_some() {
                return Err(CodecError::Unsupported(match item {
                    Item::Reasoning(_) => CarrierReason::UnknownField,
                    _ => CarrierReason::Unavailable,
                }));
            }
        }
    }
    Ok(())
}

/// Projection checks retained history and reports all affected features.
/// Native intake and encoding reject the first violation without projecting.
pub(crate) fn responses_item_rejection(
    item: &Item,
    policy: ModelRequestPolicy,
    rules: &WireRules,
) -> Option<(&'static [Feature], &'static str)> {
    Some(match item {
        Item::ToolCall(call) if !call.context.is_direct() => (
            &[Feature::Tools],
            "the selected tool-call carrier cannot preserve this call context",
        ),
        Item::ToolResult(result)
            if !responses_tool_output(&result.output, policy.image_tool_results) =>
        {
            (
                &[Feature::Tools],
                "the selected function-output carrier cannot preserve this tool result",
            )
        }
        Item::Reasoning(reasoning) if !responses_reasoning_carrier(reasoning, rules) => (
            &[Feature::ReasoningHistory],
            "the selected history carrier cannot preserve the retained reasoning owner",
        ),
        Item::CustomCall(_) | Item::CustomResult(_) | Item::Program(_) | Item::ProgramOutput(_) => {
            (
                &[Feature::Tools],
                "the selected tool grammar cannot preserve this executable owner",
            )
        }
        Item::ConfigurationUpdate(_) => (
            &[Feature::Effort, Feature::ReasoningActivation],
            "the selected history grammar has no configuration-update carrier",
        ),
        Item::Compaction(_) => (
            &[Feature::Compaction],
            "the selected history grammar has no compaction-state carrier",
        ),
        _ => return None,
    })
}

/// The Responses function-output array carries text and images, not other media.
/// https://help.aliyun.com/en/model-studio/qwen-api-via-openai-responses
fn responses_tool_output(output: &ToolOutput, image_tool_results: bool) -> bool {
    output.is_text_only()
        || image_tool_results
            && matches!(output, ToolOutput::Parts(parts) if parts.iter().all(|part| matches!(
                &part.content,
                InputPart::Text(_) | InputPart::Resource(ResourceUse {
                    description: ResourceDescription::Image { .. },
                    ..
                })
            )))
}

/// Shared lowering preserves strictness only for a qualified model/API pair.
pub(in crate::openai) fn write_tools(
    s: &GenerationSettings,
    o: &mut Map<String, Value>,
    profile: GenerationApi,
) -> Result<(), CodecError> {
    if let Some(tools) = &s.tools {
        let mut values = vec![];
        for tool in tools {
            let ToolDefinition::Function(t) = tool else {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            };
            let mut value = json!({"type":"function","name":t.name.as_str(),"description":t.description.as_ref().ok_or(CodecError::invalid())?});
            if let Some(schema) = &t.parameters {
                value["parameters"] = schema.root().clone();
            }
            if let FunctionStrictness::Explicit(strict) = t.strict {
                value["strict"] = json!(strict);
            }
            values.push(if profile == GenerationApi::Chat {
                value
                    .as_object_mut()
                    .expect("function")
                    .shift_remove("type");
                json!({"type":"function","function":value})
            } else {
                value
            });
        }
        o.insert("tools".into(), json!(values));
    }
    if let Some(choice) = &s.tool_choice {
        let value = match choice {
            ToolChoice::Specific(name) if profile == GenerationApi::Responses => {
                json!({"type":"allowed_tools","mode":"required","tools":[{"type":"function","name":name.as_str()}]})
            }
            _ => function_tools::write_choice(choice, profile)?,
        };
        o.insert("tool_choice".into(), value);
    }
    if let Some(parallel) = s.parallel_tool_calls {
        o.insert("parallel_tool_calls".into(), json!(parallel));
    }
    Ok(())
}
