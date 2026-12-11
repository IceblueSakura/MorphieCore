//! Catalog-backed Chat/Responses Router fixture; protocol wire oracles stay separate.
mod chat;
mod ordinary;
mod responses;
use crate::morphiecore::{
    gateway::{Entry, Gateway, Limits, TaskEntries},
    protocol::openai::GenerationApi,
    provider::{SecretMaterial, TrustedOrigin},
    topology::{self, GenerationProtocol, catalog},
};
use axum::{
    Json, Router, body::Body, extract::State, http::HeaderMap, response::Response, routing::post,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

pub const CLIENT_KEY: &str = "synthetic-tool-history-client-0001";
pub const RESULT: &str = "{\"error\":\"synthetic lookup unavailable\",\"label\":\"cedar-71\"}";
pub struct Fixture {
    pub base: String,
    pub seen: Arc<Mutex<Vec<Value>>>,
    pub recovery: Option<Arc<crate::credential_recovery::Recovery>>,
    pub gateway: Gateway,
    #[allow(dead_code)] // The gateway target owns lifecycle-control assertions.
    pub control: Arc<Control>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _store: Option<tempfile::TempDir>,
}
#[derive(Default)]
pub struct Control {
    pub release: tokio::sync::Notify,
    pub dropped: tokio::sync::Notify,
}
struct DropSignal(Arc<Control>);
impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.dropped.notify_one();
    }
}
#[derive(Clone)]
struct StateData {
    profile: GenerationApi,
    ordinary: Option<GenerationProtocol>,
    thinking_off: bool,
    seen: Arc<Mutex<Vec<Value>>>,
    control: Arc<Control>,
    recovery: Option<Arc<crate::credential_recovery::Recovery>>,
}
impl Fixture {
    pub async fn stop_and_flush(&mut self) {
        self.gateway.shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.tasks[0])
            .await
            .expect("test listener drains before diagnostics shutdown")
            .unwrap();
        self.gateway.shutdown_diagnostics().await;
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
fn snapshot(profile: GenerationApi, turn: usize, reasoning: bool, batch: bool) -> Value {
    match profile {
        GenerationApi::Chat => chat::snapshot(turn, reasoning),
        GenerationApi::Responses if batch => responses::batch_snapshot(turn),
        GenerationApi::Responses => responses::snapshot(turn),
    }
}
fn events(profile: GenerationApi, turn: usize, reasoning: bool, batch: bool) -> Vec<Value> {
    match profile {
        GenerationApi::Chat => chat::events(turn, reasoning),
        GenerationApi::Responses if batch => responses::batch_events(turn),
        GenerationApi::Responses => responses::events(turn),
    }
}
async fn answer(
    State(StateData {
        profile,
        ordinary,
        thinking_off,
        seen,
        control,
        recovery,
    }): State<StateData>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(target) = ordinary {
        let mut seen = seen.lock().unwrap();
        assert!(seen.len() < 18, "extra ordinary upstream request");
        let turn = ordinary::assert_request(target, &headers, &body);
        assert_eq!(
            turn,
            seen.len() % 3 + 1,
            "independent call/result/recall sequence"
        );
        let source = &body[if target == GenerationProtocol::OpenAiResponses {
            "input"
        } else {
            "messages"
        }][0]["content"];
        let source = source
            .as_str()
            .or_else(|| source[0]["text"].as_str())
            .unwrap();
        assert_eq!(
            source,
            match seen.len() {
                0..6 => "ordinary-chat",
                6..12 => "ordinary-responses",
                _ => "ordinary-messages",
            }
        );
        seen.push(body.clone());
        return ordinary::answer(target, turn, body["stream"] == true);
    }
    let secret = headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    if recovery.is_none() {
        assert!(matches!(
            secret,
            "synthetic-tool-history-upstream" | "synthetic-tool-history-secondary"
        ));
    }
    for field in [
        "temperature",
        "top_p",
        "parallel_tool_calls",
        "top_logprobs",
    ] {
        assert!(body.get(field).is_none(), "unexpected {field}");
    }
    let turn = match profile {
        GenerationApi::Chat => chat::assert_request(&body, thinking_off),
        GenerationApi::Responses => responses::assert_request(&body),
    };
    let chat = profile == GenerationApi::Chat;
    let history = body[if chat { "messages" } else { "input" }]
        .as_array()
        .unwrap();
    seen.lock().unwrap().push(body.clone());
    if let Some(recovery) = &recovery
        && let Some(failure) = recovery.observe(turn, secret, &headers)
    {
        return failure;
    }
    let reasoning = history[0]["content"] == "reasoning";
    let mode = history[0]["content"]
        .as_str()
        .or_else(|| history[0]["content"][0]["text"].as_str())
        .unwrap();
    let incomplete = !chat && mode == "incomplete" && turn == 1;
    let stream = body["stream"] == true;
    let bytes = if stream {
        let mut bytes = Vec::new();
        for mut event in events(profile, turn, reasoning, mode == "batch") {
            if incomplete {
                if event["type"] == "response.output_item.done"
                    && event["item"]["type"] == "reasoning"
                {
                    event["item"]["status"] = serde_json::json!("incomplete");
                }
                if event["type"] == "response.completed" {
                    event["type"] = serde_json::json!("response.incomplete");
                    responses::make_incomplete(&mut event["response"]);
                }
            }
            if matches!(mode, "cut" | "cancel")
                && (event["type"] == "response.completed"
                    || event["choices"][0]["finish_reason"].is_string())
            {
                break;
            }
            bytes.extend_from_slice(format!("data: {event}\n\n").as_bytes());
        }
        if chat && !matches!(history[0]["content"].as_str(), Some("cut" | "cancel")) {
            bytes.extend_from_slice(b"data: [DONE]\n\n");
        }
        bytes
    } else {
        let mut value = snapshot(profile, turn, reasoning, mode == "batch");
        if incomplete {
            responses::make_incomplete(&mut value);
        }
        serde_json::to_vec(&value).unwrap()
    };
    if matches!(mode, "hold" | "cut" | "cancel" | "terminal-cut") {
        let cut = matches!(mode, "cut" | "terminal-cut");
        let stream = futures_util::stream::unfold(
            (0, DropSignal(control), bytes, cut),
            |(phase, guard, bytes, cut)| async move {
                match phase {
                    0 => Some((
                        Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&bytes)),
                        (1, guard, bytes, cut),
                    )),
                    1 => {
                        guard.0.release.notified().await;
                        if cut {
                            Some((
                                Err(std::io::Error::other("synthetic disconnect")),
                                (2, guard, bytes, cut),
                            ))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            },
        );
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    Response::builder()
        .header(
            "content-type",
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(Body::from_stream(futures_util::stream::iter(
            bytes
                .chunks(13)
                .map(|b| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(b)))
                .collect::<Vec<_>>(),
        )))
        .unwrap()
}
pub async fn start(profile: GenerationApi, fallback: bool) -> Fixture {
    start_with_recovery(profile, fallback, false, false, None, None).await
}

pub async fn start_with_diagnostics(
    profile: GenerationApi,
    fallback: bool,
    log_file: &std::path::Path,
) -> Fixture {
    start_with_recovery(profile, fallback, false, false, None, Some(log_file)).await
}

#[allow(dead_code)] // The explicit SDK gate owns the connected nine-direction exit.
pub async fn start_ordinary(target: GenerationProtocol) -> Fixture {
    start_with_recovery(GenerationApi::Chat, false, false, false, Some(target), None).await
}

pub async fn start_recovery() -> Fixture {
    start_with_recovery(GenerationApi::Chat, false, true, false, None, None).await
}

#[allow(dead_code)] // Only the Router target exercises required-history rejection.
pub async fn start_required_history() -> Fixture {
    start_with_recovery(GenerationApi::Chat, false, false, true, None, None).await
}

async fn start_with_recovery(
    profile: GenerationApi,
    fallback: bool,
    recover: bool,
    required_history: bool,
    ordinary: Option<GenerationProtocol>,
    diagnostics: Option<&std::path::Path>,
) -> Fixture {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let control = Arc::new(Control::default());
    let recovery = recover.then(|| Arc::new(crate::credential_recovery::Recovery::default()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin =
        TrustedOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = if let Some(target) = ordinary {
        Router::new().route(
            match target {
                GenerationProtocol::OpenAiChat => "/compatible-mode/v1/chat/completions",
                GenerationProtocol::OpenAiResponses => "/v1/responses",
                GenerationProtocol::AnthropicMessages => "/inference/go/anthropic/v1/messages",
                _ => unreachable!(),
            },
            post(answer),
        )
    } else {
        Router::new()
            .route("/compatible-mode/v1/chat/completions", post(answer))
            .route("/v1/responses", post(answer))
    }
    .with_state(StateData {
        profile,
        ordinary,
        thinking_off: required_history,
        seen: seen.clone(),
        control: control.clone(),
        recovery: recovery.clone(),
    });
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let catalog = catalog::default_topology().unwrap();
    let mut endpoints = Vec::new();
    let mut entries = Vec::new();
    let mut credentials = BTreeMap::new();
    let (label, id) = match ordinary {
        Some(GenerationProtocol::AnthropicMessages) => {
            ("claude-haiku-5-5", "opencode-go-haiku-messages")
        }
        Some(GenerationProtocol::OpenAiResponses) => ("gpt-6-luna", "openai-luna-responses"),
        _ => match profile {
            GenerationApi::Chat => ("qwen3.8-flash", "dashscope-flash-chat"),
            GenerationApi::Responses => ("gpt-6-luna", "openai-luna-responses"),
        },
    };
    let mut endpoint = catalog
        .endpoint(&topology::EndpointId::new(id).unwrap())
        .unwrap()
        .clone();
    let mut provider = catalog.endpoint_provider(&endpoint).unwrap().clone();
    provider.origin = origin.clone();
    endpoint.target.origin = origin.clone();
    // The generic synthetic fixture can return either shape, independently of
    // the real binding's declared thinking-output contract.
    if required_history {
        endpoint
            .representation
            .openai_mut()
            .unwrap()
            .reasoning_history =
            Some(crate::morphiecore::protocol::reasoning::ReasoningHistory::RequiredWithTools);
    }
    let public = catalog.model(label).unwrap().clone();
    let mut route = catalog.route(&public.route).unwrap().clone();
    route.endpoints = vec![endpoint.id.clone()];
    if fallback {
        let mut secondary = endpoint.clone();
        secondary.id = topology::EndpointId::new(&format!("{id}-secondary")).unwrap();
        secondary.credential =
            crate::morphiecore::provider::CredentialBindingId::new(&format!("{id}-secondary-key"))
                .unwrap();
        route.endpoints.push(secondary.id.clone());
        entries.push(Entry {
            model: label.into(),
            protocol: profile.into(),
            endpoint: secondary.id.clone(),
        });
        credentials.insert(
            secondary.credential.clone(),
            Arc::new(SecretMaterial::new("synthetic-tool-history-secondary").unwrap()),
        );
        endpoints.push(secondary);
    }
    let canonical = topology::CanonicalModel {
        id: public.canonical_model.clone(),
        contract: public.contract.clone(),
    };
    entries.push(Entry {
        model: label.into(),
        protocol: profile.into(),
        endpoint: endpoint.id.clone(),
    });
    if ordinary.is_some() {
        entries = [
            crate::morphiecore::protocol::ClientProtocol::Chat,
            crate::morphiecore::protocol::ClientProtocol::Responses,
            crate::morphiecore::protocol::ClientProtocol::Messages,
        ]
        .into_iter()
        .map(|protocol| Entry {
            model: label.into(),
            protocol,
            endpoint: endpoint.id.clone(),
        })
        .collect();
    }
    credentials.insert(
        endpoint.credential.clone(),
        Arc::new(SecretMaterial::new("synthetic-tool-history-upstream").unwrap()),
    );
    endpoints.push(endpoint);
    let metadata = [(
        public.id.clone(),
        topology::ModelMetadata::new(1, "Synthetic tool history").unwrap(),
    )];
    let (credentials, store) = if recover {
        let prefix = match profile {
            GenerationApi::Chat => "/compatible-mode/v1",
            GenerationApi::Responses => "/v1",
        };
        let (accounts, store) = crate::credential_recovery::accounts(
            provider.id.as_str(),
            &format!("{}{prefix}", provider.origin.as_str()),
        );
        let primary = endpoints.last_mut().unwrap();
        primary.credential = accounts.provider(provider.id.as_str())[0].binding_id();
        let mut secondary = primary.clone();
        secondary.id = topology::EndpointId::new(&format!("{id}-backup")).unwrap();
        secondary.credential = accounts.provider(provider.id.as_str())[1].binding_id();
        route.endpoints.push(secondary.id.clone());
        entries.push(Entry {
            model: label.into(),
            protocol: profile.into(),
            endpoint: secondary.id.clone(),
        });
        endpoints.push(secondary);
        (
            crate::morphiecore::gateway::Credentials::from(&accounts),
            Some(store),
        )
    } else {
        (credentials.into(), None)
    };
    let topology = topology::compile(
        vec![provider],
        endpoints,
        vec![route],
        vec![public],
        vec![canonical],
    )
    .unwrap()
    .with_model_metadata(metadata)
    .unwrap();
    let gateway = Gateway::new(
        topology,
        TaskEntries {
            generation: entries,
            ..Default::default()
        },
        credentials,
        std::collections::BTreeMap::from([(
            "fixture-agent".into(),
            SecretMaterial::new(CLIENT_KEY).unwrap(),
        )]),
        Limits::default(),
        None,
    )
    .unwrap();
    let gateway = if let Some(log_file) = diagnostics {
        gateway
            .with_diagnostics(crate::morphiecore::gateway::DiagnosticsConfig {
                log_file: log_file.to_owned(),
                timeline: true,
                level: crate::morphiecore::gateway::LogLevel::Warn,
                generation_usage: false,
                private_bodies: false,
                body_bytes: 1024,
            })
            .unwrap()
    } else {
        gateway
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let owner = gateway.clone();
    let server =
        tokio::spawn(async move { owner.serve(listener, std::future::pending()).await.unwrap() });
    Fixture {
        base,
        seen,
        recovery,
        gateway,
        control,
        tasks: vec![server, upstream],
        _store: store,
    }
}
