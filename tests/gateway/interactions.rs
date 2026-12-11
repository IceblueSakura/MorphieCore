//! Independent stateless tool replay through the Router and an Interactions upstream.
use super::Guard;
use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use morphiecore::{
    gateway::{Entry, Gateway, Limits},
    protocol::{ClientProtocol, openai::GenerationApi},
    provider::{SecretMaterial, TrustedOrigin},
    topology::{self, catalog::google_bindings},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;
fn wire(events: Vec<Value>, done: bool) -> String {
    let mut wire = events
        .iter()
        .map(|e| {
            format!(
                "event: {}\ndata: {e}\n\n",
                e["event_type"].as_str().unwrap()
            )
        })
        .collect::<String>();
    if done {
        wire.push_str("event: done\ndata: [DONE]\n\n");
    }
    wire
}
#[derive(Clone, Default)]
struct Fixture {
    seen: Arc<Mutex<Vec<Value>>>,
    dropped: Arc<tokio::sync::Notify>,
}
struct DropSignal(Arc<tokio::sync::Notify>);
impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}
async fn answer(
    State(state): State<Fixture>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(headers["x-goog-api-key"], "synthetic-upstream");
    assert!(headers.get("authorization").is_none());
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert!(body.get("previous_interaction_id").is_none());
    let hold = body["input"][0]["content"][0]["text"] == "hold";
    let plain = body["input"][0]["content"][0]["text"] == "plain";
    let replay = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["type"] == "function_result");
    state.seen.lock().unwrap().push(body.clone());
    let mut events = vec![
        json!({"event_type":"interaction.created","interaction":{"object":"interaction","model":"gemini-4-carbon"}}),
        json!({"event_type":"interaction.status_update","status":"in_progress"}),
    ];
    if hold || replay || plain {
        if replay {
            assert_eq!(
                body["input"][1],
                json!({"type":"thought","summary":[{"type":"text","text":"Plan"}],"signature":"synthetic-thought"})
            );
            assert!(
                body["input"].as_array().unwrap().iter().any(|i| i
                    == &json!({"type":"function_call","id":"c1","name":"read","arguments":{}}))
            );
        }
        events.extend([
            json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"done"}}),
        ]);
        if hold {
            let stream = futures_util::stream::unfold(
                (Some(wire(events, false)), DropSignal(state.dropped)),
                |(first, guard)| async move {
                    match first {
                        Some(s) => Some((
                            Ok::<_, std::io::Error>(bytes::Bytes::from(s)),
                            (None, guard),
                        )),
                        None => std::future::pending().await,
                    }
                },
            );
            return Response::builder()
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(stream))
                .unwrap();
        }
        events.push(json!({"event_type":"step.stop","index":0}));
    } else {
        events.extend([
            json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Plan"}}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"synthetic-thought"}}),
            json!({"event_type":"step.stop","index":0}),
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"c1","name":"read","arguments":{}}}),
            json!({"event_type":"step.stop","index":1}),
        ]);
    }
    let mut final_resource = json!({
        "status":if replay || plain{"completed"}else{"requires_action"},
        "usage":{"total_input_tokens":10,"total_output_tokens":5,"total_thought_tokens":0,"total_cached_tokens":0,"total_tokens":15}
    });
    if plain {
        final_resource["id"] = json!("i");
    }
    events.push(json!({"event_type":"interaction.completed","interaction":final_resource}));
    ([("content-type", "text/event-stream")], wire(events, true)).into_response()
}
#[tokio::test]
async fn stateless_json_and_sse_replay_signatures_and_cancel_upstream() {
    let state = Fixture::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/interactions", post(answer))
        .with_state(state.clone());
    let _upstream = Guard(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    let binding = &google_bindings()[0];
    let mut provider = binding.provider();
    provider.origin = TrustedOrigin::parse(&origin).unwrap();
    let mut endpoint = binding.endpoint();
    endpoint.target.origin = provider.origin.clone();
    let route = binding.route();
    assert_eq!(route.endpoints, [endpoint.id.clone()]);
    let topology = topology::compile(
        vec![provider],
        vec![endpoint.clone()],
        vec![route],
        vec![binding.public_model()],
        vec![binding.canonical_model()],
    )
    .unwrap()
    .with_model_metadata([(endpoint.canonical_model.clone(), binding.metadata())])
    .unwrap();
    let gateway = Gateway::new(
        topology,
        morphiecore::gateway::TaskEntries {
            generation: [GenerationApi::Chat, GenerationApi::Responses]
                .map(|protocol| Entry {
                    model: binding.model.into(),
                    protocol: protocol.into(),
                    endpoint: endpoint.id.clone(),
                })
                .to_vec(),
            ..Default::default()
        },
        BTreeMap::from([(
            binding.credential(),
            Arc::new(SecretMaterial::new("synthetic-upstream").unwrap()),
        )]),
        std::collections::BTreeMap::from([(
            "fixture-agent".into(),
            SecretMaterial::new(super::support::CLIENT_KEY).unwrap(),
        )]),
        Limits::default(),
        None,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _gateway = Guard(tokio::spawn(async move {
        gateway
            .serve(listener, std::future::pending())
            .await
            .unwrap()
    }));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let request = json!({"model":binding.model,"max_output_tokens":128,"input":[{"role":"user","content":"Read."}],
        "tools":[{"type":"function","name":"read","strict":false,"parameters":{"type":"object","properties":{}}}]});
    let response = client
        .post(format!("{base}/v1/responses"))
        .bearer_auth(super::support::CLIENT_KEY)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let response: Value = response.json().await.unwrap();
    assert!(response["id"].as_str().unwrap().starts_with("resp_"));
    // Downstream sum derives from the selected input and inclusive output;
    // the source's unreported total relationship remains unchanged.
    assert_eq!(response["usage"]["input_tokens"], 10);
    assert_eq!(response["usage"]["output_tokens"], 5);
    assert_eq!(response["usage"]["total_tokens"], 15);
    assert!(!response.to_string().contains("synthetic-thought"));
    let mut next = request.clone();
    let input = next["input"].as_array_mut().unwrap();
    input.extend(response["output"].as_array().unwrap().clone());
    input.push(json!({"type":"function_call_output","call_id":"c1","output":"ok"}));
    next["stream"] = json!(true);
    let response = client
        .post(format!("{base}/v1/responses"))
        .bearer_auth(super::support::CLIENT_KEY)
        .json(&next)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("response.completed"), "{body}");
    assert!(body.contains("done"));
    assert_eq!(state.seen.lock().unwrap().len(), 2);
    let response = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(super::support::CLIENT_KEY)
        .json(
            &json!({"model":binding.model,"max_completion_tokens":128,"stream":true,
            "messages":[{"role":"user","content":"plain"}]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    let chunks = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|line| *line != "[DONE]")
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let client_id = chunks[0]["id"].as_str().unwrap();
    assert_ne!(client_id, "i");
    assert!(chunks.iter().all(|chunk| chunk["id"] == client_id));
    assert!(
        chunks
            .iter()
            .any(|chunk| chunk["choices"][0]["delta"]["content"] == "done")
    );
    assert!(
        chunks
            .iter()
            .any(|chunk| chunk["choices"][0]["finish_reason"] == "stop")
    );
    assert!(body.contains("[DONE]"));
    let mut hold = request;
    hold["input"][0]["content"] = json!("hold");
    hold["stream"] = json!(true);
    let mut response = client
        .post(format!("{base}/v1/responses"))
        .bearer_auth(super::support::CLIENT_KEY)
        .json(&hold)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.chunk().await.unwrap().is_some());
    drop(response);
    tokio::time::timeout(Duration::from_secs(3), state.dropped.notified())
        .await
        .unwrap();
    assert_eq!(state.seen.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn downstream_interactions_stateless_auth_tools_cross_bridge_and_discovery() {
    let state = Fixture::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let google_origin = format!("http://{}", listener.local_addr().unwrap());
    let google_app = Router::new()
        .route("/v1/interactions", post(answer))
        .with_state(state.clone());
    let _google_upstream = Guard(tokio::spawn(async move {
        axum::serve(listener, google_app).await.unwrap()
    }));

    // Second synthetic upstream speaking Chat Completions, Responses, and Messages
    // to prove cross-protocol bridging + reasoning-token accounting + mid-stream error frame.
    let cross_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let cross_calls_ref = cross_calls.clone();
    let cross_app = Router::new()
        .route(
            "/v1/chat/completions",
            post({
                let cross_calls = cross_calls_ref.clone();
                move |Json(req): Json<Value>| {
                    let cross_calls = cross_calls.clone();
                    async move {
                        let prompt = req["messages"]
                            .as_array()
                            .unwrap()
                            .last()
                            .unwrap()["content"]
                            .as_str()
                            .unwrap_or("");
                        cross_calls.lock().unwrap().push(format!("chat:{prompt}"));
                        if prompt == "fail-midstream" {
                            let body = concat!(
                                "data: {\"id\":\"c_err\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
                                "data: {\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"boom\"}}\n\n"
                            );
                            return ([("content-type", "text/event-stream")], body).into_response();
                        }
                        if req["stream"] == true {
                            let body = concat!(
                                "data: {\"id\":\"c_ok\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                                "data: {\"id\":\"c_ok\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":9,\"total_tokens\":19,\"completion_tokens_details\":{\"reasoning_tokens\":6}}}\n\n",
                                "data: [DONE]\n\n"
                            );
                            return ([("content-type", "text/event-stream")], body).into_response();
                        }
                        Json(json!({
                            "id":"c_json","object":"chat.completion","created":1,"model":"fixture-model",
                            "choices":[{"index":0,"message":{"role":"assistant","content":"{\"ok\":true}"},"finish_reason":"stop"}],
                            "usage":{"prompt_tokens":10,"completion_tokens":9,"total_tokens":19,"completion_tokens_details":{"reasoning_tokens":6}}
                        })).into_response()
                    }
                }
            }),
        )
        .route(
            "/v1/responses",
            post({
                let cross_calls = cross_calls_ref.clone();
                move |Json(req): Json<Value>| {
                    let cross_calls = cross_calls.clone();
                    async move {
                        cross_calls.lock().unwrap().push("responses".into());
                        assert_eq!(req["store"], false);
                        let wire = json!({
                            "id":"resp_up","object":"response","created_at":1,"model":"fixture-model","status":"completed","metadata":null,
                            "output":[{"id":"msg_r","type":"message","role":"assistant","status":"completed",
                                "content":[{"type":"output_text","text":"from-responses","annotations":[],"logprobs":[]}]}],
                            "usage":{"input_tokens":8,"output_tokens":7,"total_tokens":15,
                                "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},
                                "output_tokens_details":{"reasoning_tokens":4}}
                        });
                        if req["stream"] == true {
                            ([("content-type", "text/event-stream")], crate::responses_wire::response_stream(wire)).into_response()
                        } else {
                            Json(wire).into_response()
                        }
                    }
                }
            }),
        )
        .route(
            "/v1/messages",
            post(move |Json(req): Json<Value>| {
                let cross_calls = cross_calls_ref.clone();
                async move {
                    cross_calls.lock().unwrap().push("messages".into());
                    let msg = json!({
                        "id":"msg_up","type":"message","role":"assistant","model":req["model"],
                        "content":[{"type":"text","text":"from-messages"}],
                        "stop_reason":"end_turn","stop_sequence":null,
                        "usage":{"input_tokens":5,"output_tokens":6}
                    });
                    if req["stream"] == true {
                        ([("content-type", "text/event-stream")], crate::messages_wire::native_stream_body(&msg)).into_response()
                    } else {
                        Json(msg).into_response()
                    }
                }
            }),
        );
    let cross_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cross_origin = format!("http://{}", cross_listener.local_addr().unwrap());
    let _cross_upstream = Guard(tokio::spawn(async move {
        axum::serve(cross_listener, cross_app).await.unwrap()
    }));

    let binding = &google_bindings()[0];
    let mut g_provider = binding.provider();
    g_provider.origin = TrustedOrigin::parse(&google_origin).unwrap();
    let mut g_endpoint = binding.endpoint();
    g_endpoint.target.origin = g_provider.origin.clone();
    let g_route = binding.route();

    // Add synthetic fixture provider + Chat/Responses/Messages bridging endpoints pointed at `cross_upstream`.
    let cross_trusted = TrustedOrigin::parse(&cross_origin).unwrap();
    let cross_provider = morphiecore::provider::ProviderDefinition {
        id: morphiecore::provider::ProviderId::new("cross-fixture").unwrap(),
        origin: cross_trusted.clone(),
        endpoints: [
            (
                morphiecore::provider::ProviderOperation::ChatCompletions,
                morphiecore::provider::ProviderEndpoint {
                    suffix: morphiecore::provider::EndpointPath::new("/v1/chat/completions")
                        .unwrap(),
                    path: morphiecore::provider::EndpointPath::new("/v1/chat/completions").unwrap(),
                    auth: None,
                },
            ),
            (
                morphiecore::provider::ProviderOperation::Responses,
                morphiecore::provider::ProviderEndpoint {
                    suffix: morphiecore::provider::EndpointPath::new("/v1/responses").unwrap(),
                    path: morphiecore::provider::EndpointPath::new("/v1/responses").unwrap(),
                    auth: None,
                },
            ),
            (
                morphiecore::provider::ProviderOperation::Messages,
                morphiecore::provider::ProviderEndpoint {
                    suffix: morphiecore::provider::EndpointPath::new("/v1/messages").unwrap(),
                    path: morphiecore::provider::EndpointPath::new("/v1/messages").unwrap(),
                    auth: None,
                },
            ),
        ]
        .into(),
        auth: morphiecore::provider::AuthScheme::Bearer,
    };
    let msg_binding = &topology::catalog::messages_bindings()[0];
    let mut providers = vec![g_provider, cross_provider.clone()];
    let mut endpoints = vec![g_endpoint.clone()];
    let mut routes = vec![g_route];
    let mut models = vec![binding.public_model()];
    let mut canonicals = vec![binding.canonical_model()];

    let mut add_bridge =
        |ep_id: &str,
         model_id: &str,
         protocol: topology::GenerationProtocol,
         path: &str,
         repr: morphiecore::lowering::target::TargetContract| {
            let ep_id = topology::EndpointId::new(ep_id).unwrap();
            let route_id = topology::RouteId::new(&format!("route-{model_id}")).unwrap();
            let can_id = topology::ModelId::new(&format!("can-{model_id}")).unwrap();
            let model_id = topology::ModelId::new(model_id).unwrap();
            let disp = repr.dispositions().clone();
            canonicals.push(topology::CanonicalModel {
                id: can_id.clone(),
                contract: disp.clone(),
            });
            let mut ep = g_endpoint.clone();
            ep.id = ep_id.clone();
            ep.provider = cross_provider.id.clone();
            ep.protocol = protocol;
            ep.canonical_model = can_id.clone();
            ep.target.origin = cross_trusted.clone();
            ep.target.path = morphiecore::provider::EndpointPath::new(path).unwrap();
            ep.representation = repr;
            endpoints.push(ep);
            routes.push(topology::Route {
                id: route_id.clone(),
                endpoints: vec![ep_id],
                policy: topology::RoutePolicy::default(),
            });
            models.push(topology::PublicModel::new(model_id, can_id, route_id, disp));
        };
    add_bridge(
        "fixture-chat",
        "bridge-chat",
        topology::GenerationProtocol::OpenAiChat,
        "/v1/chat/completions",
        morphiecore::protocol::openai::TargetContract::full().into(),
    );
    add_bridge(
        "fixture-responses",
        "bridge-responses",
        topology::GenerationProtocol::OpenAiResponses,
        "/v1/responses",
        morphiecore::protocol::openai::TargetContract {
            replay_origin: Some(
                morphiecore::semantic::value::ReplayOrigin::new("fixture").unwrap(),
            ),
            ..morphiecore::protocol::openai::TargetContract::full()
        }
        .into(),
    );
    add_bridge(
        "fixture-messages-ep",
        "bridge-messages",
        topology::GenerationProtocol::AnthropicMessages,
        "/v1/messages",
        msg_binding.endpoint().representation,
    );
    let _ = (&mut providers, &mut canonicals);

    let topology = topology::compile(providers, endpoints, routes, models, canonicals)
        .unwrap()
        .with_model_metadata([
            (g_endpoint.canonical_model.clone(), binding.metadata()),
            (
                topology::ModelId::new("can-bridge-chat").unwrap(),
                binding.metadata(),
            ),
            (
                topology::ModelId::new("can-bridge-responses").unwrap(),
                binding.metadata(),
            ),
            (
                topology::ModelId::new("can-bridge-messages").unwrap(),
                binding.metadata(),
            ),
        ])
        .unwrap();

    let gateway = Gateway::new(
        topology,
        morphiecore::gateway::TaskEntries {
            generation: vec![
                Entry {
                    model: binding.model.into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: g_endpoint.id.clone(),
                },
                Entry {
                    model: binding.model.into(),
                    protocol: ClientProtocol::Chat,
                    endpoint: g_endpoint.id.clone(),
                },
                Entry {
                    model: "bridge-chat".into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: topology::EndpointId::new("fixture-chat").unwrap(),
                },
                Entry {
                    model: "bridge-responses".into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: topology::EndpointId::new("fixture-responses").unwrap(),
                },
                Entry {
                    model: "bridge-messages".into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: topology::EndpointId::new("fixture-messages-ep").unwrap(),
                },
            ],
            ..Default::default()
        },
        BTreeMap::from([
            (
                binding.credential(),
                Arc::new(SecretMaterial::new("synthetic-upstream").unwrap()),
            ),
            (
                morphiecore::provider::CredentialBindingId::new("fixture-key").unwrap(),
                Arc::new(SecretMaterial::new("synthetic-upstream").unwrap()),
            ),
        ]),
        BTreeMap::from([(
            "fixture-agent".into(),
            SecretMaterial::new(super::support::CLIENT_KEY).unwrap(),
        )]),
        Limits::default(),
        None,
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _gateway = Guard(tokio::spawn(async move {
        gateway
            .serve(listener, std::future::pending())
            .await
            .unwrap()
    }));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // 1. Auth & 401-before-400 ordering + Interactions error envelope.
    for (method, path) in [
        ("GET", "/v1beta/interactions/int_1"),
        ("DELETE", "/v1beta/interactions/int_1"),
        ("POST", "/v1beta/interactions/int_1/cancel"),
    ] {
        let req = match method {
            "GET" => client.get(format!("{base}{path}")),
            "DELETE" => client.delete(format!("{base}{path}")),
            _ => client.post(format!("{base}{path}")),
        };
        let unauth = req.send().await.unwrap();
        assert_eq!(unauth.status(), 401);
        let body: Value = unauth.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unauthorized");
    }

    // Duplicate x-goog-api-key and conflicting credentials reject with 401 Interactions envelope.
    let dup = client
        .post(format!("{base}/v1beta/interactions"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .json(&json!({"model": binding.model, "input": "plain"}))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 401);
    let conflict = client
        .post(format!("{base}/v1beta/interactions"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .bearer_auth(super::support::CLIENT_KEY)
        .json(&json!({"model": binding.model, "input": "plain"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 401);

    // 2. Stateful freeze (0 upstream calls) via POST body fields and resource routes.
    for payload in [
        json!({"model": binding.model, "input": "plain", "store": true}),
        json!({"model": binding.model, "input": "plain", "previous_interaction_id": "int_prev"}),
        json!({"model": binding.model, "input": "plain", "background": true}),
        json!({"model": binding.model, "input": "plain", "continuation_token": "tok_1"}),
    ] {
        let resp = client
            .post(format!("{base}/v1beta/interactions"))
            .header("x-goog-api-key", super::support::CLIENT_KEY)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let err: Value = resp.json().await.unwrap();
        assert_eq!(err["error"]["code"], "stateful_api_disabled");
    }
    for (method, path) in [
        ("GET", "/v1beta/interactions/int_1"),
        ("DELETE", "/v1beta/interactions/int_1"),
        ("POST", "/v1beta/interactions/int_1/cancel"),
    ] {
        let req = match method {
            "GET" => client.get(format!("{base}{path}")),
            "DELETE" => client.delete(format!("{base}{path}")),
            _ => client.post(format!("{base}{path}")),
        };
        let resp = req
            .header("x-goog-api-key", super::support::CLIENT_KEY)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let err: Value = resp.json().await.unwrap();
        assert_eq!(err["error"]["code"], "stateful_api_disabled");
    }

    // 3. Pre-dispatch rejections (hosted tools, agent, webhook_config, safety_settings, duplicate keys).
    for bad in [
        r#"{"model":"gemini-4-carbon","input":"plain","tools":[{"type":"google_search"}]}"#,
        r#"{"model":"gemini-4-carbon","input":"plain","agent":"deep-research"}"#,
        r#"{"model":"gemini-4-carbon","input":"plain","webhook_config":{"uris":["https://example.invalid"]}}"#,
        r#"{"model":"gemini-4-carbon","input":"plain","safety_settings":[{"category":"HARM_CATEGORY_HATE_SPEECH","threshold":"BLOCK_LOW_AND_ABOVE"}]}"#,
        r#"{"model":"gemini-4-carbon","model":"gemini-4-carbon","input":"plain"}"#,
    ] {
        let resp = client
            .post(format!("{base}/v1beta/interactions"))
            .header("x-goog-api-key", super::support::CLIENT_KEY)
            .header("content-type", "application/json")
            .body(bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "{bad}");
        let err: Value = resp.json().await.unwrap();
        assert_eq!(err["error"]["code"], "invalid_request");
    }
    assert_eq!(state.seen.lock().unwrap().len(), 0);

    // 4. Stateless JSON multi-turn tool call + sealed thought signature replay + SSE completion.
    let tool_req = json!({
        "model": binding.model,
        "input": [{"type":"user_input","content":[{"type":"text","text":"Read."}]}],
        "store": false,
        "tools": [{"type":"function","name":"read","parameters":{"type":"object","properties":{}}}]
    });
    let turn1 = client
        .post(format!("{base}/v1beta/interactions"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .json(&tool_req)
        .send()
        .await
        .unwrap();
    let turn1_status = turn1.status();
    let turn1: Value = turn1.json().await.unwrap();
    assert_eq!(turn1_status, 200, "turn1 failed: {turn1}");
    assert!(turn1["id"].as_str().unwrap().starts_with("int_"));
    assert!(turn1["created"].as_str().unwrap().ends_with('Z'));
    assert_eq!(turn1["status"], "requires_action");
    assert_eq!(turn1["usage"]["total_input_tokens"], 10);
    assert_eq!(turn1["usage"]["total_output_tokens"], 5);
    assert_eq!(turn1["usage"]["total_tokens"], 15);
    let steps1 = turn1["steps"].as_array().unwrap();
    assert_eq!(steps1[0]["type"], "thought");
    assert!(steps1[0]["signature"].as_str().unwrap().starts_with("mc1."));
    assert!(
        !steps1[0]["signature"]
            .as_str()
            .unwrap()
            .contains("synthetic-thought")
    );
    assert_eq!(steps1[1]["type"], "function_call");

    // Turn 2: Replay `steps` + `function_result`, request SSE via Bearer.
    let mut turn2_input =
        vec![json!({"type":"user_input","content":[{"type":"text","text":"Read."}]})];
    turn2_input.extend(steps1.iter().cloned());
    turn2_input.push(json!({"type":"function_result","call_id":"c1","name":"read","result":"ok"}));
    let turn2_req = json!({
        "model": binding.model,
        "stream": true,
        "store": null,
        "tools": [{"type":"function","name":"read","parameters":{"type":"object","properties":{}}}],
        "input": turn2_input
    });
    let turn2 = client
        .post(format!("{base}/v1beta/interactions"))
        .bearer_auth(super::support::CLIENT_KEY)
        .json(&turn2_req)
        .send()
        .await
        .unwrap();
    assert_eq!(turn2.status(), 200);
    let sse_wire = turn2.text().await.unwrap();
    assert!(sse_wire.contains("event: interaction.created"));
    assert!(sse_wire.contains("event: step.start"));
    assert!(sse_wire.contains("event: step.delta"));
    assert!(sse_wire.contains("event: step.stop"));
    assert!(sse_wire.contains("event: interaction.completed"));
    assert!(sse_wire.contains("done"));

    // 5. Cross-protocol bridging (Chat JSON + structured JSON Schema, Chat SSE + midstream failure, Responses, Messages).
    let chat_json = client
        .post(format!("{base}/v1beta/interactions"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .json(&json!({
            "model":"bridge-chat",
            "input":"json-schema",
            "response_format":{"type":"text","mime_type":"application/json","schema":{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}}
        }))
        .send()
        .await
        .unwrap();
    let status = chat_json.status();
    let chat_json: Value = chat_json.json().await.unwrap();
    assert_eq!(status, 200, "chat_json unexpected status: {chat_json}");
    assert_eq!(chat_json["status"], "completed");
    // OpenAI output=9 (including reasoning=6) -> Interactions visible output=3, thoughts=6, total=19.
    assert_eq!(chat_json["usage"]["total_input_tokens"], 10);
    assert_eq!(chat_json["usage"]["total_output_tokens"], 3);
    assert_eq!(chat_json["usage"]["total_thought_tokens"], 6);
    assert_eq!(chat_json["usage"]["total_tokens"], 19);

    let chat_fail = client
        .post(format!("{base}/v1beta/interactions"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .json(&json!({"model":"bridge-chat","input":"fail-midstream","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_fail.status(), 200);
    let chat_fail_wire = chat_fail.text().await.unwrap();
    assert!(morphiecore_test_support::sse_terminal::error_terminated(
        chat_fail_wire.as_bytes()
    ));
    assert!(chat_fail_wire.contains("event: error"));
    assert!(chat_fail_wire.contains("\"event_type\":\"error\""));
    assert!(!chat_fail_wire.contains("interaction.completed"));

    for (model_id, expected_text) in [
        ("bridge-responses", "from-responses"),
        ("bridge-messages", "from-messages"),
    ] {
        let resp = client
            .post(format!("{base}/v1beta/interactions"))
            .header("x-goog-api-key", super::support::CLIENT_KEY)
            .json(&json!({"model": model_id, "input": "hello"}))
            .send()
            .await
            .unwrap();
        let resp_status = resp.status();
        let body: Value = resp.json().await.unwrap();
        assert_eq!(resp_status, 200, "{model_id} failed: {body}");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["steps"][0]["content"][0]["text"], expected_text);
    }

    // 6. Discovery & capabilities include `interactions` and prefer it for native Gemini binding.
    let models_view: Value = client
        .get(format!("{base}/v1/morphiecore/models"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let native = models_view["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == binding.model)
        .unwrap();
    assert_eq!(native["preferred_interface"]["state"], "assessed");
    assert_eq!(native["preferred_interface"]["protocol"], "interactions");

    let caps: Value = client
        .get(format!("{base}/v1/morphiecore/capabilities"))
        .header("x-goog-api-key", super::support::CLIENT_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        caps["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["model"] == binding.model
                && entry["protocol"] == "interactions"
                && entry["history"] == json!([{"feature":"generation.delivered_projection","domain":"experimental_stored_response","treatment":"rejected"}]))
    );
}
