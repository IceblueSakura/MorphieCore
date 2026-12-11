//! Downstream Google Interactions request decoder: strict known fields, L5 rejections,
//! stateless admission checks, and normalized IR output.
use crate::{
    ClientProtocol, CodecError, DecodedRequest, GenerationRequestEnvelope as Request,
    conversion::generation::EvidenceDelta,
    failure::{CarrierReason, ShapeReason},
    fidelity::FidelityRecords,
    semantic::{
        context::ServicePolicy,
        task::generation::*,
        value::{JsonError, JsonLimits, Presence, Text, json_size, parse_json},
    },
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const TOP_FIELDS: &[&str] = &[
    "model",
    "input",
    "system_instruction",
    "tools",
    "generation_config",
    "response_format",
    "response_mime_type",
    "response_modalities",
    "safety_settings",
    "service_tier",
    "labels",
    "stream",
    "store",
    "previous_interaction_id",
    "background",
    "continuation_token",
];

const UNSUPPORTED_TOP_FIELDS: &[&str] = &[
    "agent",
    "agent_config",
    "max_total_tokens",
    "environment",
    "webhook_config",
    "cached_content",
];

const GENERATION_CONFIG_FIELDS: &[&str] = &[
    "max_output_tokens",
    "seed",
    "stop_sequences",
    "temperature",
    "top_p",
    "thinking_level",
    "thinking_summaries",
    "tool_choice",
    "image_config",
    "speech_config",
    "transcription_config",
    "video_config",
];

const UNSUPPORTED_GENERATION_CONFIG_FIELDS: &[&str] = &[
    "image_config",
    "speech_config",
    "transcription_config",
    "video_config",
];

const HOSTED_TOOL_TYPES: &[&str] = &[
    "google_search",
    "code_execution",
    "url_context",
    "file_search",
    "google_maps",
    "computer_use",
    "mcp_server",
    "retrieval",
];

const MAX_IGNORED: usize = 32;

fn parse(bytes: &[u8]) -> Result<Value, CodecError> {
    parse_json(bytes, JsonLimits::ENVELOPE).map_err(|e| match e {
        JsonError::Invalid => CodecError::Invalid(ShapeReason::Json),
        JsonError::Limit(resource) => CodecError::from(JsonError::Limit(resource)),
    })
}

fn object(value: &Value) -> Result<&Map<String, Value>, CodecError> {
    value.as_object().ok_or(CodecError::invalid())
}

fn keep(value: &mut Value, allowed: &[&str], ignored: &mut BTreeSet<String>) {
    if let Some(o) = value.as_object_mut() {
        o.retain(|k, _| {
            let known = allowed.contains(&k.as_str());
            if !known && ignored.len() < MAX_IGNORED {
                ignored.insert(k.clone());
            }
            known
        });
    }
}

fn text_required(raw: &str, what: &'static str) -> Result<Text, CodecError> {
    Text::new(raw, what, MAX_TEXT_BYTES).map_err(|_| CodecError::Limit)
}

fn text_allowing_empty(raw: &str, what: &'static str) -> Result<Text, CodecError> {
    Text::allowing_empty(raw, what, MAX_TEXT_BYTES).map_err(|_| CodecError::Limit)
}

fn label(raw: &str) -> Result<String, CodecError> {
    if raw.is_empty() || raw.len() > 256 || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CodecError::invalid());
    }
    Ok(raw.to_owned())
}

fn validate_cloud_label_key(key: &str) -> Result<(), CodecError> {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return Err(CodecError::invalid());
    };
    if !matches!(
        get_general_category(first),
        Category::LowercaseLetter | Category::OtherLetter
    ) {
        return Err(CodecError::invalid());
    }
    if key.chars().count() > 63 || !chars.all(is_valid_cloud_label_char) {
        return Err(CodecError::invalid());
    }
    Ok(())
}

fn validate_cloud_label_value(value: &str) -> Result<(), CodecError> {
    if value.chars().count() > 63 || !value.chars().all(is_valid_cloud_label_char) {
        return Err(CodecError::invalid());
    }
    Ok(())
}

fn is_valid_cloud_label_char(c: char) -> bool {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};
    matches!(c, '_' | '-')
        || matches!(
            get_general_category(c),
            Category::LowercaseLetter
                | Category::OtherLetter
                | Category::DecimalNumber
                | Category::LetterNumber
                | Category::OtherNumber
        )
}

/// Detect stateful request flags so Gateway returns `stateful_api_disabled` before dispatch.
pub fn is_stateful_request(bytes: &[u8]) -> Result<bool, CodecError> {
    let value = parse(bytes)?;
    let Some(o) = value.as_object() else {
        return Ok(false);
    };
    let store_true = o.get("store") == Some(&Value::Bool(true));
    let background_true = o.get("background") == Some(&Value::Bool(true));
    let prev_id = o
        .get("previous_interaction_id")
        .is_some_and(Value::is_string);
    let cont_token = o.get("continuation_token").is_some_and(Value::is_string);
    Ok(store_true || background_true || prev_id || cont_token)
}

