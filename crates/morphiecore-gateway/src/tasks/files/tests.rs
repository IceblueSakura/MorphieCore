use super::*;
use crate::startup::bootstrap::test_support::Fixture;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::HeaderMap,
    routing::{delete, post},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tower::ServiceExt;

const OWNER: &str = "synthetic-gateway-client-token-0001";
const OTHER: &str = "synthetic-gateway-client-token-0002";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\x90wS\xde";
const NATIVE_ID: &str = "file-private-platform";

fn request(method: Method, path: &str, key: &str, content_type: &str, body: Body) -> Request {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", content_type)
        .body(body)
        .unwrap()
}
async fn response_json(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

#[tokio::test]
async fn file_ids_authorize_native_image_edit_and_uncertain_delete_is_reconciled_without_resend() {
    use tokio::sync::Notify;
    let mut fixture = Fixture::new(
        json!({"files":{"account":"platform","state_dir":"vision-files"},
               "resources":{"response_bytes":16384}}),
        json!({"models":{(MODEL):{"account":"platform"}}}),
        &[("openai", "platform", "synthetic-platform-api-key")],
    )
    .unwrap();
    fixture.add_test_agent("other", OTHER);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.loopback_authority(&format!("http://{}", listener.local_addr().unwrap()));
    let accepted = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let uploads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let probes = Arc::new(AtomicUsize::new(0));
    let provider = Router::new().route("/v1/files", post({
        let uploads = uploads.clone();
        move |req: Request| async move {
            let first = uploads.fetch_add(1, Relaxed) == 0;
            assert_eq!(req.headers()["authorization"], "Bearer synthetic-platform-api-key");
            let boundary = multer::parse_boundary(req.headers()["content-type"].to_str().unwrap()).unwrap();
            let mut multipart = multer::Multipart::new(req.into_body().into_data_stream(), boundary);
            let mut count = 0;
            while let Some(field) = multipart.next_field().await.unwrap() {
                count += 1;
                match field.name() {
                    Some("purpose") => assert_eq!(field.text().await.unwrap(), "vision"),
                    Some("expires_after[anchor]") => assert_eq!(field.text().await.unwrap(), "created_at"),
                    Some("expires_after[seconds]") => assert_eq!(field.text().await.unwrap(), "3600"),
                    Some("file") => {
                        assert_eq!(field.file_name(), Some("input.png"));
                        assert_eq!(field.bytes().await.unwrap(), PNG);
                    }
                    _ => panic!("unexpected upload part"),
                }
            }
            assert_eq!(count, 4);
            let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let mut metadata = json!({"id":NATIVE_ID,"object":"file","purpose":"vision","bytes":PNG.len(),
                        "filename":"input.png","created_at":created,"expires_at":created+3600,"status":"processed"});
            if first {
                metadata["extra"] = json!("x".repeat(16384));
            }
            Json(metadata)
        }
    }))
    .route("/v1/images/edits", post({
        let accepted = accepted.clone();
        let finish = finish.clone();
        move |headers: HeaderMap, Json(value): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer synthetic-platform-api-key");
            assert_eq!(value, json!({"model":MODEL,"prompt":"make it green","images":[{"file_id":NATIVE_ID}]}));
            accepted.notify_one();
            finish.notified().await;
            Json(json!({"created":1700000000,"data":[{"b64_json":"AQID"}]}))
        }
    }))
    .route("/v1/files/file-private-platform", delete({
        let writes = writes.clone();
        move || async move {
            writes.fetch_add(1, Relaxed);
            StatusCode::SERVICE_UNAVAILABLE
        }
    }).get({
        let probes = probes.clone();
        move || async move {
            probes.fetch_add(1, Relaxed);
            StatusCode::NOT_FOUND
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let router = fixture.gateway.router();
    let upload = |extra: &[u8]| {
        let mut data = wire::multipart_head("B", "input.png", 3600).into_bytes();
        data.extend(PNG);
        data.extend(b"\r\n--B--\r\n");
        data.extend(extra);
        // Split CRLF and all boundaries across frames.
        let pieces: Vec<_> = data
            .chunks(3)
            .map(|v| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(v)))
            .collect();
        request(
            Method::POST,
            "/v1/files",
            OWNER,
            "multipart/form-data; boundary=B",
            Body::from_stream(futures_util::stream::iter(pieces)),
        )
    };
    let rejected = router
        .clone()
        .oneshot(upload(b"trailing bytes"))
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert_eq!(uploads.load(Relaxed), 0);
    // Small projected metadata cannot excuse an oversized native receipt.
    let oversized = router.clone().oneshot(upload(b"")).await.unwrap();
    assert_eq!(oversized.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(uploads.load(Relaxed), 1);
    let created = response_json(
        router.clone().oneshot(upload(b"")).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    let id = created["id"].as_str().unwrap();
    assert!(file_index::public_id(id));
    let path = format!("/v1/files/{id}");
    let read = |method, key| request(method, &path, key, "application/json", Body::empty());
    let meta = response_json(
        router
            .clone()
            .oneshot(read(Method::GET, OWNER))
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(meta, created);
    assert_eq!(
        router
            .clone()
            .oneshot(read(Method::GET, OTHER))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let edit = |key, id| {
        request(
            Method::POST,
            "/v1/images/edits",
            key,
            "application/json",
            Body::from(
                json!({"model":MODEL,"prompt":"make it green","images":[{"file_id":id}]})
                    .to_string(),
            ),
        )
    };
    for (key, id) in [(OTHER, id), (OWNER, NATIVE_ID)] {
        assert_eq!(
            router
                .clone()
                .oneshot(edit(key, id))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let editing = tokio::spawn(router.clone().oneshot(edit(OWNER, id)));
    tokio::time::timeout(std::time::Duration::from_secs(3), accepted.notified())
        .await
        .unwrap();
    let conflict = response_json(
        router
            .clone()
            .oneshot(read(Method::DELETE, OWNER))
            .await
            .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(conflict["error"]["code"], "file_in_use");
    assert_eq!(writes.load(Relaxed), 0);
    finish.notify_one();
    let edited = response_json(editing.await.unwrap().unwrap(), StatusCode::OK).await;
    assert_eq!(edited["data"][0]["b64_json"], "AQID");
    assert_eq!(
        router
            .clone()
            .oneshot(read(Method::DELETE, OWNER))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        router
            .clone()
            .oneshot(read(Method::GET, OWNER))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let deleted = response_json(
        router
            .clone()
            .oneshot(read(Method::DELETE, OWNER))
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(deleted, json!({"id":id,"object":"file","deleted":true}));
    assert_eq!(
        router
            .oneshot(read(Method::GET, OWNER))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(writes.load(Relaxed), 1);
    assert_eq!(probes.load(Relaxed), 1);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
