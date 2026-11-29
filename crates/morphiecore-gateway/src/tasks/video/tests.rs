use super::*;
use crate::{Gateway, TaskEntries, provider::SecretMaterial, topology::catalog};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::HeaderMap,
    routing::{get, post},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tower::ServiceExt;

const URL: &str = "/v1/morphiecore/videos";
const MODEL: &str = "grok-imagine-video-1.5-lite";
const OWNER_KEY: &str = "synthetic-video-owner-agent-key-0001";
const OTHER_KEY: &str = "synthetic-video-other-agent-key-0001";
const PROVIDER_KEY: &str = "synthetic-video-provider-key";
const MP4: &[u8] = b"\0\0\0\x10ftypisomTEST";

fn request(method: Method, path: &str, key: &str, body: Value) -> Request {
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(body)
        .unwrap()
}
async fn json_response(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
fn bound_gateway(address: std::net::SocketAddr) -> Gateway {
    let topology = catalog::default_topology().unwrap();
    let credential = topology.video_route(MODEL).unwrap().credential.clone();
    let mut gateway = Gateway::new(
        topology,
        TaskEntries {
            videos: vec![VideoEntry {
                model: MODEL.into(),
            }],
            ..TaskEntries::default()
        },
        BTreeMap::from([(
            credential,
            Arc::new(SecretMaterial::new(PROVIDER_KEY).unwrap()),
        )]),
        BTreeMap::from([
            ("owner".into(), SecretMaterial::new(OWNER_KEY).unwrap()),
            ("other".into(), SecretMaterial::new(OTHER_KEY).unwrap()),
        ]),
        Limits::default(),
        None,
    )
    .unwrap();
    let state = Arc::get_mut(&mut gateway.state).unwrap();
    state.transport = state
        .transport
        .clone()
        .with_loopback_authority(&format!("http://{address}"));
    gateway
}

#[tokio::test]
async fn video_jobs_are_agent_scoped_and_take_content_only_from_the_bound_origin() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = bound_gateway(listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let downloads = Arc::new(AtomicUsize::new(0));
    let interrupt = Arc::new(tokio::sync::Notify::new());
    let provider = Router::new()
        .route(
            "/api/v1/videos",
            post({
                let calls = calls.clone();
                move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert_eq!(headers["authorization"], format!("Bearer {PROVIDER_KEY}"));
                    assert_eq!(
                        body,
                        json!({"model":"x-ai/grok-imagine-video-1.5-lite","prompt":"paper boat",
                    "duration":2,"resolution":"480p","aspect_ratio":"16:9"})
                    );
                    calls.fetch_add(1, Relaxed);
                    (
                        StatusCode::ACCEPTED,
                        Json(json!({"id":"gen-vid-private","status":"pending",
                    "polling_url":"https://untrusted.invalid/not-used"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/videos/gen-vid-private",
            get({
                let calls = calls.clone();
                move |headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], format!("Bearer {PROVIDER_KEY}"));
                    let previous = calls.fetch_add(1, Relaxed);
                    if previous == 1 {
                        Json(json!({"id":"different-video","status":"completed"}))
                    } else {
                        Json(json!({"id":"gen-vid-private","status":"completed",
                        "urls":["https://untrusted.invalid/private?signature=never-delivered"],
                        "unsigned_urls":["https://untrusted.invalid/not-used"]}))
                    }
                }
            }),
        )
        .route(
            "/api/v1/videos/gen-vid-private/content",
            get({
                let calls = calls.clone();
                let downloads = downloads.clone();
                let signal = interrupt.clone();
                move |headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], format!("Bearer {PROVIDER_KEY}"));
                    assert_eq!(headers["accept"], "video/mp4");
                    assert!(!headers.contains_key("range"));
                    calls.fetch_add(1, Relaxed);
                    let body = if downloads.fetch_add(1, Relaxed) == 0 {
                        Body::from_stream(futures_util::stream::iter([
                            Ok(Bytes::from_static(&MP4[..3])),
                            Ok::<_, std::io::Error>(Bytes::from_static(&MP4[3..])),
                        ]))
                    } else {
                        let frames = futures_util::stream::iter([
                            Ok(Bytes::from_static(MP4)),
                            Ok(Bytes::from_static(b"partial body")),
                        ]);
                        Body::from_stream(frames.chain(futures_util::stream::once(async move {
                            signal.notified().await;
                            Err(std::io::Error::other("synthetic truncation"))
                        })))
                    };
                    ([("content-type", "video/mp4")], body)
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let router = gateway.router();
    let send = |method, path, key, body| router.clone().oneshot(request(method, path, key, body));

    let mut illegal = json!({"model":MODEL,"prompt":"paper boat","duration":2,
        "callback_url":"https://untrusted.invalid/"});
    let response = send(Method::POST, URL, OWNER_KEY, illegal.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    illegal.as_object_mut().unwrap().remove("callback_url");
    assert_eq!(calls.load(Relaxed), 0);
    let submitted = json_response(
        send(Method::POST, URL, OWNER_KEY, illegal).await.unwrap(),
        StatusCode::ACCEPTED,
    )
    .await;
    let id = submitted["id"].as_str().unwrap();
    assert!(id.starts_with("vid_"));
    assert_eq!(
        submitted,
        json!({"id":id,"object":"morphiecore.video","model":MODEL,"status":"pending"})
    );
    let path = format!("{URL}/{id}");
    let content = format!("{path}/content");
    for path in [&path, &content] {
        let response = send(Method::GET, path, OTHER_KEY, Value::Null)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let response = send(Method::HEAD, &path, OWNER_KEY, Value::Null)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let response = send(Method::GET, &content, OWNER_KEY, Value::Null)
        .await
        .unwrap();
    assert_eq!(
        json_response(response, StatusCode::CONFLICT).await["error"]["code"],
        "video_not_ready"
    );
    let status = json_response(
        send(Method::GET, &path, OWNER_KEY, Value::Null)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(status["status"], "pending");
    assert_eq!(calls.load(Relaxed), 1);
    let next_poll = || {
        gateway.state.video_jobs.items.lock().unwrap()[id]
            .view
            .lock()
            .unwrap()
            .next_poll = Instant::now();
    };
    next_poll();
    let response = send(Method::GET, &path, OWNER_KEY, Value::Null)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    next_poll();
    let status = json_response(
        send(Method::GET, &path, OWNER_KEY, Value::Null)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        status,
        json!({"id":id,"object":"morphiecore.video","model":MODEL,"status":"completed"})
    );
    let response = send(Method::GET, &content, OWNER_KEY, Value::Null)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "video/mp4");
    assert_eq!(to_bytes(response.into_body(), 100).await.unwrap(), MP4);
    let response = send(Method::GET, &content, OWNER_KEY, Value::Null)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    interrupt.notify_one();
    assert!(to_bytes(response.into_body(), 100).await.is_err());
    assert_eq!(calls.load(Relaxed), 5);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