struct Intake {
    scope: LocalScope,
    items: Vec<(ItemId, Item)>,
    resources: ResourceTable,
    call_ids: BTreeSet<String>,
}

impl Intake {
    fn new(scope: LocalScope) -> Self {
        Self {
            scope,
            items: Vec::new(),
            resources: ResourceTable::default(),
            call_ids: BTreeSet::new(),
        }
    }

    fn next_item_id(&self) -> Result<ItemId, CodecError> {
        if self.items.len() >= MAX_ITEMS {
            return Err(CodecError::Limit);
        }
        Ok(ItemId::scoped(self.scope, self.items.len() as u64 + 1))
    }

    fn push_item(&mut self, item: Item) -> Result<(), CodecError> {
        let id = self.next_item_id()?;
        self.items.push((id, item));
        Ok(())
    }

    fn register_resource(&mut self, resource: Resource) -> Result<ResourceUse, CodecError> {
        let id = ResourceId::scoped(self.scope, self.resources.len() as u64 + 1);
        self.resources = std::mem::take(&mut self.resources).insert(id, resource.location)?;
        Ok(ResourceUse {
            id,
            description: resource.description,
        })
    }

    fn decode_content_part(
        &mut self,
        value: &Value,
        in_tool_result: bool,
        ignored: &mut BTreeSet<String>,
    ) -> Result<ContentPart, CodecError> {
        let mut clone = value.clone();
        let kind = clone
            .get("type")
            .and_then(Value::as_str)
            .ok_or(CodecError::invalid())?
            .to_owned();
        let allowed = match kind.as_str() {
            "text" => &["type", "text", "annotations"][..],
            "image" => &["type", "data", "mime_type", "uri", "resolution"][..],
            "audio" => &[
                "type",
                "data",
                "mime_type",
                "uri",
                "channels",
                "sample_rate",
            ][..],
            "video" => &[
                "type",
                "data",
                "mime_type",
                "uri",
                "name",
                "processing",
                "resolution",
            ][..],
            "document" => &["type", "data", "mime_type", "uri"][..],
            _ => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
        };
        keep(&mut clone, allowed, ignored);
        let o = clone.as_object().ok_or(CodecError::invalid())?;

        match kind.as_str() {
            "text" => {
                if o.get("annotations")
                    .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                {
                    return Err(CodecError::Unsupported(CarrierReason::Annotations));
                }
                let raw = o
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(CodecError::invalid())?;
                Ok(ContentPart::Text(
                    text_allowing_empty(raw, "Interactions text content")?.into(),
                ))
            }
            "image" => {
                let resolution = match o.get("resolution") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(match s.as_str() {
                        "low" => ImageDetail::Low,
                        "high" => ImageDetail::High,
                        "ultra_high" => ImageDetail::Original,
                        "medium" => {
                            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                        }
                        _ => return Err(CodecError::invalid()),
                    }),
                    _ => return Err(CodecError::invalid()),
                };
                let location = decode_resource_location(o)?;
                let resource = Resource {
                    location,
                    description: ResourceDescription::Image {
                        detail: resolution,
                        size_policy: ImageSizePolicy::AllowDownsize,
                    },
                };
                Ok(ContentPart::Resource(self.register_resource(resource)?))
            }
            "audio" if !in_tool_result => {
                if o.get("channels").is_some_and(|v| !v.is_null())
                    || o.get("sample_rate").is_some_and(|v| !v.is_null())
                {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                let resource = Resource {
                    location: decode_resource_location(o)?,
                    description: ResourceDescription::Audio,
                };
                Ok(ContentPart::Resource(self.register_resource(resource)?))
            }
            "video" if !in_tool_result => {
                if o.get("name").is_some_and(|v| !v.is_null())
                    || o.get("processing").is_some_and(|v| !v.is_null())
                    || o.get("resolution").is_some_and(|v| !v.is_null())
                {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                let resource = Resource {
                    location: decode_resource_location(o)?,
                    description: ResourceDescription::Video,
                };
                Ok(ContentPart::Resource(self.register_resource(resource)?))
            }
            "document" if !in_tool_result => {
                let resource = Resource {
                    location: decode_resource_location(o)?,
                    description: ResourceDescription::File(FileDescription {
                        filename: None,
                        context: None,
                        detail: None,
                    }),
                };
                Ok(ContentPart::Resource(self.register_resource(resource)?))
            }
            _ => Err(CodecError::Unsupported(CarrierReason::Unavailable)),
        }
    }

    fn push_user_content(
        &mut self,
        values: &[Value],
        ignored: &mut BTreeSet<String>,
    ) -> Result<(), CodecError> {
        if values.is_empty() || values.len() > MAX_ITEMS {
            return Err(if values.is_empty() {
                CodecError::invalid()
            } else {
                CodecError::Limit
            });
        }
        let id = self.next_item_id()?;
        let base = id.get() * (MAX_ITEMS as u64 + 1);
        let parts = values
            .iter()
            .enumerate()
            .map(|(idx, value)| {
                let content = self.decode_content_part(value, false, ignored)?;
                Ok(Part::new(
                    PartId::scoped(self.scope, base + idx as u64),
                    content,
                ))
            })
            .collect::<Result<Vec<_>, CodecError>>()?;
        self.push_item(Item::Message(Message {
            participant: None,
            role: MessageRole::User,
            parts,
            status: ItemLifecycle::Completed,
            phase: None,
        }))
    }
}

fn decode_resource_location(o: &Map<String, Value>) -> Result<ResourceLocation, CodecError> {
    let data = match o.get("data") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return Err(CodecError::invalid()),
    };
    let mime_type = match o.get("mime_type") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return Err(CodecError::invalid()),
    };
    let uri = match o.get("uri") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return Err(CodecError::invalid()),
    };

    match (data, mime_type, uri) {
        (Some(data), Some(mime), None) => Ok(ResourceLocation::Inline {
            media_type: text_required(mime, "Interactions media mime_type")?,
            data_base64: text_required(data, "Interactions media data")?,
        }),
        (None, _, Some(uri)) => Ok(ResourceLocation::Url(text_required(
            uri,
            "Interactions media uri",
        )?)),
        _ => Err(CodecError::invalid()),
    }
}

