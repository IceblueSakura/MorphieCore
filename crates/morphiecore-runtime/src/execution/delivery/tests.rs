//! Delivery snapshots, coalescing barriers and bounded wire output.
use super::*;
use crate::{
    protocol::openai::{Dialect, GenerationApi, GenerationCodec, TargetContract},
    semantic::value::Presence,
};
use bytes::Bytes;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn coalesce_events(
    delivery: &mut ResponseDelivery,
    attempt: &Attempt,
    events: &[StreamEvent],
    now: Instant,
) -> Result<Vec<Bytes>, AttemptError> {
    let mut frames = vec![];
    for batch in delivery.queue_events(attempt, events, now)? {
        frames.extend(
            delivery
                .encode_prepared(batch)
                .map(|batch| batch.into_bytes())?,
        );
    }
    Ok(frames)
}

#[test]
fn native_tool_argument_strings_match_stream_terminal_and_retained_history() {
    native_tool_argument_views(
        GenerationApi::Responses,
        " \n\t{\"serial\":9007199254740993, \"n\":1e0}\n",
        false,
    );
}

#[test]
fn fragmented_tool_arguments_complete_with_obfuscation() {
    let source = crate::topology::catalog::messages_bindings()[0].endpoint();
    let arguments = format!(
        " {{\"content\":\"{}\", \"version\":1e0}}\n",
        "abcd".repeat(6000)
    );
    let fragments: Vec<_> = arguments
        .as_bytes()
        .chunks(4)
        .map(|bytes| std::str::from_utf8(bytes).unwrap())
        .collect();
    let opening = [
        json!({"type":"message_start","message":{"id":"r","type":"message","role":"assistant",
            "model":source.upstream_model,"content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":1,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":"fixture_call","name":"write","input":{}}}),
    ];
    let closing = [
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},
            "usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    let limits = SseLimits::default();
    for (api, coalesced) in [
        (GenerationApi::Responses, false),
        (GenerationApi::Chat, false),
        (GenerationApi::Responses, true),
    ] {
        let mut attempt = Attempt::new(source.adapter().unwrap(), limits.max_wire_bytes, limits);
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(
                GenerationCodec::new(api, Dialect::Standard, None),
                TargetContract::full(),
            ),
            "public",
            limits,
            StreamOptions::default(),
            Obfuscation::Seeded([7; 32]),
            true,
        )
        .with_coalescing(coalesced.then_some(DeltaCoalescing {
            max_delay_ms: 50,
            max_pending_bytes: 16 << 10,
        }));
        let now = Instant::now();
        let mut output = vec![];
        for frame in opening
            .iter()
            .cloned()
            .chain(fragments.iter().map(|fragment| {
                json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":fragment}})
            }))
            .chain(closing.iter().cloned())
        {
            let (_, events) = attempt
                .push(
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                    .as_bytes(),
                )
                .unwrap();
            output.extend(coalesce_events(&mut delivery, &attempt, &events, now).unwrap());
        }
        output.extend(delivery.flush_pending().unwrap());
        attempt.finish().unwrap();
        output.extend(delivery.finish_stream(&attempt).unwrap());
        let events: Vec<Value> = output
            .iter()
            .flat_map(|frame| std::str::from_utf8(frame).unwrap().lines())
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|data| *data != "[DONE]")
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        let deltas: Vec<_> = events
            .iter()
            .filter_map(|event| match api {
                GenerationApi::Responses
                    if event["type"] == "response.function_call_arguments.delta" =>
                {
                    event["delta"].as_str()
                }
                GenerationApi::Chat => event
                    .pointer("/choices/0/delta/tool_calls/0/function/arguments")
                    .and_then(Value::as_str)
                    .filter(|fragment| !fragment.is_empty()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas.concat(), arguments);
        assert_eq!(deltas[0], fragments[0]);
        if coalesced {
            assert!(deltas.len() < fragments.len() / 10);
        } else {
            let padding: usize = events
                .iter()
                .filter_map(|event| event["obfuscation"].as_str())
                .map(str::len)
                .sum();
            assert!(padding > 4 << 20, "exercise the former outbound abort");
        }
        match api {
            GenerationApi::Responses => {
                let terminal = events.last().unwrap();
                assert_eq!(terminal["type"], "response.completed");
                let call = &terminal["response"]["output"][0];
                assert_eq!(call["arguments"], arguments);
                assert_eq!(call["call_id"], "fixture_call");
                for event in events
                    .iter()
                    .filter(|event| event["type"] == "response.function_call_arguments.delta")
                {
                    assert_eq!(event["item_id"], call["id"]);
                }
            }
            GenerationApi::Chat => {
                assert!(
                    events
                        .iter()
                        .any(|event| event["choices"][0]["finish_reason"] == "tool_calls")
                );
                assert_eq!(output.last().unwrap().as_ref(), b"data: [DONE]\n\n");
            }
        }
    }
}

#[test]
fn incomplete_native_tool_arguments_keep_prefixes_in_json_stream_and_history() {
    for api in [GenerationApi::Chat, GenerationApi::Responses] {
        for arguments in [
            " \n\t{\"serial\":9007199254740993, \"n\":1e",
            r#"{"key":"unfinished\u0"#,
        ] {
            native_tool_argument_views(api, arguments, true);
        }
    }
}

#[test]
fn generated_item_namespace_is_shared_without_reusing_a_stale_response_id() {
    use crate::semantic::task::generation::ItemId;
    let delivery = ResponseDelivery::new(
        ClientAdapter::openai(
            GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
            TargetContract::full(),
        ),
        "public",
        Default::default(),
        Default::default(),
        Obfuscation::Disabled,
        true,
    );
    let envelope = delivery.envelope;
    let opening = "cabc2a093bf65f5a80a86b4e4be479f4307b17401e55d5fb25536f7c1a4b8917";
    let late = "5caa7fd273bdc9a112e46592e6947454c2c2551c33df3a8b3e1c6690a6279549";
    assert_eq!(
        envelope.item_id("opening", ItemId::new(1), "msg"),
        format!("msg_1_{opening}")
    );
    assert_eq!(
        envelope.item_id("opening", ItemId::new(2), "item"),
        format!("item_2_{opening}")
    );
    assert_eq!(
        envelope.item_id("late", ItemId::new(1), "msg"),
        format!("msg_1_{late}")
    );
}

#[test]
fn completed_reasoning_is_not_rehashed_for_unrelated_text_batches() {
    use crate::{
        protocol::fidelity::REASONING_FINGERPRINT_BYTES,
        semantic::task::generation::{Item, ReasoningContent},
    };
    let endpoint = crate::topology::catalog::messages_bindings()[0].endpoint();
    let thinking = "r".repeat(32 << 10);
    for stream in [false, true] {
        let mut attempt = Attempt::new(endpoint.adapter().unwrap(), 1 << 20, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(
                GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
                TargetContract::full(),
            ),
            "public",
            Default::default(),
            Default::default(),
            Obfuscation::Disabled,
            stream,
        );
        let push = |frame: Value, attempt: &mut Attempt, delivery: &mut ResponseDelivery| {
            let (_, events) = attempt
                .push(
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                    .as_bytes(),
                )
                .unwrap();
            if stream {
                delivery.encode_events(attempt, &events).unwrap();
            } else {
                delivery.observe_events(attempt, &events).unwrap();
            }
        };
        for frame in [
            json!({"type":"message_start","message":{"id":"r","type":"message","role":"assistant",
                "model":endpoint.upstream_model,"content":[],"stop_reason":null,"stop_sequence":null,
                "usage":{"input_tokens":1,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,
                "content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"thinking_delta","thinking":thinking}}),
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"signature_delta","signature":"synthetic-signature"}}),
            json!({"type":"content_block_stop","index":0}),
        ] {
            push(frame, &mut attempt, &mut delivery);
        }
        let fingerprinted = REASONING_FINGERPRINT_BYTES.get();
        assert!(fingerprinted >= thinking.len());
        for index in [1, 2] {
            push(
                json!({"type":"content_block_start","index":index,
                    "content_block":{"type":"text","text":""}}),
                &mut attempt,
                &mut delivery,
            );
            for _ in 0..32 {
                push(
                    json!({"type":"content_block_delta","index":index,
                        "delta":{"type":"text_delta","text":"x"}}),
                    &mut attempt,
                    &mut delivery,
                );
            }
            push(
                json!({"type":"content_block_stop","index":index}),
                &mut attempt,
                &mut delivery,
            );
        }
        assert_eq!(
            REASONING_FINGERPRINT_BYTES.get(),
            fingerprinted,
            "unrelated text must not rebuild reasoning replay dependencies (stream={stream})"
        );
        for frame in [
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},
                "usage":{"output_tokens":64}}),
            json!({"type":"message_stop"}),
        ] {
            push(frame, &mut attempt, &mut delivery);
        }
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        if stream {
            delivery.finish_stream(&attempt).unwrap();
        } else {
            delivery.encode_json(&attempt).unwrap();
        }
        let (retained, _) = delivery.snapshot(&attempt).unwrap();
        let (owner, Item::Reasoning(reasoning)) = &retained.semantic.items()[0] else {
            panic!("retained reasoning");
        };
        let ReasoningContent::Summary(summary) = &reasoning.parts[0].1 else {
            panic!("retained summary");
        };
        assert_eq!(summary.as_str(), thinking);
        let origin = retained.fidelity.replay_origin(*owner);
        assert!(retained.fidelity.replay_matches(*owner, reasoning, origin));
        let mut edited = reasoning.clone();
        edited.parts.clear();
        assert!(!retained.fidelity.replay_matches(*owner, &edited, origin));
        assert_eq!(attempt.response().unwrap(), &source);
    }
}

#[test]
fn late_chat_reasoning_identity_keeps_published_and_retained_aliases() {
    let endpoint = crate::topology::catalog::api_key_bindings()
        .iter()
        .find(|binding| binding.endpoint_prefix == "openrouter-step-5")
        .unwrap()
        .endpoint(crate::topology::GenerationProtocol::OpenAiChat)
        .unwrap();
    let mut attempt = Attempt::new(endpoint.adapter().unwrap(), 65536, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let mut delivery = ResponseDelivery::new(
        ClientAdapter::openai(
            GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None),
            TargetContract::full(),
        ),
        "public",
        Default::default(),
        StreamOptions {
            include_obfuscation: Some(false),
            ..Default::default()
        },
        Obfuscation::Disabled,
        true,
    );
    delivery.envelope.generated_id = Some("public-response".into());
    let mut output = vec![];
    for (delta, finish) in [
        (
            json!({"role":"assistant","reasoning_details":[{"type":"reasoning.summary","summary":"A","format":"openai-responses-v1","index":0}]}),
            Value::Null,
        ),
        (
            json!({"reasoning_details":[{"type":"reasoning.encrypted","data":"private-token","format":"openai-responses-v1","index":1,"id":"rs_actual"}]}),
            Value::Null,
        ),
        (json!({"content":"answer"}), json!("stop")),
    ] {
        let chunk = json!({"id":"r","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        let (_, events) = attempt
            .push(format!("data: {chunk}\n\n").as_bytes())
            .unwrap();
        output.extend(
            delivery
                .encode_events(&attempt, &events)
                .unwrap()
                .into_bytes()
                .concat(),
        );
    }
    let (_, events) = attempt.push(b"data: [DONE]\n\n").unwrap();
    output.extend(
        delivery
            .encode_events(&attempt, &events)
            .unwrap()
            .into_bytes()
            .concat(),
    );
    attempt.finish().unwrap();
    output.extend(
        delivery
            .finish_stream(&attempt)
            .unwrap()
            .into_bytes()
            .concat(),
    );
    let wire: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let added = wire
        .iter()
        .find(|frame| {
            frame["type"] == "response.output_item.added" && frame["item"]["type"] == "reasoning"
        })
        .unwrap();
    let id = added["item"]["id"].as_str().unwrap();
    assert_ne!(id, "rs_actual");
    for frame in &wire {
        if frame["output_index"] == 0 {
            if let Some(item_id) = frame.get("item_id") {
                assert_eq!(item_id, id);
            }
            if let Some(item) = frame.get("item") {
                assert_eq!(item["id"], id);
            }
        }
    }
    let terminal = wire
        .iter()
        .find(|frame| frame["type"] == "response.completed")
        .unwrap();
    assert_eq!(terminal["response"]["output"][0]["id"], id);
    let (retained, body) = delivery.snapshot(&attempt).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["output"][0]["id"], id);
    assert_eq!(
        retained
            .fidelity
            .response_item_id(retained.semantic.items()[0].0),
        Some(id)
    );
    assert_eq!(
        attempt
            .fidelity()
            .unwrap()
            .response_item_id(retained.semantic.items()[0].0),
        Some("rs_actual")
    );
}

fn native_tool_argument_views(api: GenerationApi, arguments: &str, incomplete: bool) {
    use crate::semantic::task::generation::{
        IncompleteReason, Item, ItemLifecycle, Outcome, ToolArguments,
    };
    let endpoint = crate::topology::catalog::messages_bindings()[0].endpoint();
    let frames = [
        json!({"type":"message_start","message":{"id":"r","type":"message","role":"assistant",
            "model":endpoint.upstream_model,"content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":1,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":"c","name":"lookup","input":{}}}),
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"input_json_delta","partial_json":arguments}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":if incomplete {"max_tokens"} else {"tool_use"},"stop_sequence":null},
            "usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    let mut delivered_ids = vec![];
    for stream in [false, true] {
        let mut attempt = Attempt::new(endpoint.adapter().unwrap(), 65536, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(
                GenerationCodec::new(api, Dialect::Standard, None),
                TargetContract::full(),
            ),
            "public",
            Default::default(),
            StreamOptions {
                include_obfuscation: Some(false),
                ..Default::default()
            },
            Obfuscation::Disabled,
            stream,
        );
        delivery.envelope.generated_id = Some(format!("response-{stream}"));
        let mut output = vec![];
        for frame in &frames {
            let (_, events) = attempt
                .push(
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                    .as_bytes(),
                )
                .unwrap();
            if stream {
                output.extend(
                    delivery
                        .encode_events(&attempt, &events)
                        .unwrap_or_else(|error| panic!("{api:?}: {events:?}: {error:?}"))
                        .into_bytes()
                        .concat(),
                );
            } else {
                delivery.observe_events(&attempt, &events).unwrap();
            }
        }
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        let Item::ToolCall(source_call) = &source.semantic.items()[0].1 else {
            panic!("source tool call")
        };
        if incomplete {
            assert_eq!(
                source_call.arguments,
                ToolArguments::StructuredPartial(arguments.into())
            );
            assert_eq!(source_call.status, ItemLifecycle::Incomplete);
            assert_eq!(source.semantic.outcome(), Outcome::Incomplete);
            assert_eq!(
                source.semantic.details().incomplete,
                Some(IncompleteReason::MaxOutputTokens)
            );
            assert!(
                crate::protocol::anthropic::messages::client::encode_client_response(
                    &source, "public"
                )
                .is_err()
            );
        } else {
            assert!(matches!(
                source_call.arguments,
                ToolArguments::Structured(_)
            ));
        }
        let delivered: Value = if stream {
            assert!(!String::from_utf8_lossy(&output).contains("response.incomplete"));
            assert!(!String::from_utf8_lossy(&output).contains("[DONE]"));
            output.extend(
                delivery
                    .finish_stream(&attempt)
                    .unwrap()
                    .into_bytes()
                    .concat(),
            );
            let text = String::from_utf8(output).unwrap();
            let emitted: Vec<Value> = text
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter(|line| *line != "[DONE]")
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect();
            match api {
                GenerationApi::Responses => {
                    let terminal = emitted.last().unwrap();
                    assert_eq!(terminal["response"]["output"][0]["arguments"], arguments);
                    if incomplete {
                        assert_eq!(terminal["type"], "response.incomplete");
                        assert_eq!(terminal["response"]["status"], "incomplete");
                        assert_eq!(
                            terminal["response"]["incomplete_details"]["reason"],
                            "max_output_tokens"
                        );
                        assert_eq!(terminal["response"]["output"][0]["status"], "incomplete");
                    }
                    let deltas: String = emitted
                        .iter()
                        .filter(|event| event["type"] == "response.function_call_arguments.delta")
                        .map(|event| event["delta"].as_str().unwrap())
                        .collect();
                    assert_eq!(deltas, arguments);
                    terminal["response"].clone()
                }
                GenerationApi::Chat => {
                    let deltas: String = emitted
                        .iter()
                        .filter_map(|event| {
                            event
                                .pointer("/choices/0/delta/tool_calls/0/function/arguments")
                                .and_then(Value::as_str)
                        })
                        .collect();
                    assert_eq!(deltas, arguments);
                    assert!(emitted.iter().any(|event| {
                        event.pointer("/choices/0/finish_reason")
                            == Some(&json!(if incomplete { "length" } else { "tool_calls" }))
                    }));
                    assert!(text.ends_with("data: [DONE]\n\n"));
                    // Chat chunks do not carry a full response envelope.
                    Value::Null
                }
            }
        } else {
            serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap()
        };
        let (retained, bytes) = delivery.snapshot(&attempt).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        let wire_arguments = match api {
            GenerationApi::Responses => {
                assert_eq!(saved["output"], delivered["output"]);
                let id = saved["output"][0]["id"].as_str().unwrap();
                assert_eq!(
                    retained
                        .fidelity
                        .response_item_id(retained.semantic.items()[0].0),
                    Some(id)
                );
                delivered_ids.push(id.to_owned());
                &saved["output"][0]["arguments"]
            }
            GenerationApi::Chat => {
                if !stream {
                    assert_eq!(saved["choices"], delivered["choices"]);
                }
                if incomplete {
                    assert_eq!(saved["choices"][0]["finish_reason"], "length");
                }
                &saved["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
            }
        };
        let call = retained
            .semantic
            .items()
            .iter()
            .find_map(|(_, item)| match item {
                Item::ToolCall(call) => Some(call),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            call.arguments.as_raw().unwrap(),
            wire_arguments.as_str().unwrap()
        );
        if incomplete {
            assert_eq!(wire_arguments, arguments);
            assert_eq!(call.status, ItemLifecycle::Incomplete);
            assert_eq!(call.call_id, source_call.call_id);
            assert_eq!(call.name, source_call.name);
            assert_eq!(retained.semantic.outcome(), Outcome::Incomplete);
        }
        assert_eq!(attempt.response().unwrap(), &source);
    }
    if api == GenerationApi::Responses {
        assert_ne!(delivered_ids[0], delivered_ids[1]);
    }
}

#[test]
fn finalized_json_still_needs_handoff_and_cannot_resume_after_rejection() {
    let adapter = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let mut attempt = Attempt::new(adapter.clone(), 4096, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let bytes = morphiecore_test_support::responses_profile::response_stream(
        json!({"id":"r","object":"response","created_at":1,"model":"m","status":"completed","output":[]}),
    );
    let mut remaining = bytes.as_bytes();
    while !remaining.is_empty() {
        let (used, _) = attempt.push(remaining).unwrap();
        remaining = &remaining[used..];
    }
    attempt.finish().unwrap();
    for reject in [false, true] {
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(adapter.clone(), TargetContract::full()),
            "public",
            Default::default(),
            StreamOptions::default(),
            Obfuscation::Disabled,
            false,
        );
        let body = delivery.encode_json(&attempt).unwrap();
        assert_eq!(
            delivery.lifecycle().state(),
            crate::execution::DeliveryState::Uncommitted
        );
        assert_eq!(delivery.snapshot(&attempt).unwrap().1, body);
        assert!(matches!(
            delivery.complete(&attempt),
            Err(AttemptError::Delivery(
                crate::execution::attempt::DeliveryReason::DeliveryNotComplete
            ))
        ));
        if reject {
            assert!(matches!(
                delivery.encode_json(&attempt),
                Err(AttemptError::Protocol(
                    crate::execution::attempt::ProtocolReason::DeliveryClosed
                ))
            ));
            assert!(matches!(
                delivery.commit(),
                Err(AttemptError::Delivery(
                    crate::execution::attempt::DeliveryReason::NoDeliverableOutput
                ))
            ));
            assert!(matches!(
                delivery.complete(&attempt),
                Err(AttemptError::Delivery(
                    crate::execution::attempt::DeliveryReason::DeliveryNotComplete
                ))
            ));
        } else {
            delivery.commit().unwrap();
            delivery.complete(&attempt).unwrap();
            assert_eq!(
                delivery.lifecycle().state(),
                crate::execution::DeliveryState::Terminal
            );
        }
    }
}

#[test]
fn messages_end_turn_derivation_uses_original_request_without_mutating_reports() {
    use crate::semantic::task::generation::{
        CompletionCause, InteractionProgress, Item, TerminalDetails,
    };
    let binding = crate::topology::catalog::api_key_bindings()
        .iter()
        .find(|b| b.endpoint_prefix == "xiaomi-ultraspeed")
        .unwrap();
    for api in [GenerationApi::Chat, GenerationApi::Responses] {
        let codec = GenerationCodec::new(api, Dialect::Standard, None);
        let endpoint = binding
            .endpoint(if api == GenerationApi::Chat {
                crate::topology::GenerationProtocol::OpenAiChat
            } else {
                crate::topology::GenerationProtocol::OpenAiResponses
            })
            .unwrap();
        let wire = if api == GenerationApi::Chat {
            json!({"id":"r","object":"chat.completion","created":1,"model":"m","choices":[
                {"index":0,"message":{"role":"assistant","content":"answer"},"finish_reason":"stop","logprobs":null}
            ],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2,
                "prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}}})
        } else {
            json!({"id":"r","object":"response","created_at":1,"model":"m","status":"completed","metadata":null,
                "output":[{"id":"msg","type":"message","role":"assistant","status":"completed",
                    "content":[{"type":"output_text","text":"answer","annotations":[],"logprobs":[]}]}],
                "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2,
                    "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}}})
        };
        let mut attempt = Attempt::new(codec, 65536, Default::default());
        let (media, bytes) = if api == GenerationApi::Chat {
            ("application/json", wire.to_string())
        } else {
            (
                "text/event-stream",
                morphiecore_test_support::responses_profile::response_stream(wire),
            )
        };
        attempt.begin(200, media).unwrap();
        let mut remaining = bytes.as_bytes();
        while !remaining.is_empty() {
            let (used, _) = attempt.push(remaining).unwrap();
            remaining = &remaining[used..];
        }
        assert!(attempt.response().is_err());
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        assert_eq!(source.semantic.progress(), InteractionProgress::Unreported);
        assert_eq!(
            source.semantic.details().completion,
            (api == GenerationApi::Chat).then_some(CompletionCause::NaturalOrStopSequence)
        );
        for (bound, original_stops, effective_stops) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut original=GenerationCodec::new(GenerationApi::Chat,Dialect::Standard,None)
                .decode_client_request(br#"{"model":"m","messages":[{"role":"user","content":"go"}],"max_completion_tokens":32}"#).unwrap();
            let mut settings = original.task.semantic.settings().clone();
            if original_stops {
                settings
                    .controls
                    .stop_sequences
                    .push(crate::semantic::value::Text::new("END", "fixture", 16).unwrap());
            }
            original.task.semantic = original.task.semantic.with_settings(settings).unwrap();
            let mut effective = original.clone();
            let mut settings = effective.task.semantic.settings().clone();
            settings.controls.stop_sequences.clear();
            if effective_stops {
                settings
                    .controls
                    .stop_sequences
                    .push(crate::semantic::value::Text::new("END", "fixture", 16).unwrap());
            }
            effective.task.semantic = effective.task.semantic.with_settings(settings).unwrap();
            let mut delivery = ResponseDelivery::new(
                ClientAdapter::Messages,
                "public",
                Default::default(),
                Default::default(),
                Obfuscation::Disabled,
                false,
            );
            if bound {
                delivery = delivery.with_request(&endpoint, &effective, &original);
            }
            let result = delivery.encode_json(&attempt);
            if bound {
                let output: Value = serde_json::from_slice(&result.unwrap()).unwrap();
                assert_eq!(output["stop_reason"], "end_turn");
                assert_eq!(output["stop_sequence"], Value::Null);
                assert_eq!(output["content"], json!([{"type":"text","text":"answer"}]));
                delivery.commit().unwrap();
                delivery.complete(&attempt).unwrap();
                let (retained, _) = delivery.snapshot(&attempt).unwrap();
                assert_eq!(
                    retained.semantic.progress(),
                    InteractionProgress::TurnFinished
                );
                assert_eq!(
                    retained.semantic.details().completion,
                    Some(CompletionCause::Natural)
                );
                assert!(
                    !delivery
                        .report
                        .attempt()
                        .evidence
                        .entries
                        .iter()
                        .any(|entry| entry.effect.rule()
                            == "messages.infer-end-turn-from-request.v1")
                );
                assert_eq!(
                    delivery
                        .report
                        .attempt()
                        .evidence
                        .entries
                        .iter()
                        .any(
                            |entry| entry.effect.rule() == "messages.ambiguous-stop-as-end-turn.v1"
                        ),
                    original_stops || effective_stops,
                );
            } else {
                assert!(matches!(
                    result.unwrap_err().codec(),
                    Some(CodecError::Unsupported(CarrierReason::Terminal))
                ));
            }
            assert_eq!(attempt.response().unwrap(), &source);
        }
        let continued = source
            .semantic
            .clone()
            .with_progress(InteractionProgress::NeedsContinuation)
            .unwrap();
        assert!(
            crate::protocol::anthropic::messages::client::completed_without_stops(
                &continued,
                crate::protocol::conversion::generation::ConversionBoundary::ResponseProject
            )
            .unwrap()
            .is_none()
        );
        let stopped = source
            .semantic
            .clone()
            .with_details(TerminalDetails {
                completion: Some(CompletionCause::StopSequence(
                    crate::semantic::value::Text::new("END", "fixture", 16).unwrap(),
                )),
                ..Default::default()
            })
            .unwrap();
        assert!(
            crate::protocol::anthropic::messages::client::completed_without_stops(
                &stopped,
                crate::protocol::conversion::generation::ConversionBoundary::ResponseProject
            )
            .unwrap()
            .is_none()
        );
        assert!(
            source
                .semantic
                .items()
                .iter()
                .all(|(_, item)| matches!(item, Item::Message(_)))
        );
    }
}

#[test]
fn messages_end_turn_stream_waits_for_eof_and_final_metadata() {
    use crate::semantic::task::generation::{CompletionCause, InteractionProgress};
    let endpoint = crate::topology::catalog::api_key_bindings()
        .iter()
        .find(|b| b.endpoint_prefix == "xiaomi-ultraspeed")
        .unwrap()
        .endpoint(crate::topology::GenerationProtocol::OpenAiResponses)
        .unwrap();
    let request = ClientAdapter::Messages
        .decode_client_request(
            br#"{"model":"m","max_tokens":32,"messages":[{"role":"user","content":"go"}]}"#,
        )
        .unwrap();
    for mode in [
        "complete",
        "before-eof",
        "cancel",
        "late-metadata",
        "interrupted-summary",
    ] {
        let codec = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
        let mut attempt = Attempt::new(codec, 65536, Default::default());
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::Messages,
            "public",
            Default::default(),
            Default::default(),
            Obfuscation::Disabled,
            true,
        )
        .with_request(&endpoint, &request, &request);
        attempt.begin(200, "text/event-stream").unwrap();
        let part = json!({"type":"output_text","text":"answer","annotations":[],"logprobs":[]});
        let item = json!({"id":"msg","type":"message","role":"assistant","status":"completed","content":[part]});
        let mut response = json!({"id":"r","object":"response","created_at":1,"model":"m","status":"completed","output":[item],
            "metadata":if mode=="late-metadata" {json!({"must_keep":"value"})}else{Value::Null},
            "usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2,"input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}}});
        let mut frames = vec![
            json!({"type":"response.created","response":{"id":"r","object":"response","created_at":1,"model":"m","status":"in_progress","output":[],"metadata":null}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg","type":"message","role":"assistant","status":"in_progress","content":[]}}),
            json!({"type":"response.content_part.added","output_index":0,"item_id":"msg","content_index":0,"part":{"type":"output_text","text":"","annotations":[],"logprobs":[]}}),
            json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg","content_index":0,"delta":"answer","logprobs":[]}),
            json!({"type":"response.output_text.done","output_index":0,"item_id":"msg","content_index":0,"text":"answer","logprobs":[]}),
            json!({"type":"response.content_part.done","output_index":0,"item_id":"msg","content_index":0,"part":part}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":response}),
        ];
        if mode == "interrupted-summary" {
            let reasoning = json!({"id":"reason","type":"reasoning","status":"completed",
                "summary":[{"type":"summary_text","text":"S"}]});
            response["output"]
                .as_array_mut()
                .unwrap()
                .push(reasoning.clone());
            frames.pop();
            // Publish visible content first, then omit the unsigned owner's entire
            // lifecycle, including its interrupted part, without altering completion.
            frames.extend([
                json!({"type":"response.output_item.added","output_index":1,"item":{
                    "id":"reason","type":"reasoning","status":"in_progress","summary":[]}}),
                json!({"type":"response.reasoning_summary_part.added","output_index":1,"item_id":"reason",
                    "summary_index":0,"part":{"type":"summary_text","text":""}}),
                json!({"type":"response.reasoning_summary_text.delta","output_index":1,"item_id":"reason",
                    "summary_index":0,"delta":"S"}),
                json!({"type":"response.reasoning_summary_text.done","output_index":1,"item_id":"reason",
                    "summary_index":0,"text":"S"}),
                json!({"type":"response.reasoning_summary_part.done","output_index":1,"item_id":"reason",
                    "summary_index":0,"part":{"type":"summary_text","text":"S"},"status":"incomplete"}),
                json!({"type":"response.output_item.done","output_index":1,"item":reasoning}),
                json!({"type":"response.completed","response":response}),
            ]);
        }
        let mut output = vec![];
        let mut encoding_error = None;
        for (sequence, mut frame) in frames.into_iter().enumerate() {
            frame["sequence_number"] = sequence.into();
            let wire = format!("data: {frame}\n\n");
            let (used, events) = attempt.push(wire.as_bytes()).unwrap();
            assert_eq!(used, wire.len());
            if encoding_error.is_none() {
                match delivery.encode_events(&attempt, &events) {
                    Ok(batch) => {
                        output.extend(batch.into_bytes().into_iter().flatten());
                        if !output.is_empty() && delivery.lifecycle().is_uncommitted() {
                            delivery.commit().unwrap();
                        }
                    }
                    Err(error) => encoding_error = Some(error),
                }
            }
        }
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("answer"));
        assert!(!text.contains("message_stop"));
        if mode == "before-eof" {
            assert!(matches!(
                delivery.finish_stream(&attempt),
                Err(AttemptError::Protocol(
                    crate::execution::attempt::ProtocolReason::AttemptNotFinished
                ))
            ));
            continue;
        }
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        let terminal = attempt.terminal_event().unwrap().clone();
        if mode == "cancel" {
            delivery.cancel();
        }
        let result = delivery.finish_stream(&attempt);
        if matches!(mode, "complete" | "late-metadata" | "interrupted-summary") {
            assert!(encoding_error.is_none());
            output.extend(result.unwrap().into_bytes().into_iter().flatten());
            let text = String::from_utf8_lossy(&output);
            assert_eq!(text.matches("event: message_stop\n").count(), 1);
            assert!(text.contains("\"stop_reason\":\"end_turn\""));
            delivery.complete(&attempt).unwrap();
            let (snapshot, _) = delivery.snapshot(&attempt).unwrap();
            assert_eq!(
                snapshot.semantic.progress(),
                InteractionProgress::TurnFinished
            );
            assert_eq!(
                snapshot.semantic.details().completion,
                Some(CompletionCause::Natural)
            );
            if mode == "late-metadata" {
                assert!(
                    delivery
                        .effects()
                        .iter()
                        .any(|effect| effect.rule() == "messages.omit-reported-execution-hints.v1")
                );
            }
            if mode == "interrupted-summary" {
                let mut json_delivery = ResponseDelivery::new(
                    ClientAdapter::Messages,
                    "public",
                    Default::default(),
                    Default::default(),
                    Obfuscation::Disabled,
                    false,
                )
                .with_request(&endpoint, &request, &request);
                let json: Value =
                    serde_json::from_slice(&json_delivery.encode_json(&attempt).unwrap()).unwrap();
                assert_eq!(json["content"], json!([{"type":"text","text":"answer"}]));
                assert_eq!(json["stop_reason"], "end_turn");
                assert_eq!(snapshot.semantic.items().len(), 1);
                assert!(
                    delivery
                        .effects()
                        .iter()
                        .any(|effect| effect.rule() == "messages.omit-uncarried-reasoning.v1")
                );
                let mut native = crate::protocol::anthropic::messages::MessageSseDecoder::new(
                    200,
                    "text/event-stream",
                    Default::default(),
                )
                .unwrap();
                let mut rest = output.as_slice();
                while !rest.is_empty() {
                    let used = native.consume(rest).unwrap();
                    assert!(used > 0);
                    rest = &rest[used..];
                }
                let message = native.finish().unwrap();
                assert_eq!(message.content.len(), 1);
                assert_eq!(
                    message.stop_reason.value(),
                    Some(&crate::protocol::anthropic::messages::StopReason::EndTurn)
                );
            }
        } else {
            assert!(result.is_err());
        }
        assert_eq!(attempt.response().unwrap(), &source);
        assert_eq!(attempt.terminal_event().unwrap(), &terminal);
        if !matches!(mode, "complete" | "late-metadata" | "interrupted-summary") {
            assert!(!String::from_utf8_lossy(&output).contains("message_stop"));
        }
    }
}

#[test]
fn messages_report_omissions_match_json_stream_and_retained_views() {
    let part = json!({"type":"output_text","text":"partial","annotations":[],"logprobs":[]});
    let item = json!({"id":"msg","type":"message","role":"assistant","status":"incomplete","content":[part]});
    for (hints, allowed) in [
        (json!({}), true),
        (json!({"metadata":null}), true),
        (json!({"metadata":{}}), false),
        (json!({"metadata":{"ticket":"reported"}}), false),
        (json!({"metadata":null,"background":false}), false),
    ] {
        for (stream, late) in [(false, false), (true, false), (true, true)] {
            let mut response = json!({"id":"r","object":"response","created_at":1,"model":"m",
                "status":"incomplete","output":[item],"incomplete_details":{"reason":"max_output_tokens"},
                "usage":{"input_tokens":1,"output_tokens":2,"total_tokens":3,"input_tokens_details":{"cached_tokens":0}}});
            response
                .as_object_mut()
                .unwrap()
                .extend(hints.as_object().unwrap().clone());
            let codec = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
            let mut attempt = Attempt::new(codec, 65536, Default::default());
            let mut delivery = ResponseDelivery::new(
                ClientAdapter::Messages,
                "public",
                Default::default(),
                Default::default(),
                Obfuscation::Disabled,
                stream,
            );
            let mut output = vec![];
            let mut error = None;
            if stream {
                attempt.begin(200, "text/event-stream").unwrap();
                let mut opening = json!({"id":"r","object":"response","created_at":1,"model":"m",
                    "status":"in_progress","output":[]});
                if !late {
                    opening
                        .as_object_mut()
                        .unwrap()
                        .extend(hints.as_object().unwrap().clone());
                }
                let frames = [
                    json!({"type":"response.created","response":opening}),
                    json!({"type":"response.output_item.added","output_index":0,"item":{
                        "id":"msg","type":"message","role":"assistant","status":"in_progress","content":[]}}),
                    json!({"type":"response.content_part.added","output_index":0,"item_id":"msg","content_index":0,
                        "part":{"type":"output_text","text":"","annotations":[]}}),
                    json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg","content_index":0,"delta":"partial","logprobs":[]}),
                    json!({"type":"response.output_text.done","output_index":0,"item_id":"msg","content_index":0,"text":"partial","logprobs":[]}),
                    json!({"type":"response.content_part.done","output_index":0,"item_id":"msg","content_index":0,"part":part}),
                    json!({"type":"response.output_item.done","output_index":0,"item":item}),
                    json!({"type":"response.incomplete","response":response}),
                ];
                for (sequence, mut frame) in frames.into_iter().enumerate() {
                    frame["sequence_number"] = sequence.into();
                    let wire = format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    );
                    for fragment in wire.as_bytes().chunks(7) {
                        let mut rest = fragment;
                        while !rest.is_empty() {
                            let (used, events) = attempt.push(rest).unwrap();
                            assert!(used > 0);
                            rest = &rest[used..];
                            if error.is_none() {
                                match delivery.encode_events(&attempt, &events) {
                                    Ok(batch) => {
                                        output.extend(batch.into_bytes().into_iter().flatten());
                                        if !output.is_empty()
                                            && delivery.lifecycle().is_uncommitted()
                                        {
                                            delivery.commit().unwrap();
                                        }
                                    }
                                    Err(e) => error = Some(e),
                                }
                            }
                        }
                    }
                }
                assert!(!String::from_utf8_lossy(&output).contains("message_stop"));
                if late {
                    assert!(String::from_utf8_lossy(&output).contains("partial"));
                    assert!(!delivery.lifecycle().is_uncommitted());
                }
            } else {
                attempt.begin(200, "text/event-stream").unwrap();
                let body =
                    morphiecore_test_support::responses_profile::response_stream(response.clone());
                let mut remaining = body.as_bytes();
                while !remaining.is_empty() {
                    let (used, events) = attempt.push(remaining).unwrap();
                    delivery.observe_events(&attempt, &events).unwrap();
                    remaining = &remaining[used..];
                }
            }
            attempt.finish().unwrap();
            let observed = attempt.response().unwrap().clone();
            if hints.get("background").is_some() {
                assert_eq!(observed.metadata.context.execution.background, Some(false));
            }
            let result = if stream {
                delivery
                    .finish_stream(&attempt)
                    .map(|batch| batch.into_bytes().concat())
            } else {
                delivery.encode_json(&attempt)
            };
            assert!(error.is_none(), "{stream} {late} {hints}: {error:?}");
            output.extend(result.unwrap());
            assert_eq!(
                delivery
                    .effects()
                    .iter()
                    .any(|effect| effect.rule() == "messages.omit-reported-execution-hints.v1"),
                !allowed
            );
            delivery.commit().unwrap();
            delivery.complete(&attempt).unwrap();
            let (retained, wire) = delivery.snapshot(&attempt).unwrap();
            let wire: Value = serde_json::from_slice(&wire).unwrap();
            assert_eq!(wire["content"], json!([{"type":"text","text":"partial"}]));
            assert_eq!(wire["stop_reason"], "max_tokens");
            assert!(wire.get("metadata").is_none());
            assert!(retained.metadata.context.execution.metadata.is_absent());
            assert_eq!(attempt.response().unwrap(), &observed);
            if stream {
                let wire = String::from_utf8(output).unwrap();
                assert!(wire.contains("\"stop_reason\":\"max_tokens\""));
                assert_eq!(wire.matches("event: message_stop").count(), 1);
                assert!(!wire.contains("\"metadata\""));
            } else {
                assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), wire);
            }
            let omitted = hints != json!({});
            for view in [
                if stream {
                    View::DownstreamSse
                } else {
                    View::DownstreamJson
                },
                View::RetainedJson,
            ] {
                assert_eq!(
                    delivery
                        .report
                        .attempt()
                        .evidence
                        .entries
                        .iter()
                        .filter(
                            |e| e.view == view && e.effect.field() == "response.context.metadata"
                        )
                        .count(),
                    0
                );
            }
            let mut encoder = ClientAdapter::Messages
                .stream_encoder(
                    observed.metadata.clone(),
                    Default::default(),
                    Default::default(),
                    Obfuscation::Disabled,
                )
                .unwrap();
            assert_eq!(
                encoder
                    .effects()
                    .iter()
                    .filter(|e| e.field() == "response.context.metadata")
                    .count(),
                0
            );
            let mut unsupported = observed.metadata.clone();
            unsupported.context.execution.metadata = Presence::Value(Default::default());
            unsupported.context.execution.max_tool_calls = Some(0);
            assert!(encoder.update_metadata(unsupported).is_err());
            assert!(encoder.update_metadata(observed.metadata.clone()).is_err());
            assert!(encoder.finish().is_err());
            // Raw rendering requires a projected view so it cannot silently omit a fact.
            assert_eq!(
                crate::protocol::anthropic::messages::client::encode_client_response(
                    &observed, "m"
                )
                .is_err(),
                omitted
            );
        }
    }
}

#[test]
fn original_request_metadata_is_attempt_local_and_matches_responses_snapshots() {
    let chat = GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None);
    let responses = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let original = responses
        .decode_client_request(
            br#"{"model":"public","input":"go","metadata":{"ticket":"original"}}"#,
        )
        .unwrap();
    let endpoint = crate::topology::catalog::api_key_bindings()
        .iter()
        .find(|b| {
            b.protocols
                .contains(&crate::topology::GenerationProtocol::OpenAiChat)
        })
        .unwrap()
        .endpoint(crate::topology::GenerationProtocol::OpenAiChat)
        .unwrap();
    // Candidate-local preparation is deliberately different. Independent
    // attempts must use the same admitted association, not the last candidate.
    for (stream, prepared_metadata) in [
        (
            false,
            Presence::Value(std::collections::BTreeMap::from([(
                "ticket".into(),
                "prepared".into(),
            )])),
        ),
        (true, Presence::Absent),
    ] {
        let mut request = original.clone();
        request.context.metadata = prepared_metadata;
        let mut attempt = Attempt::new(chat.clone(), 4096, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(responses.clone(), TargetContract::full()),
            "public",
            Default::default(),
            StreamOptions {
                include_obfuscation: Some(false),
                ..Default::default()
            },
            Obfuscation::Disabled,
            stream,
        )
        .with_request(&endpoint, &request, &original);
        let chunk = json!({"id":"r","object":"chat.completion.chunk","model":"m","created":1,
            "choices":[{"index":0,"delta":{"content":"A."},"finish_reason":null}]});
        let (_, events) = attempt
            .push(format!("data: {chunk}\n\n").as_bytes())
            .unwrap();
        let mut output = vec![];
        if stream {
            let prepared = delivery.prepare_events(&attempt, &events).unwrap().unwrap();
            let bytes = prepared.context.retained_bytes().unwrap();
            let mut metadata = prepared.context.metadata.clone();
            let amount = metadata.delivery.as_ref().unwrap().request_metadata_bytes();
            let mut context = (*prepared.context).clone();
            Arc::make_mut(metadata.delivery.as_mut().unwrap()).request_metadata = None;
            context.metadata = metadata;
            context.accounted_bytes = Default::default();
            let absent_bytes = context.retained_bytes().unwrap();
            assert!(bytes > absent_bytes && bytes >= amount);
            output.extend(
                delivery
                    .encode_prepared(prepared)
                    .unwrap()
                    .into_bytes()
                    .concat(),
            );
            let text = String::from_utf8_lossy(&output);
            let opening: Value =
                serde_json::from_str(text.lines().find_map(|l| l.strip_prefix("data: ")).unwrap())
                    .unwrap();
            assert_eq!(
                opening["response"]["metadata"],
                json!({"ticket":"original"})
            );
        }
        let finish = json!({"id":"r","object":"chat.completion.chunk","model":"m","created":1,
            "choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
        for wire in [format!("data: {finish}\n\n"), "data: [DONE]\n\n".into()] {
            let (_, events) = attempt.push(wire.as_bytes()).unwrap();
            if stream {
                output.extend(
                    delivery
                        .encode_events(&attempt, &events)
                        .unwrap()
                        .into_bytes()
                        .concat(),
                );
            }
        }
        attempt.finish().unwrap();
        let observation = attempt.response().unwrap().clone();
        let delivered = if stream {
            output.extend(
                delivery
                    .finish_stream(&attempt)
                    .unwrap()
                    .into_bytes()
                    .concat(),
            );
            let text = String::from_utf8(output).unwrap();
            let terminal: Value = text
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .next_back()
                .unwrap();
            terminal["response"].clone()
        } else {
            serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap()
        };
        let (retained, body) = delivery.snapshot(&attempt).unwrap();
        let saved: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(saved["metadata"], json!({"ticket":"original"}));
        assert_eq!(delivered["metadata"], saved["metadata"]);
        assert!(retained.metadata.context.execution.metadata.is_absent());
        assert_eq!(
            retained
                .metadata
                .delivery
                .as_ref()
                .unwrap()
                .request_metadata,
            original.context.metadata.value().cloned()
        );
        assert_eq!(attempt.response().unwrap(), &observation);
        assert!(observation.metadata.delivery.is_none());
        assert!(observation.metadata.context.execution.metadata.is_absent());
        assert!(!delivery.effects().iter().any(|e| e.rule()
            == "responses.echo-request-metadata.v1"
            && e.change() == crate::protocol::conversion::generation::Change::InferFromRequest));
        let (_, again) = ClientAdapter::openai(responses.clone(), TargetContract::full())
            .snapshot(retained.clone())
            .unwrap();
        assert_eq!(again["metadata"], saved["metadata"]);
    }
}

#[test]
fn prepared_batches_keep_the_metadata_snapshot_from_their_intake() {
    // A later report must not become visible in an earlier pending batch.
    let adapter = GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None);
    let mut attempt = Attempt::new(adapter.clone(), 4096, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let mut delivery = ResponseDelivery::new(
        ClientAdapter::openai(adapter, TargetContract::full()),
        "public",
        Default::default(),
        StreamOptions {
            include_obfuscation: Some(false),
            ..Default::default()
        },
        Obfuscation::Disabled,
        true,
    );
    let mut batches = vec![];
    for (fragment, fingerprint) in [("first", None), ("second", Some("later"))] {
        let mut chunk = json!({
            "id":"reported", "object":"chat.completion.chunk", "created":1, "model":"model",
            "choices":[{"index":0,"delta":{"content":fragment},"finish_reason":null}]
        });
        if let Some(fingerprint) = fingerprint {
            chunk["system_fingerprint"] = fingerprint.into();
        }
        let (_, events) = attempt
            .push(format!("data: {chunk}\n\n").as_bytes())
            .unwrap();
        batches.push(delivery.prepare_events(&attempt, &events).unwrap().unwrap());
    }
    for (index, batch) in batches.into_iter().enumerate() {
        let frames = delivery
            .encode_prepared(batch)
            .map(|batch| batch.into_bytes())
            .unwrap();
        let wire = String::from_utf8(frames.into_iter().flatten().collect()).unwrap();
        let values: Vec<Value> = wire
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!values.is_empty());
        if index == 0 {
            assert!(values.iter().all(|v| v.get("system_fingerprint").is_none()));
            assert!(
                values
                    .iter()
                    .any(|v| v["choices"][0]["delta"]["content"] == "first")
            );
        } else {
            assert!(values.iter().all(|v| v["system_fingerprint"] == "later"));
            assert!(
                values
                    .iter()
                    .any(|v| v["choices"][0]["delta"]["content"] == "second")
            );
        }
    }
    delivery.cancel();
}

#[test]
fn lifecycle_reports_freeze_opening_batches_and_charge_both_observations() {
    use crate::semantic::context::{ReportPhase, ServiceClass};
    let mut adapter = GenerationCodec::new(GenerationApi::Responses, Dialect::OpenRouter, None);
    adapter
        .adaptation
        .rules
        .metadata
        .responses_lifecycle_reports = true;
    let mut attempt = Attempt::new(adapter, 65536, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let mut delivery = ResponseDelivery::new(
        ClientAdapter::openai(
            GenerationCodec::new(GenerationApi::Responses, Dialect::MorphieCore, None),
            TargetContract::full(),
        ),
        "public",
        Default::default(),
        StreamOptions {
            include_obfuscation: Some(false),
            ..Default::default()
        },
        Obfuscation::Disabled,
        true,
    );
    let opening = json!({"type":"response.created","sequence_number":0,"response":{"id":"reported","object":"response",
        "created_at":1,"model":"model","status":"in_progress","output":[],
        "reasoning":{"summary":"auto"},"service_tier":"auto"}});
    let (_, events) = attempt
        .push(format!("data: {opening}\n\n").as_bytes())
        .unwrap();
    let prepared = delivery.prepare_events(&attempt, &events).unwrap().unwrap();
    let opening_bytes = prepared.context.retained_bytes().unwrap();
    let terminal = json!({"type":"response.completed","sequence_number":1,"response":{"id":"reported","object":"response",
        "created_at":1,"model":"model","status":"completed","output":[],
        "reasoning":{"summary":"detailed","context":"all_turns","mode":"standard"},"service_tier":"default"}});
    let (_, events) = attempt
        .push(format!("data: {terminal}\n\n").as_bytes())
        .unwrap();
    assert!(events.is_empty(), "terminal remains EOF-gated");
    attempt.finish().unwrap();
    assert_eq!(
        prepared
            .context
            .metadata
            .context
            .reports
            .at(ReportPhase::Terminal),
        None
    );
    assert_eq!(
        prepared.context.metadata.context.service_class(),
        &Some(ServiceClass::ConfiguredProcessing)
    );
    let wire: Vec<_> = delivery
        .encode_prepared(prepared)
        .map(|batch| batch.into_bytes())
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    let opening: Value = serde_json::from_str(
        std::str::from_utf8(&wire)
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(opening["response"]["service_tier"], "auto");
    let frames = delivery
        .finish_stream(&attempt)
        .map(|batch| batch.into_bytes())
        .unwrap();
    let wire: Vec<_> = frames.into_iter().flatten().collect();
    let terminal: Value = serde_json::from_str(
        std::str::from_utf8(&wire)
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["response"]["service_tier"], "default");
    let retained = delivery
        .output
        .stream()
        .unwrap()
        .prepared_source
        .as_ref()
        .unwrap()
        .context
        .retained_bytes()
        .unwrap();
    assert!(
        retained > opening_bytes,
        "both retained reports count against coalescing"
    );
}

#[test]
fn classified_failure_after_opening_has_no_invented_terminal_reports() {
    // A classified failure after a native Responses opening has no upstream
    // terminal report. A standard error must not invent a failed Response.
    let adapter = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let mut attempt = Attempt::new(adapter.clone(), 65536, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let mut failure_delivery = ResponseDelivery::new(
        ClientAdapter::openai(adapter, TargetContract::full()),
        "public",
        Default::default(),
        StreamOptions::default(),
        Obfuscation::Disabled,
        true,
    );
    let opening = json!({"type":"response.created","sequence_number":0,"response":{
        "id":"failed-report","object":"response","created_at":1,"model":"m",
        "status":"in_progress","output":[],"reasoning":{"summary":"auto"},"service_tier":"auto"}});
    let (_, events) = attempt
        .push(format!("data: {opening}\n\n").as_bytes())
        .unwrap();
    let opening = failure_delivery.encode_events(&attempt, &events).unwrap();
    let prefix = StreamPrefix {
        frames: opening.frames().len(),
        bytes: opening.byte_len(),
    };
    let error = json!({"error":{
        "code":"context_length_exceeded","type":"invalid_request_error","message":"Context limit"}});
    let frames = failure_delivery.fail_stream(&error, prefix).unwrap();
    let bytes: Vec<_> = frames.into_iter().flatten().collect();
    let value: Value = serde_json::from_str(
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value["type"], "error");
    assert_eq!(value["sequence_number"], 2);
    assert_eq!(value["code"], "context_length_exceeded");
    assert_eq!(value["message"], "Context limit");
    assert!(value.get("response").is_none());
    assert!(
        failure_delivery
            .encode_events(&attempt, &[StreamEvent::Started])
            .is_err()
    );
    assert!(failure_delivery.fail_stream(&error, prefix).is_err());
}

#[test]
fn eof_validated_terminal_can_use_last_event_slot_but_cannot_reopen() {
    let adapter = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
    let mut attempt = Attempt::new(adapter.clone(), 65536, Default::default());
    attempt.begin(200, "text/event-stream").unwrap();
    let mut delivery = ResponseDelivery::new(
        ClientAdapter::openai(adapter, TargetContract::full()),
        "public",
        SseLimits {
            max_events: 3,
            ..Default::default()
        },
        StreamOptions::default(),
        Obfuscation::Disabled,
        true,
    )
    .with_error_reserve();
    let response = json!({"id":"r","object":"response","created_at":1,"model":"m","status":"in_progress","output":[]});
    let opening = json!({"type":"response.created","sequence_number":0,"response":response});
    let (_, events) = attempt
        .push(format!("data: {opening}\n\n").as_bytes())
        .unwrap();
    let opening = delivery.encode_events(&attempt, &events).unwrap();
    assert_eq!(opening.len(), 2);
    let mut completed = response;
    completed["status"] = json!("completed");
    let terminal = json!({"type":"response.completed","sequence_number":1,"response":completed});
    attempt
        .push(format!("data: {terminal}\n\n").as_bytes())
        .unwrap();
    attempt.finish().unwrap();
    let final_batch = delivery.finish_stream(&attempt).unwrap();
    assert_eq!(final_batch.len(), 1);
    assert!(final_batch[0].starts_with(b"event: response.completed\n"));
    assert!(delivery.finish_stream(&attempt).is_err());
    // An invalid second finish cannot reopen error framing, even if the
    // terminal has not been handed off yet.
    let prefix = StreamPrefix {
        frames: 2,
        bytes: opening.byte_len(),
    };
    assert!(
        delivery
            .fail_stream(&json!({"error":{"message":"late"}}), prefix)
            .is_err()
    );
}

#[test]
fn classified_response_errors_obey_remaining_budgets_and_poison_failed_delivery() {
    let error = json!({"error":{
        "code":"server_is_overloaded","message":"x".repeat(4096),"param":null
    }});
    let make = |limits, started| {
        let adapter = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
        let mut attempt = Attempt::new(adapter.clone(), 65536, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(adapter, TargetContract::full()),
            "public",
            limits,
            StreamOptions::default(),
            Obfuscation::Disabled,
            true,
        );
        let prefix = if started {
            let (_, events) = attempt.push(br#"data: {"type":"response.created","sequence_number":0,"response":{"id":"r","object":"response","created_at":1,"model":"m","status":"in_progress","output":[]}}

"#).unwrap();
            let prefix = delivery.encode_events(&attempt, &events).unwrap();
            StreamPrefix {
                frames: prefix.len(),
                bytes: prefix.byte_len(),
            }
        } else {
            StreamPrefix::default()
        };
        (attempt, delivery, prefix)
    };
    for started in [false, true] {
        let (_, mut reference, prefix) = make(SseLimits::default(), started);
        let error_bytes = reference.fail_stream(&error, prefix).unwrap().byte_len();
        let event_count = prefix.frames + 1;
        for limits in [
            SseLimits {
                max_events: event_count,
                ..Default::default()
            },
            SseLimits {
                max_wire_bytes: prefix.bytes + error_bytes,
                ..Default::default()
            },
            SseLimits {
                max_event_bytes: error_bytes,
                ..Default::default()
            },
        ] {
            let (_, mut delivery, prefix) = make(limits, started);
            assert!(delivery.fail_stream(&error, prefix).is_ok(), "exact fit");
            assert!(delivery.fail_stream(&error, prefix).is_err(), "closed");
        }
        let mut exceeded = vec![
            SseLimits {
                max_wire_bytes: prefix.bytes + error_bytes - 1,
                ..Default::default()
            },
            SseLimits {
                max_event_bytes: error_bytes - 1,
                ..Default::default()
            },
        ];
        if started {
            exceeded.push(SseLimits {
                max_events: event_count - 1,
                ..Default::default()
            });
        }
        for limits in exceeded {
            let (attempt, mut delivery, prefix) = make(limits, started);
            assert!(
                delivery.fail_stream(&error, prefix).is_err(),
                "budget must reject"
            );
            assert!(
                delivery
                    .fail_stream(&json!({"error":{"message":"small"}}), prefix)
                    .is_err()
            );
            assert!(
                delivery
                    .encode_events(&attempt, &[StreamEvent::Started])
                    .map(|batch| batch.into_bytes())
                    .is_err()
            );
            assert!(
                delivery
                    .finish_stream(&attempt)
                    .map(|batch| batch.into_bytes())
                    .is_err()
            );
            assert!(delivery.commit().is_err());
        }
    }
}

#[test]
fn coalescing_preserves_first_content_barriers_and_attempt_isolation() {
    let policy = DeltaCoalescing {
        max_delay_ms: 10,
        max_pending_bytes: 16384,
    };
    for protocol in [
        ClientProtocol::Chat,
        ClientProtocol::Responses,
        ClientProtocol::Messages,
    ] {
        let source = GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None);
        let client = match protocol {
            ClientProtocol::Messages => ClientAdapter::Messages,
            _ => ClientAdapter::openai(
                GenerationCodec::new(
                    if protocol == ClientProtocol::Chat {
                        GenerationApi::Chat
                    } else {
                        GenerationApi::Responses
                    },
                    Dialect::Standard,
                    None,
                ),
                TargetContract::full(),
            ),
        };
        let mut attempt = Attempt::new(source, 65536, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            client,
            "public",
            Default::default(),
            StreamOptions {
                include_obfuscation: Some(false),
                ..Default::default()
            },
            Obfuscation::Disabled,
            true,
        )
        .with_coalescing(Some(policy));
        let now = Instant::now();
        let mut output = vec![];
        for (index, text) in ["first", "\"", "\\", "\n雪"].into_iter().enumerate() {
            let chunk = json!({
                "id":"reported","object":"chat.completion.chunk","created":1,"model":"model",
                "choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]
            });
            let (_, events) = attempt
                .push(format!("data: {chunk}\n\n").as_bytes())
                .unwrap();
            let frames = coalesce_events(
                &mut delivery,
                &attempt,
                &events,
                now + Duration::from_millis(index as u64),
            )
            .unwrap();
            if index == 0 {
                assert!(!frames.is_empty(), "first content is never held");
            } else {
                assert!(frames.is_empty());
                assert_eq!(
                    delivery.flush_deadline(),
                    Some(now + Duration::from_millis(11))
                );
            }
            output.extend(frames);
        }
        assert!(delivery.coalescing_peak_bytes() <= policy.max_pending_bytes);
        output.extend(
            delivery
                .flush_pending()
                .map(|batch| batch.into_bytes())
                .unwrap(),
        );
        assert!(delivery.flush_deadline().is_none());
        let wire = String::from_utf8(output.into_iter().flatten().collect()).unwrap();
        let fragments: Vec<String> = wire
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| {
                value
                    .pointer("/choices/0/delta/content")
                    .or_else(|| {
                        (value["type"] == "response.output_text.delta").then(|| &value["delta"])
                    })
                    .or_else(|| {
                        (value["delta"]["type"] == "text_delta").then(|| &value["delta"]["text"])
                    })
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
            .filter(|text| !text.is_empty())
            .collect();
        assert_eq!(fragments, ["first", "\"\\\n雪"]);
        let now = now + Duration::from_millis(20);
        let mut last_events = vec![];
        for (text, fingerprint) in [
            ("pending", None),
            ("", None),
            ("before", None),
            ("after", Some("later")),
        ] {
            let mut chunk = json!({
                "id":"reported","object":"chat.completion.chunk","created":1,"model":"model",
                "choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]
            });
            if let Some(fingerprint) = fingerprint {
                chunk["system_fingerprint"] = fingerprint.into();
            }
            let (_, mut events) = attempt
                .push(format!("data: {chunk}\n\n").as_bytes())
                .unwrap();
            if text.is_empty() {
                // Empty semantic deltas are barriers even when a source codec
                // normally normalizes away an empty native content field.
                let StreamEvent::Delta { item, part, .. } = &last_events[0] else {
                    panic!()
                };
                events = vec![StreamEvent::Delta {
                    item: *item,
                    part: *part,
                    fragment: String::new(),
                    logprobs: vec![],
                }];
            } else {
                last_events = events.clone();
            }
            let frames = coalesce_events(&mut delivery, &attempt, &events, now).unwrap();
            if text.is_empty() || fingerprint.is_some() {
                assert!(!frames.is_empty(), "barriers drain the preceding run");
                if protocol == ClientProtocol::Chat && fingerprint.is_some() {
                    assert!(
                        !String::from_utf8(frames.into_iter().flatten().collect())
                            .unwrap()
                            .contains("later")
                    );
                }
            } else {
                assert!(frames.is_empty());
            }
        }
        assert!(
            delivery.flush_deadline().is_some(),
            "new context starts a distinct run"
        );
        if protocol == ClientProtocol::Responses {
            let mut other = Attempt::new(
                GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
                4096,
                Default::default(),
            );
            other.begin(200, "text/event-stream").unwrap();
            let (_, events) = other.push(
                br#"data: {"id":"reported","object":"chat.completion.chunk","created":1,"model":"model","choices":[{"index":0,"delta":{"content":"other"},"finish_reason":null}]}

"#,
            ).unwrap();
            assert!(coalesce_events(&mut delivery, &other, &events, now).is_err());
            assert!(
                delivery
                    .flush_pending()
                    .map(|batch| batch.into_bytes())
                    .is_err()
            );
        }
        delivery.cancel();
        assert!(
            delivery
                .flush_pending()
                .map(|batch| batch.into_bytes())
                .is_err()
        );
    }
}

#[test]
fn paced_text_windows_preserve_content_and_bound_intentional_delay() {
    for cadence_ms in [5, 20] {
        for window_ms in [10, 50, 100] {
            let codec = GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None);
            let mut attempt = Attempt::new(codec.clone(), 65536, Default::default());
            attempt.begin(200, "text/event-stream").unwrap();
            let mut delivery = ResponseDelivery::new(
                ClientAdapter::openai(codec, TargetContract::full()),
                "public",
                Default::default(),
                StreamOptions {
                    include_obfuscation: Some(false),
                    ..Default::default()
                },
                Obfuscation::Disabled,
                true,
            )
            .with_coalescing(Some(DeltaCoalescing {
                max_delay_ms: window_ms,
                max_pending_bytes: 16384,
            }));
            let start = Instant::now();
            let mut output = vec![];
            let mut expected = String::new();
            for index in 0..101 {
                let now = start + Duration::from_millis(index * cadence_ms);
                // Drive the fixed timer independently of the next source event.
                if let Some(deadline) = delivery.flush_deadline().filter(|t| *t <= now) {
                    output.extend(
                        delivery
                            .flush_pending()
                            .unwrap()
                            .into_bytes()
                            .into_iter()
                            .map(|bytes| (deadline, bytes)),
                    );
                }
                let fragment = format!("{index:03}|");
                expected.push_str(&fragment);
                let chunk = json!({
                    "id":"paced","object":"chat.completion.chunk","created":1,"model":"model",
                    "choices":[{"index":0,"delta":{"content":fragment},"finish_reason":null}]
                });
                let (_, events) = attempt
                    .push(format!("data: {chunk}\n\n").as_bytes())
                    .unwrap();
                output.extend(
                    coalesce_events(&mut delivery, &attempt, &events, now)
                        .unwrap()
                        .into_iter()
                        .map(|bytes| (now, bytes)),
                );
            }
            if let Some(deadline) = delivery.flush_deadline() {
                output.extend(
                    delivery
                        .flush_pending()
                        .unwrap()
                        .into_bytes()
                        .into_iter()
                        .map(|bytes| (deadline, bytes)),
                );
            }
            let bytes: usize = output.iter().map(|(_, bytes)| bytes.len()).sum();
            let mut actual = String::new();
            let mut count = 0;
            let mut delay_sum = 0;
            let mut max_delay = 0;
            for (at, bytes) in output {
                for line in std::str::from_utf8(&bytes).unwrap().lines() {
                    let Some(data) = line.strip_prefix("data: ") else {
                        continue;
                    };
                    let value: Value = serde_json::from_str(data).unwrap();
                    let Some(fragment) = value
                        .pointer("/choices/0/delta/content")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    else {
                        continue;
                    };
                    count += 1;
                    for offset in 0..fragment.len() / 4 {
                        let emitted = (actual.len() / 4 + offset) as u64;
                        let source = start + Duration::from_millis(emitted * cadence_ms);
                        let delay = at.duration_since(source).as_millis();
                        assert!(delay <= u128::from(window_ms));
                        if emitted == 0 {
                            assert_eq!(delay, 0, "first content stays immediate");
                        }
                        delay_sum += delay;
                        max_delay = max_delay.max(delay);
                    }
                    actual.push_str(fragment);
                }
            }
            assert_eq!(actual, expected);
            assert_eq!(count, 1 + 100_u64.div_ceil(window_ms.div_ceil(cadence_ms)));
            println!(
                "cadence_ms={cadence_ms} window_ms={window_ms} text_events={count} encoded_bytes={bytes} mean_delay_ms={:.2} max_delay_ms={max_delay}",
                delay_sum as f64 / 101.0
            );
        }
    }
}

#[test]
fn coalescing_respects_escaped_frame_and_pending_memory_limits() {
    let policy = DeltaCoalescing {
        max_delay_ms: 10,
        max_pending_bytes: 16384,
    };
    // Escape expansion, maximum envelope labels and padding must not turn
    // independently valid chunks into a newly oversized merged frame.
    for max_pending_bytes in [16384, 1024] {
        let policy = DeltaCoalescing {
            max_pending_bytes,
            ..policy
        };
        let mut attempt = Attempt::new(
            GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
            65536,
            Default::default(),
        );
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(
                GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
                TargetContract::full(),
            ),
            &"\\".repeat(256),
            SseLimits {
                max_event_bytes: 8192,
                ..Default::default()
            },
            Default::default(),
            Obfuscation::Seeded([7; 32]),
            true,
        )
        .with_coalescing(Some(policy));
        let mut output = vec![];
        let now = Instant::now();
        for fragment in
            std::iter::once("first".to_owned()).chain(std::iter::repeat_n("\"".repeat(400), 10))
        {
            let chunk = json!({
                "id":"r".repeat(256),"object":"chat.completion.chunk","created":1,"model":"model",
                "system_fingerprint":"\"".repeat(256),
                "choices":[{"index":0,"delta":{"content":fragment},"finish_reason":null}]
            });
            let (_, events) = attempt
                .push(format!("data: {chunk}\n\n").as_bytes())
                .unwrap();
            output.extend(coalesce_events(&mut delivery, &attempt, &events, now).unwrap());
        }
        output.extend(
            delivery
                .flush_pending()
                .map(|batch| batch.into_bytes())
                .unwrap(),
        );
        assert!(output.iter().all(|frame| frame.len() <= 8192));
        assert!(delivery.coalescing_peak_bytes() <= policy.max_pending_bytes);
        if max_pending_bytes == 1024 {
            assert_eq!(
                delivery.coalescing_peak_bytes(),
                0,
                "oversized contexts bypass buffering"
            );
        }
        let text: String = output
            .iter()
            .flat_map(|frame| std::str::from_utf8(frame).unwrap().lines())
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|v| {
                v["choices"][0]["delta"]["content"]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect();
        assert_eq!(text, format!("first{}", "\"".repeat(4000)));
        delivery.cancel();
    }
}

#[test]
fn responses_snapshot_preserves_wire_identity_and_result_lifecycle() {
    for (kind, status) in [
        ("message", "completed"),
        ("function_call_output", "completed"),
        ("function_call_output", "incomplete"),
        ("custom_tool_call_output", "completed"),
        ("custom_tool_call_output", "incomplete"),
    ] {
        let item = if kind == "message" {
            json!({"id":"upstream-item","type":kind,"status":status,"role":"assistant",
                "content":[{"type":"output_text","text":"answer","annotations":[]}]})
        } else {
            json!({"id":"upstream-item","type":kind,"status":status,"call_id":"c","output":"value"})
        };
        let mut wire = json!({"id":"r","object":"response","model":"m","created_at":1,
            "status":status,"output":[item]});
        if status == "incomplete" {
            wire["incomplete_details"] = json!({"reason":"max_output_tokens"});
        }
        let codec = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
        let mut attempt = Attempt::new(codec.clone(), 65536, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let bytes = morphiecore_test_support::responses_profile::response_stream(wire);
        let mut remaining = bytes.as_bytes();
        while !remaining.is_empty() {
            let (used, _) = attempt.push(remaining).unwrap();
            remaining = &remaining[used..];
        }
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(codec, crate::protocol::openai::TargetContract::full()),
            "public",
            Default::default(),
            Default::default(),
            Obfuscation::Disabled,
            false,
        );
        let (retained, body) = delivery.encode_json_snapshot(&attempt).unwrap();
        let body: Value = serde_json::from_slice(&body.into_bytes().concat()).unwrap();
        assert_eq!(body["output"][0]["id"], "upstream-item");
        assert_eq!(body["output"][0]["type"], kind);
        assert_eq!(body["output"][0]["status"], status);
        assert_eq!(
            retained.semantic.items()[0].1.lifecycle(),
            source.semantic.items()[0].1.lifecycle()
        );
        assert_eq!(
            retained
                .fidelity
                .response_item_id(retained.semantic.items()[0].0),
            Some("upstream-item")
        );
        assert_eq!(attempt.response().unwrap(), &source);
    }
}

#[test]
fn chat_delivery_uses_terminal_service_reports_without_rewriting_opening_facts() {
    for stream in [false, true] {
        let response = json!({"id":"r","object":"response","created_at":1,"model":"m",
            "status":"completed","service_tier":"default",
            "output":[{"type":"message","id":"msg","role":"assistant","status":"completed",
                "content":[{"type":"output_text","text":"answer","annotations":[],"logprobs":[]}]}]});
        let mut frames = morphiecore_test_support::responses_profile::response_events(response);
        frames[0]["response"]["service_tier"] = json!("auto");
        let codec = GenerationCodec::new(GenerationApi::Responses, Dialect::Standard, None);
        let mut attempt = Attempt::new(codec, 65536, Default::default());
        attempt.begin(200, "text/event-stream").unwrap();
        let mut delivery = ResponseDelivery::new(
            ClientAdapter::openai(
                GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
                TargetContract::full(),
            ),
            "public",
            Default::default(),
            StreamOptions {
                include_obfuscation: Some(false),
                ..Default::default()
            },
            Obfuscation::Disabled,
            stream,
        );
        let mut output = vec![];
        for frame in frames {
            let (_, events) = attempt
                .push(
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                    .as_bytes(),
                )
                .unwrap();
            if stream {
                output.extend(
                    delivery
                        .encode_events(&attempt, &events)
                        .unwrap()
                        .into_bytes()
                        .concat(),
                );
            } else {
                delivery.observe_events(&attempt, &events).unwrap();
            }
        }
        attempt.finish().unwrap();
        let source = attempt.response().unwrap().clone();
        let public: Value = if stream {
            output.extend(
                delivery
                    .finish_stream(&attempt)
                    .unwrap()
                    .into_bytes()
                    .concat(),
            );
            let wire = String::from_utf8(output).unwrap();
            let chunks: Vec<Value> = wire
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter(|line| *line != "[DONE]")
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let content: String = chunks
                .iter()
                .filter_map(|chunk| {
                    chunk
                        .pointer("/choices/0/delta/content")
                        .and_then(Value::as_str)
                })
                .collect();
            assert_eq!(content, "answer");
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk["service_tier"] == "default")
            );
            assert!(chunks.iter().all(|chunk| chunk["service_tier"] != "auto"));
            let (_, bytes) = delivery.snapshot(&attempt).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        } else {
            serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap()
        };
        assert_eq!(public["choices"][0]["message"]["content"], "answer");
        assert_eq!(public["choices"][0]["finish_reason"], "stop");
        assert_eq!(public["service_tier"], "default");
        assert!(
            delivery
                .effects()
                .iter()
                .any(|effect| effect.rule() == "chat.omit-opening-service-report.v1")
        );
        assert_eq!(attempt.response().unwrap(), &source);
    }
}

fn deliver_chat_upstream(
    client: &ClientAdapter,
    frames: &[Value],
    stream: bool,
    mut options: crate::semantic::context::StreamOptions,
) -> (Attempt, ResponseDelivery, Vec<u8>) {
    options.include_obfuscation = Some(false);
    let mut attempt = Attempt::new(
        GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
        1 << 20,
        Default::default(),
    );
    attempt.begin(200, "text/event-stream").unwrap();
    let mut delivery = ResponseDelivery::new(
        client.clone(),
        "public",
        Default::default(),
        options,
        Obfuscation::Disabled,
        stream,
    );
    let mut sse_bytes = Vec::new();
    for frame in frames {
        let raw = format!("data: {frame}\n\n");
        let (used, events) = attempt.push(raw.as_bytes()).unwrap();
        assert_eq!(used, raw.len());
        if stream {
            sse_bytes.extend(
                delivery
                    .encode_events(&attempt, &events)
                    .unwrap()
                    .into_bytes()
                    .concat(),
            );
        } else {
            delivery.observe_events(&attempt, &events).unwrap();
        }
    }
    let (used, done_events) = attempt.push(b"data: [DONE]\n\n").unwrap();
    assert_eq!(used, b"data: [DONE]\n\n".len());
    if stream {
        sse_bytes.extend(
            delivery
                .encode_events(&attempt, &done_events)
                .unwrap()
                .into_bytes()
                .concat(),
        );
    } else {
        delivery.observe_events(&attempt, &done_events).unwrap();
    }
    attempt.finish().unwrap();
    if stream {
        sse_bytes.extend(
            delivery
                .finish_stream(&attempt)
                .unwrap()
                .into_bytes()
                .concat(),
        );
    }
    (attempt, delivery, sse_bytes)
}

#[test]
fn chat_upstream_post_call_text_streams_and_snapshots_to_chat() {
    let client = ClientAdapter::openai(
        GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
        TargetContract::full(),
    );
    let cases = [
        (
            "preamble_interleaved_and_tail",
            vec![
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"I'll read both files."},"finish_reason":null}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":null}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"\n"},"finish_reason":null}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_2","type":"function","function":{"name":"read","arguments":"{\"path\":\"b\"}"}}]},"finish_reason":null}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":null}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
                json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
            ],
            "I'll read both files.\nDone.",
            2usize,
        ),
        (
            "tool_calls_then_tail_text",
            vec![
                json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":null}]}),
                json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"tail"},"finish_reason":null}]}),
                json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
                json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
            ],
            "tail",
            1usize,
        ),
    ];
    let options = crate::semantic::context::StreamOptions {
        include_usage: Some(true),
        ..Default::default()
    };
    for (name, frames, expected_content, expected_calls) in cases {
        for stream in [true, false] {
            let (attempt, mut delivery, sse_bytes) =
                deliver_chat_upstream(&client, &frames, stream, options.clone());
            if stream {
                let wire = String::from_utf8(sse_bytes).unwrap();
                assert!(wire.ends_with("data: [DONE]\n\n"), "{name}: {wire}");
                let chunks: Vec<Value> = wire
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .filter(|line| *line != "[DONE]")
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let content: String = chunks
                    .iter()
                    .filter_map(|c| {
                        c.pointer("/choices/0/delta/content")
                            .and_then(Value::as_str)
                    })
                    .collect();
                assert_eq!(content, expected_content, "{name}");
                assert_eq!(
                    chunks
                        .iter()
                        .filter_map(|c| c
                            .pointer("/choices/0/finish_reason")
                            .and_then(Value::as_str))
                        .collect::<Vec<_>>(),
                    vec!["tool_calls"],
                    "{name}"
                );
                assert_eq!(
                    chunks.last().unwrap().pointer("/usage/total_tokens"),
                    Some(&json!(15)),
                    "{name}"
                );
                let (_, snap) = delivery.snapshot(&attempt).unwrap();
                let snap: Value = serde_json::from_slice(&snap).unwrap();
                assert_eq!(
                    snap["choices"][0]["message"]["content"], expected_content,
                    "{name}"
                );
                assert_eq!(
                    snap["choices"][0]["message"]["tool_calls"]
                        .as_array()
                        .unwrap()
                        .len(),
                    expected_calls,
                    "{name}"
                );
            } else {
                let json_body: Value =
                    serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap();
                assert_eq!(
                    json_body["choices"][0]["message"]["content"], expected_content,
                    "{name}"
                );
                assert_eq!(
                    json_body["choices"][0]["message"]["tool_calls"]
                        .as_array()
                        .unwrap()
                        .len(),
                    expected_calls,
                    "{name}"
                );
                assert_eq!(
                    json_body["choices"][0]["finish_reason"], "tool_calls",
                    "{name}"
                );
            }
            assert!(
                delivery.effects().is_empty(),
                "{name}: {:?}",
                delivery.effects()
            );
        }
    }
}

