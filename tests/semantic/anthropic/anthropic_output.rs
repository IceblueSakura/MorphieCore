//! Messages structured output: one IR owner with a native and an OpenAI carrier.

use morphiecore::{
    protocol::{
        GenerationRequestEnvelope as Request,
        anthropic::messages::client::decode_client_request,
        openai::{Dialect, GenerationApi, GenerationCodec, TargetContract},
    },
    semantic::{context::ConversationContext, task::generation::*},
};
use morphiecore_test_harness::go_haiku;
use serde_json::{Value, json};

fn schema() -> Value {
    json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false})
}
fn grouped(mut request: Request) -> Request {
    // The Go binding needs a session grouping.
    request.conversation = Some(ConversationContext::conversation("synthetic").unwrap());
    request
}
fn messages(config: Value) -> Result<Request, morphiecore::protocol::CodecError> {
    let raw = json!({"model":"m","max_tokens":8,"output_config":config,
            "messages":[{"role":"user","content":"go"}]});
    decode_client_request(raw.to_string().as_bytes()).map(grouped)
}
fn chat(format: Value) -> Request {
    let raw = json!({"model":"m","response_format":format,
            "messages":[{"role":"user","content":"go"}]});
    grouped(
        GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None)
            .decode_client_request(raw.to_string().as_bytes())
            .unwrap(),
    )
}

#[test]
fn messages_format_is_an_unnamed_strict_schema_with_native_and_openai_carriers() {
    let format = json!({"type":"json_schema","schema":schema()});
    let source = messages(json!({"format":format})).unwrap();
    let OutputConstraint::JsonSchema {
        name,
        description,
        schema: decoded,
        strict,
    } = source.task.semantic.output()
    else {
        panic!("structured output")
    };
    assert_eq!((name, description, strict), (&None, &None, &Some(true)));
    assert_eq!(decoded.root().to_string(), schema().to_string());
    let endpoint = go_haiku().endpoint();
    let (wire, rules) = endpoint.encode_request_with_rules(&source).unwrap();
    assert_eq!(wire["output_config"], json!({"format":format}));
    assert!(rules.is_empty());
    let (wire, rules) = GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None)
        .encode_request_with_rules(&source, "synthetic", &TargetContract::full())
        .unwrap();
    assert_eq!(
        wire["response_format"],
        json!({"type":"json_schema","json_schema":{"name":"response","schema":schema(),"strict":true}})
    );
    assert!(!rules.contains(&"openai.default-schema-name.v1"));

    let responses = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let raw = json!({"model":"m","input":"go","max_output_tokens":8,
            "text":{"verbosity":"low","format":{"type":"json_schema","name":"answer","schema":schema(),"strict":true}},
            "reasoning":{"effort":"none"},
            "tools":[{"type":"function","name":"lookup","parameters":{"type":"object"},"strict":false}]});
    let source = grouped(
        responses
            .decode_client_request(raw.to_string().as_bytes())
            .unwrap(),
    );
    let saved = source.clone();
    assert_eq!(
        source.task.semantic.text_options().verbosity,
        Some(Verbosity::Low)
    );
    let (wire, rules) = endpoint.encode_request_with_rules(&source).unwrap();
    assert!(wire.get("text").is_none() && wire.get("verbosity").is_none());
    assert_eq!(wire["max_tokens"], 8);
    assert_eq!(wire["thinking"], json!({"type":"disabled"}));
    assert_eq!(
        wire["tools"],
        json!([{"name":"lookup","input_schema":{"type":"object"},"strict":false}])
    );
    assert_eq!(wire["output_config"], json!({"format":format}));
    assert!(rules.contains(&"generation.omit-verbosity.v1"));
    use morphiecore::{
        protocol::conversion::generation::Effect,
        protocol::{anthropic, native::ReplayTarget},
    };
    let caps = anthropic::messages::TargetContract::new(
        anthropic::messages::Profile::AdaptiveTextTools,
        anthropic::messages::Dialect::Standard,
    );
    assert!(
        !caps
            .dispositions
            .native(morphiecore::semantic::task::generation::Feature::Verbosity)
    );
    assert!(
        (source.task.semantic)
            .features()
            .contains_key(&morphiecore::semantic::task::generation::Feature::Verbosity)
    );
    caps.dispositions.check(&source.task.semantic).unwrap();
    let target = ReplayTarget::new("synthetic", "synthetic").unwrap();
    let projected = caps.encode_request(&source, &target).unwrap();
    assert_eq!(projected.evidence.len(), 2);
    for expected in [
        Effect::new(
            "messages.omit-schema-name.v1",
            morphiecore::protocol::conversion::generation::Field::SchemaName,
            morphiecore::protocol::conversion::generation::ConversionBoundary::RequestProject,
            morphiecore::protocol::conversion::generation::Change::Omit,
        ),
        Effect::new(
            "generation.omit-verbosity.v1",
            morphiecore::protocol::conversion::generation::Field::Verbosity,
            morphiecore::protocol::conversion::generation::ConversionBoundary::RequestProject,
            morphiecore::protocol::conversion::generation::Change::Omit,
        ),
    ] {
        assert!(projected.evidence.iter().any(|effect| effect == &expected));
    }
    let receipt = projected
        .evidence
        .iter()
        .find(|effect| effect.rule() == "generation.omit-verbosity.v1")
        .unwrap();
    assert_eq!(receipt.rule(), "generation.omit-verbosity.v1");
    assert_eq!(receipt.field(), "generation.text.verbosity");
    assert_eq!(
        (receipt.boundary().as_str(), receipt.change().as_str()),
        ("request.project", "omit")
    );
    let mut constrained = caps;
    constrained.dispositions.set_native(
        morphiecore::semantic::task::generation::Feature::StructuredOutput,
        false,
    );
    assert!(constrained.encode_request(&source, &target).is_err());
    assert_eq!(source, saved);
    assert_eq!(
        responses
            .encode_request(&source, "m", &TargetContract::full())
            .unwrap()["text"],
        raw["text"]
    );
    let mut invalid = raw;
    invalid["text"]["verbosity"] = json!("loud");
    assert!(
        responses
            .decode_client_request(invalid.to_string().as_bytes())
            .is_err()
    );
}