fn decode_input(
    intake: &mut Intake,
    input: &Value,
    ignored: &mut BTreeSet<String>,
) -> Result<(), CodecError> {
    match input {
        Value::String(text) => {
            let id = intake.next_item_id()?;
            let part = Part::new(
                PartId::scoped(intake.scope, id.get() * (MAX_ITEMS as u64 + 1)),
                ContentPart::Text(text_allowing_empty(text, "Interactions input text")?.into()),
            );
            intake.push_item(Item::Message(Message {
                participant: None,
                role: MessageRole::User,
                parts: vec![part],
                status: ItemLifecycle::Completed,
                phase: None,
            }))
        }
        Value::Object(_) => intake.push_user_content(std::slice::from_ref(input), ignored),
        Value::Array(items) => {
            if items.is_empty() {
                return Err(CodecError::invalid());
            }
            if items.len() > MAX_ITEMS {
                return Err(CodecError::Limit);
            }
            let first = object(&items[0])?;
            let first_type = first
                .get("type")
                .and_then(Value::as_str)
                .ok_or(CodecError::invalid())?;
            if is_content_type(first_type) {
                if !items.iter().all(|item| {
                    item.as_object()
                        .and_then(|o| o.get("type"))
                        .and_then(Value::as_str)
                        .is_some_and(is_content_type)
                }) {
                    return Err(CodecError::invalid());
                }
                intake.push_user_content(items, ignored)
            } else {
                for step in items {
                    decode_step(intake, step, ignored)?;
                }
                Ok(())
            }
        }
        _ => Err(CodecError::invalid()),
    }
}

fn is_content_type(kind: &str) -> bool {
    matches!(kind, "text" | "image" | "audio" | "video" | "document")
}

