//! Binary CLI identity and isolated file/bootstrap process behavior.
use super::{Guard, support};
use crate::filesystem;
use axum::{Router, http::StatusCode};
use morphiecore_test_support::{child_line, child_process};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::net::TcpListener;

#[tokio::test]
async fn inspection_without_a_default_directory_still_returns_json_errors() {
    for mode in ["--validate", "--explain"] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"));
        command.env_clear().args([mode, "--json"]);
        let output = child_process::run(&mut command, b"", Duration::from_secs(5), 4096)
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--config")
        );
    }
}

#[tokio::test]
async fn catalog_inspection_needs_neither_home_nor_credentials() {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"));
    command.env_clear().args(["--catalog", "--json"]);
    let output = child_process::run(&mut command, b"", Duration::from_secs(5), 256 << 10)
        .await
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let model = value["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == "claude-haiku-5-5")
        .unwrap();
    assert!(
        model["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["binding"] == "opencode-go-haiku-messages")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("https://"));
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_account_setup_live_runner_and_diagnostics_share_the_production_loader() {
    let log_file = morphiecore_test_support::diagnostics::LogFile::new();
    use axum::{Json, http::HeaderMap, routing::post};
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        sync::Mutex,
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/custom/v1", listener.local_addr().unwrap());
    let _upstream = Guard(tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/custom/v1/messages",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let calls = observed.clone();
                    async move {
                        calls
                            .lock()
                            .unwrap()
                            .push((headers["x-api-key"].to_str().unwrap().to_owned(), body));
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            ),
        )
        .await
        .unwrap();
    }));
    let directory = filesystem::private_directory();
    let root = directory.path();
    let store = root.join("credentials");
    let accounts = root.join("accounts.json");
    let write = |name: &str, bytes: &[u8]| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(root.join(name))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    };
    write(
        "accounts.json",
        &serde_json::to_vec(&json!({"version":1,"providers":{"opencode-go":{
            "recovery":{"recovery_timeout_ms":0},"accounts":(["primary","backup"].map(|name| json!({
                "name":name,"enabled":true,"credential":{"alias":name},"base_url":origin
            })))
        }}}))
        .unwrap(),
    );
    let auth = |args: &[&str]| {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore-auth"));
        command
            .env_clear()
            .args([
                "--accounts",
                accounts.to_str().unwrap(),
                "--store",
                store.to_str().unwrap(),
            ])
            .args(args);
        command
    };
    let explained = child_process::run(
        &mut auth(&["explain"]),
        b"",
        Duration::from_secs(5),
        16 << 10,
    )
    .await
    .unwrap();
    assert!(explained.status.success() && !store.exists());
    assert!(String::from_utf8_lossy(&explained.stdout).contains("opencode-go/primary"));
    let absent = child_process::run(
        &mut auth(&["validate", "--json"]),
        b"",
        Duration::from_secs(5),
        16 << 10,
    )
    .await
    .unwrap();
    assert!(!absent.status.success() && !store.exists());
    for name in ["primary", "backup"] {
        let secret = format!("synthetic-{name}");
        let filename = format!("{name}.key");
        write(&filename, secret.as_bytes());
        let added = child_process::run(
            &mut auth(&[
                "key",
                "add",
                "--provider",
                "opencode-go",
                "--account",
                name,
                "--secret-file",
                root.join(&filename).to_str().unwrap(),
            ]),
            b"",
            Duration::from_secs(5),
            16 << 10,
        )
        .await
        .unwrap();
        assert!(added.status.success());
        assert!(!String::from_utf8_lossy(&added.stdout).contains(&secret));
        assert!(!String::from_utf8_lossy(&added.stderr).contains(&secret));
    }
    let valid = child_process::run(
        &mut auth(&["validate", "--json"]),
        b"",
        Duration::from_secs(5),
        16 << 10,
    )
    .await
    .unwrap();
    assert!(valid.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&valid.stdout).unwrap()["accounts_checked"],
        2
    );
    let run = root.join("run");
    std::fs::DirBuilder::new().mode(0o700).create(&run).unwrap();
    let write_run = |name: &str, value: Value| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(run.join(name))
            .unwrap()
            .write_all(&serde_json::to_vec(&value).unwrap())
            .unwrap();
    };
    let client_key = "synthetic-bootstrap-client-key-0001";
    write_run(
        "auth.json",
        json!({"version":1,"agents":[{"agent_id":"fixture-agent","key":client_key}]}),
    );
    write_run(
        "models.json",
        json!({"version":1,"models":{"claude-haiku-5-5":{
            "total_timeout_ms":120000,
            "candidates":[{"binding":"opencode-go-haiku-messages","maximum_output_tokens":2048,"default_output_tokens":null}]
        }}}),
    );
    write_run(
        "gateway.json",
        json!({
            "version":1,
            "accounts_file":accounts,
            "credentials_dir":store,
            "auth_file":"auth.json",
            "bind":"127.0.0.1:0",
            "models_file":"models.json",
            "delivery":{"exchange_timeout_ms":120000},
            "diagnostics":{"log_file":log_file.path}
        }),
    );
    let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"))
        .args(["--config", run.join("gateway.json").to_str().unwrap()])
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = tokio::io::BufReader::new(process.stdout.take().unwrap());
    let ready = match child_line::read_line(&mut output, Duration::from_secs(10), 128).await {
        Ok(line) => line,
        Err(error) => {
            let _ = process.kill().await;
            let _ = process.wait().await;
            panic!("{error}");
        }
    };
    let gateway_origin = ready
        .trim()
        .strip_prefix("MorphieCore listening on ")
        .expect("bounded readiness line");
    assert!(gateway_origin.starts_with("http://127.0.0.1:"));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let reply = client
        .post(format!("{gateway_origin}/v1/messages"))
        .bearer_auth(client_key)
        .header("anthropic-version", "2026-10-21")
        .header("x-morphiecore-conversation-id", "messages-input-acceptance")
        .json(&json!({
            "model":"claude-haiku-5-5",
            "messages":[{"role":"user","content":"synthetic"}],
            "max_tokens":2048,
            "stream":false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status().as_u16(), 529);
    assert_eq!(
        unsafe { libc::kill(process.id().unwrap() as libc::pid_t, libc::SIGINT) },
        0
    );
    let exited = tokio::time::timeout(Duration::from_secs(5), process.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        exited.status.success(),
        "{}",
        String::from_utf8_lossy(&exited.stderr)
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(calls.lock().unwrap()[0].0, "synthetic-primary");
    assert_eq!(calls.lock().unwrap()[0].1["max_tokens"], 2048);
    let logs = log_file.logs();
    assert!(logs.iter().any(|log| log["name"] == "gateway.failure"));
    let rows = log_file.records();
    let mut validation = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"));
    validation.env_clear().args([
        "--config",
        run.join("gateway.json").to_str().unwrap(),
        "--validate",
        "--json",
    ]);
    let validated = child_process::run(&mut validation, b"", Duration::from_secs(5), 16 << 10)
        .await
        .unwrap();
    assert!(validated.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&validated.stdout).unwrap(),
        json!({"valid":true})
    );
    assert_eq!(log_file.records(), rows);
    let mut explanation = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"));
    explanation.env_clear().args([
        "--config",
        run.join("gateway.json").to_str().unwrap(),
        "--explain",
        "--json",
    ]);
    let explained = child_process::run(&mut explanation, b"", Duration::from_secs(5), 64 << 10)
        .await
        .unwrap();
    assert!(
        explained.status.success(),
        "{}",
        String::from_utf8_lossy(&explained.stderr)
    );
    let effective: Value = serde_json::from_slice(&explained.stdout).unwrap();
    assert_eq!(effective["diagnostics_enabled"], true);
    assert_eq!(effective["diagnostics"]["private_bodies"], false);
    assert!(effective["diagnostics"].get("log_file").is_none());
    assert_eq!(effective["selections"][0]["account"], "primary");
    assert_eq!(effective["selections"][1]["account"], "backup");
    assert_eq!(
        effective["selections"][0]["binding"],
        "opencode-go-haiku-messages"
    );
    for secret in [
        "synthetic-primary",
        "synthetic-backup",
        origin.as_str(),
        store.to_str().unwrap(),
        run.to_str().unwrap(),
    ] {
        assert!(!String::from_utf8_lossy(&explained.stdout).contains(secret));
    }
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "explanation must not send or probe"
    );
    assert_eq!(log_file.records(), rows);
    let status = child_process::run(
        &mut auth(&["status"]),
        b"",
        Duration::from_secs(5),
        16 << 10,
    )
    .await
    .unwrap();
    assert!(status.status.success());
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("opencode-go/primary:") && status.contains("opencode-go/backup:"));
    assert!(!status.contains("synthetic-"));
    let mut diagnostic = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore-upstream"));
    diagnostic.env_clear().args([
        "probe",
        "opencode-go",
        "--account",
        "backup",
        "--accounts",
        accounts.to_str().unwrap(),
        "--store",
        store.to_str().unwrap(),
        "--protocol",
        "anthropic",
        "--model",
        "claude-haiku-5-5",
        "--timeout-seconds",
        "3",
    ]);
    let result = child_process::run(&mut diagnostic, b"", Duration::from_secs(5), 16 << 10)
        .await
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("503"));
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "diagnostic failure cannot retry or choose another account"
    );
    assert_eq!(calls[1].0, "synthetic-backup");
    assert_eq!(calls[1].1["max_tokens"], 1024);
}

