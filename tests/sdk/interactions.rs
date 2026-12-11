//! Pinned `google-genai==2.33.0` Interactions SDK against real Router + synthetic Provider.
use super::{ServerGuard, child_process};
use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use morphiecore::{
    gateway::{Entry, Gateway, Limits},
    protocol::ClientProtocol,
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

#[derive(Clone, Default)]
struct UpstreamState(Arc<Mutex<Vec<Value>>>);

async fn mock_interactions_upstream(
    State(state): State<UpstreamState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(headers["x-goog-api-key"], "synthetic-upstream");
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert!(body.get("previous_interaction_id").is_none());
    state.0.lock().unwrap().push(body.clone());

    let inputs = body["input"].as_array().unwrap();
    let is_replay = inputs.iter().any(|i| i["type"] == "function_result");
    let first_text = inputs[0]["content"][0]["text"].as_str().unwrap_or("");
    let is_plain = first_text == "plain";

    let mut events = vec![
        json!({"event_type":"interaction.created","interaction":{"object":"interaction","model":"gemini-4-carbon"}}),
        json!({"event_type":"interaction.status_update","status":"in_progress"}),
    ];
    let status = if is_plain || is_replay {
        if is_replay {
            assert_eq!(
                inputs[1],
                json!({"type":"thought","summary":[{"type":"text","text":"Plan"}],"signature":"synthetic-thought"})
            );
            assert!(
                inputs.iter().any(|i| i
                    == &json!({"type":"function_call","id":"c1","name":"read","arguments":{}}))
            );
        }
        events.extend([
            json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"done"}}),
            json!({"event_type":"step.stop","index":0}),
        ]);
        "completed"
    } else {
        events.extend([
            json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Plan"}}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"synthetic-thought"}}),
            json!({"event_type":"step.stop","index":0}),
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"c1","name":"read","arguments":{}}}),
            json!({"event_type":"step.stop","index":1}),
        ]);
        "requires_action"
    };

    events.push(json!({
        "event_type":"interaction.completed",
        "interaction":{
            "status":status,
            "usage":{"total_input_tokens":10,"total_output_tokens":5,"total_thought_tokens":0,"total_cached_tokens":0,"total_tokens":15}
        }
    }));
    let wire = events
        .iter()
        .map(|e| {
            format!(
                "event: {}\ndata: {e}\n\n",
                e["event_type"].as_str().unwrap()
            )
        })
        .collect::<String>()
        + "event: done\ndata: [DONE]\n\n";
    ([("content-type", "text/event-stream")], wire).into_response()
}