fn decode_step(
    intake: &mut Intake,
    step: &Value,
    ignored: &mut BTreeSet<String>,
) -> Result<(), CodecError> {
    let mut clone = step.clone();
    let kind = clone
        .get("type")
        .and_then(Value::as_str)
        .ok_or(CodecError::invalid())?
        .to_owned();
    let allowed = match kind.as_str() {
        "user_input" => &["type", "content"][..],
        "model_output" => &["type", "content", "error"][..],
        "thought" => &["type", "summary", "signature"][..],
        "function_call" => &["type", "id", "name", "arguments", "signature"][..],
        "function_result" => &["type", "call_id", "name", "result", "is_error"][..],
        _ => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
    };
    keep(&mut clone, allowed, ignored);
    let o = clone.as_object().ok_or(CodecError::invalid())?;

    match kind.as_str() {
        "user_input" => {
            let content = o
                .get("content")
                .and_then(Value::as_array)
                .ok_or(CodecError::invalid())?;
            intake.push_user_content(content, ignored)
        }
        "model_output" => {
            if o.get("error").is_some_and(|v| !v.is_null()) {
                return Err(CodecError::Unsupported(CarrierReason::StepError));
            }
            let content = o
                .get("content")
                .and_then(Value::as_array)
                .ok_or(CodecError::invalid())?;
            if content.is_empty() || content.len() > MAX_ITEMS {
                return Err(if content.is_empty() {
                    CodecError::invalid()
                } else {
                    CodecError::Limit
                });
            }
            let id = intake.next_item_id()?;
            let base = id.get() * (MAX_ITEMS as u64 + 1);
            let mut parts = Vec::with_capacity(content.len());
            for (idx, part_val) in content.iter().enumerate() {
                let mut part_clone = part_val.clone();
                if part_clone.get("type").and_then(Value::as_str) != Some("text") {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                keep(&mut part_clone, &["type", "text", "annotations"], ignored);
                let po = part_clone.as_object().ok_or(CodecError::invalid())?;
                if po
                    .get("annotations")
                    .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                {
                    return Err(CodecError::Unsupported(CarrierReason::Annotations));
                }
                let raw = po
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(CodecError::invalid())?;
                parts.push(Part::new(
                    PartId::scoped(intake.scope, base + idx as u64),
                    ContentPart::Text(
                        text_allowing_empty(raw, "Interactions model_output")?.into(),
                    ),
                ));
            }
            intake.push_item(Item::Message(Message {
                participant: None,
                role: MessageRole::Assistant,
                parts,
                status: ItemLifecycle::Completed,
                phase: None,
            }))
        }
        "thought" => {
            let id = intake.next_item_id()?;
            let base = id.get() * (MAX_ITEMS as u64 + 1);
            let mut parts = Vec::new();
            if let Some(summary_val) = o.get("summary").filter(|v| !v.is_null()) {
                let summary_list = summary_val.as_array().ok_or(CodecError::invalid())?;
                if summary_list.len() > MAX_ITEMS {
                    return Err(CodecError::Limit);
                }
                for (idx, entry) in summary_list.iter().enumerate() {
                    let mut entry_clone = entry.clone();
                    keep(&mut entry_clone, &["type", "text", "annotations"], ignored);
                    let eo = entry_clone.as_object().ok_or(CodecError::invalid())?;
                    if eo.get("type").and_then(Value::as_str) != Some("text") {
                        return Err(CodecError::invalid());
                    }
                    if eo
                        .get("annotations")
                        .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                    {
                        return Err(CodecError::Unsupported(CarrierReason::Annotations));
                    }
                    let raw = eo
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(CodecError::invalid())?;
                    parts.push((
                        PartId::scoped(intake.scope, base + idx as u64),
                        ReasoningContent::Summary(text_allowing_empty(
                            raw,
                            "Interactions thought summary",
                        )?),
                    ));
                }
            }
            let replay = match o.get("signature") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => {
                    return Err(CodecError::Invalid(ShapeReason::Signature));
                }
                Some(Value::String(s)) => Some(ReplayValue::final_value(
                    ReplayFormat::ResponsesEncrypted,
                    text_required(s, "Interactions thought signature")?,
                )),
                Some(_) => return Err(CodecError::Invalid(ShapeReason::Signature)),
            };
            if parts.is_empty() && replay.is_none() {
                return Err(CodecError::invalid());
            }
            intake.push_item(Item::Reasoning(ReasoningItem {
                parts,
                status: ItemLifecycle::Completed,
                replay,
            }))
        }
        "function_call" => {
            if o.get("signature").is_some_and(|v| !v.is_null()) {
                return Err(CodecError::Unsupported(CarrierReason::Replay));
            }
            let call_id = o
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(CodecError::invalid())?;
            if !intake.call_ids.insert(call_id.to_owned()) {
                return Err(CodecError::invalid());
            }
            let name = o
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(CodecError::invalid())?;
            let arguments = o
                .get("arguments")
                .filter(|v| v.is_object())
                .ok_or(CodecError::invalid())?;
            let raw_args = serde_json::to_string(arguments).map_err(|_| CodecError::invalid())?;
            if raw_args.len() > MAX_TEXT_BYTES {
                return Err(CodecError::Limit);
            }
            intake.push_item(Item::ToolCall(ToolCall {
                replay: None,
                call_id: text_required(call_id, "Interactions call id")?,
                cache: None,
                name: text_required(name, "Interactions call name")?,
                arguments: ToolArguments::Raw(raw_args),
                status: ItemLifecycle::Completed,
                context: Default::default(),
            }))
        }
        "function_result" => {
            let call_id = o
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(CodecError::invalid())?;
            let name = match o.get("name") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() => {
                    Some(text_required(s, "Interactions function_result name")?)
                }
                _ => return Err(CodecError::invalid()),
            };
            let is_error = match o.get("is_error") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                _ => return Err(CodecError::invalid()),
            };
            let output = match o.get("result") {
                Some(Value::String(s)) => {
                    if s.len() > MAX_TEXT_BYTES {
                        return Err(CodecError::Limit);
                    }
                    ToolOutput::Text(s.clone())
                }
                Some(obj @ Value::Object(_)) => {
                    json_size(obj, MAX_TOTAL_BYTES).map_err(|_| CodecError::Limit)?;
                    ToolOutput::Structured(StructuredValue::new(obj.clone())?)
                }
                Some(Value::Array(items)) => {
                    if items.len() > MAX_ITEMS {
                        return Err(CodecError::Limit);
                    }
                    let id = intake.next_item_id()?;
                    let base = id.get() * (MAX_ITEMS as u64 + 1);
                    let mut parts = Vec::with_capacity(items.len());
                    for (idx, sub) in items.iter().enumerate() {
                        let content = match intake.decode_content_part(sub, true, ignored)? {
                            ContentPart::Text(t) => InputPart::Text(text_allowing_empty(
                                t.as_str(),
                                "Interactions result text",
                            )?),
                            ContentPart::Resource(r) => InputPart::Resource(r),
                            _ => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
                        };
                        parts.push(Part::new(
                            PartId::scoped(intake.scope, base + idx as u64),
                            content,
                        ));
                    }
                    ToolOutput::Parts(parts)
                }
                _ => return Err(CodecError::invalid()),
            };
            intake.push_item(Item::ToolResult(ToolResult {
                call_id: Some(text_required(
                    call_id,
                    "Interactions function_result call_id",
                )?),
                cache: None,
                name,
                output,
                is_error,
                execution: None,
                status: None,
                context: Default::default(),
            }))
        }
        _ => Err(CodecError::Unsupported(CarrierReason::Unavailable)),
    }
}