#[tokio::test]
async fn binaries_report_cli_identity_without_loading_credentials() {
    for (binary, name) in [
        (env!("CARGO_BIN_EXE_morphiecore"), "morphiecore"),
        (env!("CARGO_BIN_EXE_morphiecore-auth"), "morphiecore-auth"),
    ] {
        let mut command = tokio::process::Command::new(binary);
        command.arg("--help").env_clear().kill_on_drop(true);
        let output = child_process::run(&mut command, b"", Duration::from_secs(5), 64 << 10)
            .await
            .expect("bounded CLI help");
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains(&format!("Usage: {name} ")), "{help}");
    }
}

#[tokio::test]
async fn binary_bootstraps_default_home_files_and_ignores_environment_keys() {
    use morphiecore::credential::Secret;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // A rejecting loopback proxy makes even an accidental upstream dispatch offline.
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", trap.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let _trap = Guard(tokio::spawn(async move {
        axum::serve(
            trap,
            Router::new().fallback(move || {
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    StatusCode::BAD_GATEWAY
                }
            }),
        )
        .await
        .unwrap();
    }));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".local/share/morphiecore/credentials");
    let mut directories = std::fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directories.mode(0o700);
    }
    directories.create(root.parent().unwrap()).unwrap();
    let manager = morphiecore::credential::CredentialManager::new(&root, vec![]).unwrap();
    manager
        .add_api_key(
            "deepseek",
            "one",
            morphiecore::credential::Secret::new("synthetic-file-key".into()).unwrap(),
        )
        .unwrap();
    let path = root.parent().unwrap().join("gateway.json");
    manager
        .add_api_key(
            "aliyun-tokenplan-cn",
            "speech",
            Secret::new("synthetic-speech-file-key".into()).unwrap(),
        )
        .unwrap();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options.open(root.parent().unwrap().join("accounts.json")).unwrap().write_all(&serde_json::to_vec(&json!({
        "version":1,"providers":{
            "deepseek":{"accounts":[{"name":"primary","enabled":true,"credential":{"alias":"one"}}]},
            "aliyun-tokenplan-cn":{"accounts":[{"name":"speech","enabled":true,"credential":{"alias":"speech"}}]}
        }
    })).unwrap()).unwrap();
    options
        .open(&path)
        .unwrap()
        .write_all(
            &serde_json::to_vec(
                &json!({"version":1,"auth_file":"auth.json","bind":"127.0.0.1:0","proxy":"unsupported://invalid"}),
            )
            .unwrap(),
        )
        .unwrap();
    options
        .open(root.parent().unwrap().join("auth.json"))
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({"version":1,"agents":[
                {"agent_id":"fixture-agent","key":support::CLIENT_KEY}
            ]}))
            .unwrap(),
        )
        .unwrap();
    let binding = morphiecore::topology::catalog::api_key_bindings()
        .iter()
        .find(|b| b.model == "deepseek-v4.1-flash-1017")
        .unwrap()
        .endpoint_id(morphiecore::topology::GenerationProtocol::OpenAiResponses);
    options
        .open(root.parent().unwrap().join("models.json"))
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({"version":1,"models":{
                "deepseek-v4.1-flash-1017":{"candidates":[{"binding":binding.as_str()}]},
                "qwen-audio-3.0-tts-plus":{"account":"speech"}
            }}))
            .unwrap(),
        )
        .unwrap();
    let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_morphiecore"))
        .args(["--proxy", &proxy])
        .env_clear()
        .env("HTTPS_PROXY", "unsupported://environment")
        .env(
            if cfg!(windows) { "USERPROFILE" } else { "HOME" },
            dir.path(),
        )
        .env(
            "MORPHIECORE_CLIENT_KEY",
            "synthetic-ignored-environment-key-0001",
        )
        .env(
            "MORPHIECORE_DEEPSEEK_API_KEY",
            "synthetic-not-a-provider-key-0001",
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = tokio::io::BufReader::new(process.stdout.take().unwrap());
    let ready = match child_line::read_line(&mut output, Duration::from_secs(3), 127).await {
        Ok(line) => line,
        Err(error) => {
            let _ = process.kill().await;
            let _ = process.wait().await;
            panic!("{error}");
        }
    };
    let origin = ready
        .trim()
        .strip_prefix("MorphieCore listening on ")
        .expect("bounded readiness line");
    assert!(origin.starts_with("http://127.0.0.1:"));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    assert_eq!(
        client
            .post(format!("{origin}/v1/responses"))
            .json(&json!({"model":"missing","input":"hello"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!("{origin}/v1/responses"))
            .bearer_auth(support::CLIENT_KEY)
            .json(&json!({"model":"missing","input":"hello"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let models: Value = client
        .get(format!("{origin}/v1/models"))
        .bearer_auth(support::CLIENT_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"].as_array().unwrap().len(), 2);
    assert!(models["data"].as_array().unwrap().contains(&json!({
        "id":"qwen-audio-3.0-tts-plus","object":"model","created":1784592000,"owned_by":"Alibaba"
    })));
    let text_models: Value = client
        .get(format!("{origin}/v1/morphiecore/models"))
        .bearer_auth(support::CLIENT_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(text_models["scope"], "generation_text");
    assert_eq!(text_models["data"].as_array().unwrap().len(), 1);
    assert_eq!(text_models["data"][0]["id"], models["data"][0]["id"]);
    assert_eq!(
        text_models["data"][0]["interfaces"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    // No admitted request is issued: the synthetic key must never reach a Provider.
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    #[cfg(unix)]
    {
        assert_eq!(
            unsafe { libc::kill(process.id().unwrap() as libc::pid_t, libc::SIGTERM) },
            0
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(3), process.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(
            client
                .get(format!("{origin}/v1/models"))
                .send()
                .await
                .is_err()
        );
    }
    #[cfg(not(unix))]
    {
        process.kill().await.unwrap();
        process.wait().await.unwrap();
    }
}
async fn write_synthetic_failure(log_file: std::path::PathBuf, private_bodies: bool) {
    use axum::{Json, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let _upstream = Guard(tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/chat/completions", post(move || {
            let calls = observed.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (StatusCode::BAD_REQUEST, Json(json!({"error":{"message":"synthetic business failure","api_key":"upstream-secret"}})))
            }
        }))).await.unwrap();
    }));
    let gate = support::gateway(&origin, Default::default())
        .with_diagnostics(morphiecore::gateway::DiagnosticsConfig {
            level: morphiecore::gateway::LogLevel::Warn,
            log_file,
            timeline: true,
            generation_usage: false,
            private_bodies,
            body_bytes: 4096,
        })
        .unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/chat/completions?api_key=query-secret")
        .header("authorization", format!("Bearer {}", support::CLIENT_KEY))
        .header("x-private", "private-header")
        .header("x-request-id", "forged-request")
        .header("agent_id", "forged-agent")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({"model":"public-model",
            "messages":[{"role":"user","content":"business-prompt"}],"api_key":"client-secret"})
            .to_string(),
        ))
        .unwrap();
    let response = gate.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 502);
    axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    gate.shutdown_diagnostics().await;
}

#[tokio::test]
async fn generation_usage_joins_json_and_streaming_requests_without_logging_secrets() {
    use axum::{Json, body::Body, response::IntoResponse, routing::post};
    use morphiecore::gateway::{DiagnosticsConfig, LogLevel};
    use morphiecore_test_support::diagnostics::LogFile;
    use tower::ServiceExt;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let _upstream = Guard(tokio::spawn(async move {
        let upstream = Router::new().route(
            "/chat/completions",
            post(|Json(request): Json<Value>| async move {
                let usage = json!({
                    "prompt_tokens":10,"completion_tokens":2,"total_tokens":12,
                    "prompt_tokens_details":{"cached_tokens":8}
                });
                if request["stream"] == true {
                    let mut events = super::chat_wire::events(2);
                    events.last_mut().unwrap()["usage"] = json!({
                        "prompt_tokens":20,"completion_tokens":3,"total_tokens":23,
                        "prompt_tokens_details":{"cached_tokens":0}
                    });
                    let mut body = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    body.push_str("data: [DONE]\n\n");
                    ([("content-type", "text/event-stream")], body).into_response()
                } else {
                    let mut response = super::chat_wire::response(2);
                    if request["messages"][0]["content"] == "synthetic without usage" {
                        response.as_object_mut().unwrap().remove("usage");
                    } else {
                        response["usage"] = usage;
                    }
                    Json(response).into_response()
                }
            }),
        );
        axum::serve(listener, upstream).await.unwrap();
    }));

    const SESSION: &str = "private-synthetic-session";
    const PROMPT: &str = "private-synthetic-prompt";
    for enabled in [false, true] {
        let file = LogFile::new();
        let gate = support::gateway(&origin, Default::default())
            .with_diagnostics(DiagnosticsConfig {
                log_file: file.path.clone(),
                level: LogLevel::Info,
                timeline: false,
                generation_usage: enabled,
                private_bodies: false,
                body_bytes: 1024,
            })
            .unwrap();
        for (session, prompt, stream) in [
            (Some(SESSION), PROMPT, false),
            (Some(SESSION), PROMPT, true),
            (None, "synthetic without usage", false),
        ] {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("x-api-key", support::CLIENT_KEY)
                .header("agent_id", "forged-agent")
                .header("content-type", "application/json");
            if let Some(session) = session {
                request = request.header("x-morphiecore-conversation-id", session);
            }
            let response = gate
                .router()
                .oneshot(
                    request
                        .body(Body::from(
                            json!({"model":"public-model","stream":stream,
                                "messages":[{"role":"user","content":prompt}]})
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
        }
        gate.shutdown_diagnostics().await;
        let logs = file.records();
        let summaries: Vec<_> = logs
            .iter()
            .filter(|row| row["name"] == "gateway.operation.finished")
            .map(|row| &row["attributes"])
            .collect();
        assert_eq!(summaries.len(), 3, "{summaries:?}");
        if enabled {
            let summary = |field: &str, value: Value| {
                summaries.iter().find(|row| row[field] == value).unwrap()
            };
            let json = summary("usage.total_tokens", json!(12));
            let stream = summary("usage.total_tokens", json!(23));
            let no_usage = summary("usage.observed", json!(false));
            assert_eq!(json["agent_id"], "fixture-agent");
            assert_eq!(json["session_tag"].as_str().unwrap().len(), 32);
            assert_eq!(json["session_tag"], stream["session_tag"]);
            assert_eq!(json["usage.input_tokens"], 10);
            assert_eq!(json["usage.input_relation"], "includes_cache");
            assert_eq!(json["usage.cached_input_tokens"], 8);
            assert_eq!(json["usage.output_tokens"], 2);
            assert_eq!(json["usage.total_tokens"], 12);
            assert_eq!(stream["usage.observed"], true);
            assert_eq!(stream["usage.input_tokens"], 20);
            assert_eq!(stream["usage.cached_input_tokens"], 0);
            assert_eq!(no_usage["usage.observed"], false);
            assert!(no_usage.get("usage.cached_input_tokens").is_none());
            assert!(no_usage.get("session_tag").is_none());
        } else {
            assert!(
                summaries
                    .iter()
                    .all(|summary| summary.get("usage.observed").is_none()
                        && summary.get("session_tag").is_none())
            );
        }
        let text = serde_json::to_string(&logs).unwrap();
        for private in [support::CLIENT_KEY, SESSION, PROMPT, "forged-agent"] {
            assert!(!text.contains(private));
        }
    }
}

#[tokio::test]
async fn private_failure_context_reaches_local_file_with_trusted_identity_and_redacted_bodies() {
    let log_file = morphiecore_test_support::diagnostics::LogFile::new();
    write_synthetic_failure(log_file.path.clone(), true).await;
    let logs = log_file.logs();
    let failure = logs
        .iter()
        .find(|log| log["name"] == "gateway.failure")
        .unwrap();
    assert_eq!(failure["level"], "WARN");
    let spans = log_file.spans();
    let request_span = spans
        .iter()
        .find(|span| span["name"] == "gateway.request")
        .unwrap();
    let operation_span = spans
        .iter()
        .find(|span| span["name"] == "gateway.operation")
        .unwrap();
    let attempt_span = spans
        .iter()
        .find(|span| span["name"] == "gateway.attempt")
        .unwrap();
    let client_span = spans
        .iter()
        .find(|span| span["name"] == "gateway.upstream.http")
        .unwrap();
    assert_eq!(failure["trace_id"], request_span["trace_id"]);
    assert_eq!(failure["span_id"], attempt_span["span_id"]);
    assert_eq!(attempt_span["parent_span_id"], operation_span["span_id"]);
    assert_eq!(client_span["parent_span_id"], attempt_span["span_id"]);
    assert_eq!(client_span["trace_id"], request_span["trace_id"]);

    assert_eq!(
        client_span["attributes"]["morphiecore.io.outcome"], "eof",
        "failed status does not imply a transport failure"
    );
    assert_eq!(operation_span["parent_span_id"], request_span["span_id"]);
    let followup = logs
        .iter()
        .find(|log| log["name"] == "gateway.failure.response")
        .unwrap();
    assert_eq!(followup["span_id"], request_span["span_id"]);
    assert!(failure["trace_id"].is_u64());
    let trace_text = serde_json::to_string(&spans).unwrap();
    assert!(
        !trace_text.contains("business-prompt")
            && !trace_text.contains("synthetic business failure")
    );
    assert_eq!(failure["attributes"]["http.response.status_code"], 400);
    assert_eq!(failure["attributes"]["agent_id"], "fixture-agent");
    let id = failure["attributes"]["request_id"].as_str().unwrap();
    assert_ne!(id, "forged-request");
    for log in &logs {
        assert_eq!(log["attributes"]["request_id"], id);
    }
    let text = format!("{} {}", serde_json::to_string(&logs).unwrap(), trace_text);
    assert!(text.contains("business-prompt") && text.contains("synthetic business failure"));
    for secret in [
        support::CLIENT_KEY,
        "synthetic-upstream-credential-0001",
        "client-secret",
        "upstream-secret",
        "query-secret",
        "private-header",
        "forged-agent",
    ] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn failure_export_without_capture_contains_only_closed_metadata() {
    let log_file = morphiecore_test_support::diagnostics::LogFile::new();
    write_synthetic_failure(log_file.path.clone(), false).await;
    assert!(
        log_file
            .records()
            .iter()
            .any(|log| log["name"] == "gateway.failure")
    );
    assert!(
        log_file
            .records()
            .iter()
            .all(|log| log["name"] != "gateway.failure.response")
    );
    let export = serde_json::to_string(&log_file.records()).unwrap();
    for canary in [
        support::CLIENT_KEY,
        "synthetic-upstream-credential-0001",
        "business-prompt",
        "synthetic business failure",
        "client-secret",
        "upstream-secret",
        "query-secret",
        "private-header",
        "forged-agent",
        "/chat/completions",
    ] {
        assert!(!export.contains(canary), "{canary}");
    }
}