#[tokio::test]
#[ignore = "requires pinned google-genai SDK; loopback Router + synthetic Interactions Provider"]
async fn sdk_google_genai_interactions_loop() {
    let upstream_state = UpstreamState::default();
    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_origin = format!("http://{}", up_listener.local_addr().unwrap());
    let chat_state = upstream_state.clone();
    let up_app = Router::new()
        .route("/v1/interactions", post(mock_interactions_upstream))
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let state = chat_state.clone();
                async move {
                    assert_eq!(body["response_format"]["type"], "json_schema");
                    assert_eq!(
                        body["response_format"]["json_schema"]["schema"]["properties"]["answer"]
                            ["type"],
                        "string"
                    );
                    state.0.lock().unwrap().push(body);
                    Json(json!({
                        "id":"c_struct","object":"chat.completion","created":1,"model":"structured-model",
                        "choices":[{"index":0,"message":{"role":"assistant","content":"{\"answer\":\"ok\"}"},"finish_reason":"stop"}],
                        "usage":{"prompt_tokens":8,"completion_tokens":4,"total_tokens":12}
                    }))
                }
            }),
        )
        .with_state(upstream_state.clone());
    let up_task = tokio::spawn(async move { axum::serve(up_listener, up_app).await.unwrap() });
    let _up_guard = ServerGuard(up_task.abort_handle());

    let binding = &google_bindings()[0];
    let mut provider = binding.provider();
    provider.origin = TrustedOrigin::parse(&up_origin).unwrap();
    let mut endpoint = binding.endpoint();
    endpoint.target.origin = provider.origin.clone();

    let chat_provider = morphiecore::provider::ProviderDefinition {
        id: morphiecore::provider::ProviderId::new("chat-structured").unwrap(),
        origin: provider.origin.clone(),
        endpoints: [(
            morphiecore::provider::ProviderOperation::ChatCompletions,
            morphiecore::provider::ProviderEndpoint {
                suffix: morphiecore::provider::EndpointPath::new("/v1/chat/completions").unwrap(),
                path: morphiecore::provider::EndpointPath::new("/v1/chat/completions").unwrap(),
                auth: None,
            },
        )]
        .into(),
        auth: morphiecore::provider::AuthScheme::Bearer,
    };
    let chat_repr: morphiecore::lowering::target::TargetContract =
        morphiecore::protocol::openai::TargetContract::full().into();
    let chat_disp = chat_repr.dispositions().clone();
    let chat_can = topology::ModelId::new("can-structured").unwrap();
    let chat_ep_id = topology::EndpointId::new("ep-structured").unwrap();
    let chat_route_id = topology::RouteId::new("route-structured").unwrap();
    let chat_model_id = topology::ModelId::new("structured-model").unwrap();
    let mut chat_ep = endpoint.clone();
    chat_ep.id = chat_ep_id.clone();
    chat_ep.provider = chat_provider.id.clone();
    chat_ep.protocol = topology::GenerationProtocol::OpenAiChat;
    chat_ep.canonical_model = chat_can.clone();
    chat_ep.target.path = morphiecore::provider::EndpointPath::new("/v1/chat/completions").unwrap();
    chat_ep.representation = chat_repr;

    let topology = topology::compile(
        vec![provider, chat_provider],
        vec![endpoint.clone(), chat_ep],
        vec![
            binding.route(),
            topology::Route {
                id: chat_route_id.clone(),
                endpoints: vec![chat_ep_id.clone()],
                policy: topology::RoutePolicy::default(),
            },
        ],
        vec![
            binding.public_model(),
            topology::PublicModel::new(
                chat_model_id,
                chat_can.clone(),
                chat_route_id,
                chat_disp.clone(),
            ),
        ],
        vec![
            binding.canonical_model(),
            topology::CanonicalModel {
                id: chat_can.clone(),
                contract: chat_disp,
            },
        ],
    )
    .unwrap()
    .with_model_metadata([
        (endpoint.canonical_model.clone(), binding.metadata()),
        (chat_can, binding.metadata()),
    ])
    .unwrap();

    let gateway = Gateway::new(
        topology,
        morphiecore::gateway::TaskEntries {
            generation: vec![
                Entry {
                    model: binding.model.into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: endpoint.id.clone(),
                },
                Entry {
                    model: "structured-model".into(),
                    protocol: ClientProtocol::Interactions,
                    endpoint: chat_ep_id,
                },
            ],
            ..Default::default()
        },
        BTreeMap::from([(
            binding.credential(),
            Arc::new(SecretMaterial::new("synthetic-upstream").unwrap()),
        )]),
        BTreeMap::from([(
            "fixture-agent".into(),
            SecretMaterial::new("synthetic-gateway-client-token-0001").unwrap(),
        )]),
        Limits::default(),
        None,
    )
    .unwrap();

    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gw_listener.local_addr().unwrap());
    let gw_task = tokio::spawn(async move {
        gateway
            .serve(gw_listener, std::future::pending())
            .await
            .unwrap()
    });
    let _gw_guard = ServerGuard(gw_task.abort_handle());

    let home = tempfile::tempdir().unwrap();
    let mut command = super::isolated_sdk_python(home.path());
    command.args([
        "tests/sdk/interactions_loop.py",
        &gw_base,
        binding.model,
        "structured-model",
    ]);
    let output = child_process::run(&mut command, b"", Duration::from_secs(30), 16 << 10)
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "google-genai SDK loopback failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["sig_prefix"], "mc1.");
    // Only the 5 non-stateful requests reached upstream (plain JSON, plain SSE, turn1, turn2, structured).
    assert_eq!(upstream_state.0.lock().unwrap().len(), 5);
}