fn decode_tools(
    value: &Value,
    ignored: &mut BTreeSet<String>,
) -> Result<Vec<ToolDefinition>, CodecError> {
    let array = value.as_array().ok_or(CodecError::invalid())?;
    if array.len() > MAX_TOOLS {
        return Err(CodecError::Limit);
    }
    let mut out = Vec::with_capacity(array.len());
    for entry in array {
        let mut clone = entry.clone();
        let kind = clone
            .get("type")
            .and_then(Value::as_str)
            .ok_or(CodecError::invalid())?
            .to_owned();
        if HOSTED_TOOL_TYPES.contains(&kind.as_str()) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        if kind != "function" {
            return Err(CodecError::invalid());
        }
        keep(
            &mut clone,
            &["type", "name", "description", "parameters"],
            ignored,
        );
        let o = clone.as_object().ok_or(CodecError::invalid())?;
        let name = o
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or(CodecError::invalid())?;
        let description = match o.get("description") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if s.len() > MAX_TEXT_BYTES {
                    return Err(CodecError::Limit);
                }
                Some(s.clone())
            }
            _ => return Err(CodecError::invalid()),
        };
        let parameters = match o.get("parameters") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => {
                let schema = SchemaDocument::from(v.clone());
                schema.validate()?;
                Some(schema)
            }
            _ => return Err(CodecError::invalid()),
        };
        out.push(ToolDefinition::Function(FunctionTool {
            name: text_required(name, "Interactions tool name")?,
            description,
            parameters,
            output_schema: None,
            strict: FunctionStrictness::Omitted(StrictDefault::NonStrict),
            dispatch: ToolDispatch::default(),
            cache: None,
            input_examples: None,
            eager_input: None,
        }));
    }
    Ok(out)
}

fn decode_tool_choice(
    value: &Value,
    settings: &mut GenerationSettings,
    ignored: &mut BTreeSet<String>,
) -> Result<(), CodecError> {
    let mut strict_validated = false;
    let choice = match value {
        Value::String(mode) => match mode.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "any" => ToolChoice::Required,
            "validated" => {
                strict_validated = true;
                ToolChoice::Auto
            }
            _ => return Err(CodecError::invalid()),
        },
        Value::Object(_) => {
            let mut root = value.clone();
            keep(&mut root, &["allowed_tools"], ignored);
            let Some(allowed_val) = root.get_mut("allowed_tools") else {
                return Err(CodecError::invalid());
            };
            keep(allowed_val, &["mode", "tools"], ignored);
            let allowed = allowed_val.as_object().ok_or(CodecError::invalid())?;
            let mode = match allowed.get("mode") {
                None | Some(Value::Null) => "auto",
                Some(Value::String(s)) => s.as_str(),
                _ => return Err(CodecError::invalid()),
            };
            if !matches!(mode, "auto" | "any" | "none" | "validated") {
                return Err(CodecError::invalid());
            }
            if mode == "validated" {
                strict_validated = true;
            }
            let tools = match allowed.get("tools") {
                None | Some(Value::Null) => None,
                Some(Value::Array(list)) => {
                    if list.len() > MAX_TOOLS {
                        return Err(CodecError::Limit);
                    }
                    let mut refs = Vec::with_capacity(list.len());
                    for entry in list {
                        let name = entry
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or(CodecError::invalid())?;
                        refs.push(ToolReference {
                            kind: ToolKind::Function,
                            name: text_required(name, "Interactions allowed_tools name")?,
                            namespace: None,
                        });
                    }
                    Some(refs)
                }
                _ => return Err(CodecError::invalid()),
            };
            match (mode, tools) {
                ("none", Some(refs)) if !refs.is_empty() => return Err(CodecError::invalid()),
                ("none", _) => ToolChoice::None,
                ("any", Some(refs)) if !refs.is_empty() => ToolChoice::Allowed {
                    required: true,
                    tools: refs,
                },
                ("any", _) => ToolChoice::Required,
                (_, Some(refs)) if !refs.is_empty() => ToolChoice::Allowed {
                    required: false,
                    tools: refs,
                },
                _ => ToolChoice::Auto,
            }
        }
        _ => return Err(CodecError::invalid()),
    };

    if strict_validated {
        let Some(tools) = settings.tools.as_mut() else {
            return Err(CodecError::invalid());
        };
        for tool in tools.iter_mut() {
            if let ToolDefinition::Function(f) = tool {
                f.strict = FunctionStrictness::Explicit(true);
            }
        }
    }
    settings.tool_choice = Some(choice);
    Ok(())
}