#[test]
fn chat_upstream_text_then_tool_call_incomplete_length_streams_to_chat() {
    let client = ClientAdapter::openai(
        GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
        TargetContract::full(),
    );
    let frames = [
        json!({"id":"c3","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"Working..."},"finish_reason":null}]}),
        json!({"id":"c3","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":null}]}),
        json!({"id":"c3","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"length"}]}),
        json!({"id":"c3","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
    ];
    let options = crate::semantic::context::StreamOptions {
        include_usage: Some(true),
        ..Default::default()
    };
    for stream in [true, false] {
        let (attempt, mut delivery, sse_bytes) =
            deliver_chat_upstream(&client, &frames, stream, options.clone());
        if stream {
            let wire = String::from_utf8(sse_bytes).unwrap();
            assert!(wire.ends_with("data: [DONE]\n\n"));
            let chunks: Vec<Value> = wire
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter(|line| *line != "[DONE]")
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let content: String = chunks
                .iter()
                .filter_map(|c| {
                    c.pointer("/choices/0/delta/content")
                        .and_then(Value::as_str)
                })
                .collect();
            assert_eq!(content, "Working...");
            assert_eq!(
                chunks
                    .iter()
                    .filter_map(|c| c
                        .pointer("/choices/0/finish_reason")
                        .and_then(Value::as_str))
                    .collect::<Vec<_>>(),
                vec!["length"]
            );
        } else {
            let json_body: Value =
                serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap();
            assert_eq!(json_body["choices"][0]["message"]["content"], "Working...");
            assert_eq!(json_body["choices"][0]["finish_reason"], "length");
            assert_eq!(
                json_body["choices"][0]["message"]["tool_calls"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        assert!(delivery.effects().is_empty(), "{:?}", delivery.effects());
    }
}

#[test]
fn chat_upstream_text_then_audio_streams_through_chat_source_projection() {
    let client = ClientAdapter::openai(
        GenerationCodec::new(GenerationApi::Chat, Dialect::Standard, None),
        TargetContract::full(),
    );
    let frames = [
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"hello"},"finish_reason":null}]}),
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"audio":{"id":"aud_1","data":"AQID","transcript":"he"}},"finish_reason":null}]}),
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"audio":{"transcript":"llo"}},"finish_reason":null}]}),
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"audio":{"expires_at":999}},"finish_reason":null}]}),
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        json!({"id":"c4","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":4,"completion_tokens":3,"total_tokens":7}}),
    ];
    let options = crate::semantic::context::StreamOptions {
        include_usage: Some(true),
        ..Default::default()
    };
    for stream in [true, false] {
        let (attempt, mut delivery, sse_bytes) =
            deliver_chat_upstream(&client, &frames, stream, options.clone());
        if stream {
            let wire = String::from_utf8(sse_bytes).unwrap();
            assert!(wire.ends_with("data: [DONE]\n\n"));
            let (_, snap) = delivery.snapshot(&attempt).unwrap();
            let snap: Value = serde_json::from_slice(&snap).unwrap();
            assert_eq!(snap["choices"][0]["message"]["content"], "hello");
            assert_eq!(snap["choices"][0]["message"]["audio"]["id"], "aud_1");
            assert_eq!(snap["choices"][0]["message"]["audio"]["data"], "AQID");
            assert_eq!(
                snap["choices"][0]["message"]["audio"]["transcript"],
                "hello"
            );
        } else {
            let json_body: Value =
                serde_json::from_slice(&delivery.encode_json(&attempt).unwrap()).unwrap();
            assert_eq!(json_body["choices"][0]["message"]["content"], "hello");
            assert_eq!(json_body["choices"][0]["message"]["audio"]["id"], "aud_1");
            assert_eq!(json_body["choices"][0]["message"]["audio"]["data"], "AQID");
            assert_eq!(
                json_body["choices"][0]["message"]["audio"]["transcript"],
                "hello"
            );
        }
        assert!(delivery.effects().is_empty(), "{:?}", delivery.effects());
    }
}