#[test]
fn direct_messages_schema_name_loss_depends_on_source_presence() {
    use morphiecore::protocol::{anthropic::messages::Profile, native::ReplayTarget};
    let target = ReplayTarget::new("synthetic", "synthetic").unwrap();
    let format = json!({"type":"json_schema","schema":schema()});
    let named = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None)
        .decode_client_request(json!({"model":"m","input":"go","max_output_tokens":8,
            "text":{"format":{"type":"json_schema","name":"answer","schema":schema(),"strict":true}}})
            .to_string().as_bytes()).unwrap();
    for (input, omissions) in [(messages(json!({"format":format})).unwrap(), 0), (named, 1)] {
        let before = input.clone();
        let encoded = Profile::AdaptiveTextTools
            .encode_generation_request(&input.task.semantic, &input.task.fidelity, &target)
            .unwrap();
        assert_eq!(encoded.value["output_config"], json!({"format": format}));
        assert_eq!(
            encoded
                .evidence
                .iter()
                .filter(|effect| effect.rule() == "messages.omit-schema-name.v1")
                .count(),
            omissions
        );
        assert_eq!(input, before);
    }
}

#[test]
fn unknown_and_natively_unrepresentable_formats_fail() {
    assert!(messages(json!({"format":{"type":"json_object"}})).is_err());
    assert!(messages(json!({"format":{"type":"json_schema","schema":true}})).is_err());
    let endpoint = go_haiku().endpoint();
    // Messages has no JSON-object mode and no model-visible schema description.
    for format in [
        json!({"type":"json_object"}),
        json!({"type":"json_schema","json_schema":{"name":"answer","description":"pick","schema":schema()}}),
    ] {
        assert!(endpoint.encode_request_with_rules(&chat(format)).is_err());
    }
    let named =
        chat(json!({"type":"json_schema","json_schema":{"name":"answer","schema":schema()}}));
    let (wire, rules) = endpoint.encode_request_with_rules(&named).unwrap();
    assert_eq!(
        wire["output_config"],
        json!({"format":{"type":"json_schema","schema":schema()}})
    );
    assert_eq!(rules, ["messages.omit-schema-name.v1"]);
}