fn decode_generation_config(
    value: &Value,
    settings: &mut GenerationSettings,
    ignored: &mut BTreeSet<String>,
) -> Result<(), CodecError> {
    let mut clone = value.clone();
    keep(&mut clone, GENERATION_CONFIG_FIELDS, ignored);
    let o = clone.as_object().ok_or(CodecError::invalid())?;
    for key in UNSUPPORTED_GENERATION_CONFIG_FIELDS {
        if o.get(*key).is_some_and(|v| !v.is_null()) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
    }
    if let Some(v) = o.get("max_output_tokens").filter(|v| !v.is_null()) {
        settings.controls.max_output_tokens =
            Some(v.as_u64().filter(|n| *n > 0).ok_or(CodecError::invalid())?);
    }
    if let Some(v) = o.get("seed").filter(|v| !v.is_null()) {
        settings.controls.seed = Some(v.as_i64().ok_or(CodecError::invalid())?);
    }
    if let Some(v) = o.get("stop_sequences").filter(|v| !v.is_null()) {
        settings.controls.stop_sequences =
            crate::generation_controls::stops(Some(v), false, MAX_ITEMS)?;
    }
    if let Some(v) = o.get("temperature").filter(|v| !v.is_null()) {
        let temp = v.as_f64().ok_or(CodecError::invalid())?;
        if !temp.is_finite() || !(0.0..=2.0).contains(&temp) {
            return Err(CodecError::invalid());
        }
        settings.controls = settings.controls.clone().with_temperature(temp)?;
    }
    if let Some(v) = o.get("top_p").filter(|v| !v.is_null()) {
        let top_p = v.as_f64().ok_or(CodecError::invalid())?;
        settings.controls = settings.controls.clone().with_top_p(top_p)?;
    }
    if let Some(v) = o.get("thinking_level").filter(|v| !v.is_null()) {
        let level = match v.as_str() {
            Some("minimal") => EffortLevel::Minimal,
            Some("low") => EffortLevel::Low,
            Some("medium") => EffortLevel::Medium,
            Some("high") => EffortLevel::High,
            Some("xhigh") => EffortLevel::XHigh,
            _ => return Err(CodecError::invalid()),
        };
        settings.effort = Some(EffortControl {
            scope: EffortScope::Reasoning,
            level,
        });
    }
    if let Some(v) = o.get("thinking_summaries").filter(|v| !v.is_null()) {
        match v.as_str() {
            Some("auto") => {
                settings.reasoning = ReasoningRequest::present(Some(ReasoningSummary::Auto));
            }
            Some("none") => {
                settings.reasoning = ReasoningRequest::present(None);
                settings.reasoning.presentation.visibility = Some(ReasoningDisplay::Omitted);
            }
            _ => return Err(CodecError::invalid()),
        }
    }
    if let Some(v) = o.get("tool_choice").filter(|v| !v.is_null()) {
        decode_tool_choice(v, settings, ignored)?;
    }
    Ok(())
}

fn decode_response_format(
    format: Option<&Value>,
    deprecated_mime: Option<&str>,
    ignored: &mut BTreeSet<String>,
) -> Result<Option<OutputConstraint>, CodecError> {
    if format.is_none_or(Value::is_null) {
        return match deprecated_mime {
            None => Ok(None),
            Some("text/plain") => Ok(Some(OutputConstraint::Text)),
            Some("application/json") => Ok(Some(OutputConstraint::JsonObject)),
            Some(_) => Err(CodecError::Unsupported(CarrierReason::Unavailable)),
        };
    }
    let format = format.expect("checked non-null");
    let single = if let Some(array) = format.as_array() {
        if array.is_empty() {
            return Err(CodecError::invalid());
        }
        if array.len() != 1 {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
        &array[0]
    } else {
        format
    };
    let obj = single.as_object().ok_or(CodecError::invalid())?;
    let mut clone = single.clone();
    match obj.get("type").and_then(Value::as_str) {
        Some("text") => {
            keep(&mut clone, &["type", "mime_type", "schema"], ignored);
            let o = clone.as_object().ok_or(CodecError::invalid())?;
            let mime = match o.get("mime_type") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                _ => return Err(CodecError::invalid()),
            };
            if let (Some(a), Some(b)) = (mime, deprecated_mime)
                && a != b
            {
                return Err(CodecError::invalid());
            }
            let effective_mime = mime.or(deprecated_mime);
            let schema = match o.get("schema") {
                None | Some(Value::Null) => None,
                Some(v @ Value::Object(_)) => {
                    let doc = SchemaDocument::from(v.clone());
                    doc.validate()?;
                    Some(doc)
                }
                _ => return Err(CodecError::invalid()),
            };
            match (effective_mime, schema) {
                (None | Some("text/plain"), None) => Ok(Some(OutputConstraint::Text)),
                (None | Some("text/plain"), Some(_)) => Err(CodecError::invalid()),
                (Some("application/json"), None) => Ok(Some(OutputConstraint::JsonObject)),
                (Some("application/json"), Some(schema)) => {
                    Ok(Some(OutputConstraint::JsonSchema {
                        name: None,
                        description: None,
                        schema,
                        strict: None,
                    }))
                }
                _ => Err(CodecError::Unsupported(CarrierReason::Unavailable)),
            }
        }
        Some("image" | "audio" | "video") => {
            Err(CodecError::Unsupported(CarrierReason::Unavailable))
        }
        // Deprecated v1beta raw JSON Schema paired with `response_mime_type`.
        _ => {
            if deprecated_mime != Some("application/json") {
                return Err(CodecError::invalid());
            }
            let doc = SchemaDocument::from(single.clone());
            doc.validate()?;
            Ok(Some(OutputConstraint::JsonSchema {
                name: None,
                description: None,
                schema: doc,
                strict: None,
            }))
        }
    }
}

pub fn decode_client_request(bytes: &[u8]) -> Result<Request, CodecError> {
    let mut value = parse(bytes)?;
    let o = value.as_object().ok_or(CodecError::invalid())?;
    for key in UNSUPPORTED_TOP_FIELDS {
        if o.get(*key).is_some_and(|v| !v.is_null()) {
            return Err(CodecError::Unsupported(CarrierReason::Unavailable));
        }
    }
    if o.get("store") == Some(&Value::Bool(true))
        || o.get("background") == Some(&Value::Bool(true))
        || o.get("previous_interaction_id")
            .is_some_and(Value::is_string)
        || o.get("continuation_token").is_some_and(Value::is_string)
    {
        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
    }
    match o.get("store") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => return Err(CodecError::invalid()),
    }
    match o.get("background") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => return Err(CodecError::invalid()),
    }
    if o.get("previous_interaction_id")
        .is_some_and(|v| !v.is_null())
        || o.get("continuation_token").is_some_and(|v| !v.is_null())
    {
        return Err(CodecError::invalid());
    }
    if let Some(safety) = o.get("safety_settings").filter(|v| !v.is_null()) {
        let list = safety.as_array().ok_or(CodecError::invalid())?;
        if !list.is_empty() {
            return Err(CodecError::Unsupported(CarrierReason::Safety));
        }
    }

    let mut ignored = BTreeSet::new();
    keep(&mut value, TOP_FIELDS, &mut ignored);
    let o = value.as_object().ok_or(CodecError::invalid())?.clone();

    let model = o
        .get("model")
        .and_then(Value::as_str)
        .ok_or(CodecError::invalid())
        .and_then(label)?;

    let stream = match o.get("stream") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(CodecError::invalid()),
    };

    let service_policy = match o.get("service_tier") {
        None | Some(Value::Null) => None,
        Some(Value::String(tier)) => Some(match tier.as_str() {
            "standard" => ServicePolicy::StandardProcessing,
            "flex" => ServicePolicy::FlexibleProcessing,
            "priority" => ServicePolicy::PriorityProcessing,
            "deferred" => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
            _ => return Err(CodecError::invalid()),
        }),
        _ => return Err(CodecError::invalid()),
    };

    let labels = match o.get("labels") {
        None | Some(Value::Null) => Presence::Absent,
        Some(Value::Object(map)) => {
            if map.len() > 16 {
                return Err(CodecError::Limit);
            }
            let mut converted = BTreeMap::new();
            for (k, v) in map {
                validate_cloud_label_key(k)?;
                let v = v.as_str().ok_or(CodecError::invalid())?;
                validate_cloud_label_value(v)?;
                converted.insert(k.clone(), v.to_owned());
            }
            Presence::Value(converted)
        }
        _ => return Err(CodecError::invalid()),
    };

    let mut settings = GenerationSettings::default();
    if let Some(system) = o.get("system_instruction").filter(|v| !v.is_null()) {
        let s = system.as_str().ok_or(CodecError::invalid())?;
        settings.instructions =
            Some(text_allowing_empty(s, "Interactions system_instruction")?.into());
    }

    if let Some(tools) = o.get("tools").filter(|v| !v.is_null()) {
        settings.tools = Some(decode_tools(tools, &mut ignored)?);
    }

    if let Some(config) = o.get("generation_config").filter(|v| !v.is_null()) {
        decode_generation_config(config, &mut settings, &mut ignored)?;
    }

    if let Some(modalities) = o.get("response_modalities").filter(|v| !v.is_null()) {
        let list = modalities.as_array().ok_or(CodecError::invalid())?;
        if list.is_empty() {
            return Err(CodecError::invalid());
        }
        for entry in list {
            let s = entry.as_str().ok_or(CodecError::invalid())?;
            if s.eq_ignore_ascii_case("text") {
                continue;
            }
            if matches!(
                s.to_ascii_lowercase().as_str(),
                "image" | "audio" | "video" | "document"
            ) {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            return Err(CodecError::invalid());
        }
    }

    let deprecated_mime = match o.get("response_mime_type") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => return Err(CodecError::invalid()),
    };
    if let Some(constraint) =
        decode_response_format(o.get("response_format"), deprecated_mime, &mut ignored)?
    {
        settings.text.presence = Some(());
        settings.text.format = Some(constraint);
    }

    let input = o.get("input").ok_or(CodecError::invalid())?;
    let mut intake = Intake::new(LocalScope::ROOT);
    decode_input(&mut intake, input, &mut ignored)?;

    let semantic = GenerationRequest::from_resources(intake.items, settings, intake.resources)?;
    let mut fidelity = FidelityRecords::default();
    fidelity.bind_replay_origin(&crate::replay_envelope::CLIENT_ORIGIN)?;
    let mut request = Request::from_generation(
        DecodedRequest {
            evidence: EvidenceDelta::default(),
            semantic,
            fidelity,
        },
        &model,
    )?;
    request.source = Some(ClientProtocol::Interactions);
    request.service_policy = service_policy;
    request.context.metadata = labels;
    request.delivery.stream = Some(stream);
    request.ignored_fields = ignored.into_iter().collect();
    request.context.validate()?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_all_four_input_shapes_and_controls() {
        let simple = decode_client_request(
            br#"{"model":"gemini-4-carbon","input":"hello","system_instruction":"Be brief."}"#,
        )
        .unwrap();
        assert_eq!(simple.source, Some(ClientProtocol::Interactions));
        assert!(!simple.delivery.streaming());
        assert_eq!(simple.task.semantic.items().len(), 1);
        assert_eq!(
            simple
                .task
                .semantic
                .settings()
                .instructions
                .as_ref()
                .and_then(RootInstructions::plain_text)
                .map(Text::as_str),
            Some("Be brief.")
        );

        let single_content =
            decode_client_request(br#"{"model":"m","input":{"type":"text","text":"single"}}"#)
                .unwrap();
        assert_eq!(single_content.task.semantic.items().len(), 1);

        let content_array = decode_client_request(
            br#"{"model":"m","input":[{"type":"text","text":"look"},{"type":"image","uri":"https://example.invalid/a.png","resolution":"low"}]}"#,
        )
        .unwrap();
        let Item::Message(m) = &content_array.task.semantic.items()[0].1 else {
            panic!("message")
        };
        assert_eq!(m.parts.len(), 2);

        let steps = decode_client_request(
            &serde_json::to_vec(&json!({
                "model": "m",
                "store": false,
                "previous_interaction_id": null,
                "service_tier": "priority",
                "labels": {"env": "prod_1"},
                "tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}],
                "generation_config": {
                    "max_output_tokens": 128,
                    "thinking_level": "medium",
                    "thinking_summaries": "auto",
                    "tool_choice": "validated"
                },
                "response_format": {
                    "type": "text",
                    "mime_type": "application/json",
                    "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
                },
                "input": [
                    {"type": "user_input", "content": [{"type": "text", "text": "go"}]},
                    {"type": "thought", "summary": [{"type": "text", "text": "plan"}], "signature": "mc1.o.p"},
                    {"type": "function_call", "id": "c1", "name": "lookup", "arguments": {"n": 1}},
                    {"type": "function_result", "call_id": "c1", "name": "lookup", "result": {"v": 2}, "is_error": false}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(steps.task.semantic.items().len(), 4);
        assert_eq!(
            steps.service_policy,
            Some(ServicePolicy::PriorityProcessing)
        );
        assert_eq!(
            steps.task.semantic.settings().effort,
            Some(EffortControl {
                scope: EffortScope::Reasoning,
                level: EffortLevel::Medium
            })
        );
        assert!(matches!(
            steps.task.semantic.tools()[0],
            ToolDefinition::Function(ref f) if f.strict == FunctionStrictness::Explicit(true)
        ));
        assert!(matches!(
            steps.task.semantic.items()[2].1,
            Item::ToolCall(ref c) if matches!(c.arguments, ToolArguments::Raw(_))
        ));
    }

    #[test]
    fn rejects_stateful_hosted_tools_and_duplicate_keys() {
        assert!(is_stateful_request(br#"{"model":"m","input":"hi","store":true}"#).unwrap());
        assert!(
            is_stateful_request(br#"{"model":"m","input":"hi","previous_interaction_id":"i1"}"#)
                .unwrap()
        );
        assert!(is_stateful_request(br#"{"model":"m","input":"hi","background":true}"#).unwrap());
        assert!(
            is_stateful_request(br#"{"model":"m","input":"hi","continuation_token":"t"}"#).unwrap()
        );
        assert!(!is_stateful_request(br#"{"model":"m","input":"hi","store":false}"#).unwrap());

        for payload in [
            &br#"{"model":"m","input":"hi","tools":[{"type":"google_search"}]}"#[..],
            &br#"{"model":"m","input":"hi","agent":"deep-research-pro-preview-12-2025"}"#[..],
            &br#"{"model":"m","input":"hi","service_tier":"deferred"}"#[..],
            &br#"{"model":"m","input":"hi","response_modalities":["IMAGE"]}"#[..],
            &br#"{"model":"m","input":"hi","generation_config":{"image_config":{"aspect_ratio":"16:9"}}}"#[..],
            &br#"{"model":"m","model":"m","input":"hi"}"#[..],
            &br#"{"model":"m","input":[{"type":"thought","signature":""}]}"#[..],
            &br#"{"model":"m","input":[{"type":"function_call","id":"c1","name":"f","arguments":{},"signature":"sig"}]}"#[..],
        ] {
            assert!(
                decode_client_request(payload).is_err(),
                "{}",
                String::from_utf8_lossy(payload)
            );
        }
    }
}
