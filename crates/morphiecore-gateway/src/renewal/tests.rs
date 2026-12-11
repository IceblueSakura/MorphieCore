//! Synthetic listener maintenance; no Provider credentials or network access.
use crate::{Gateway, Limits, credential::*, tests::support::gateway};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

struct Driver {
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    hold: bool,
    authority: Option<Box<dyn AuthDriver>>,
}
fn grant() -> Grant {
    Grant {
        identity: VerifiedIdentity {
            subject: "synthetic-subject".into(),
            scope: None,
        },
        credential: Credential {
            access: Secret::new("synthetic-access".into()).unwrap(),
            refresh: Some(Secret::new("synthetic-refresh".into()).unwrap()),
            id_token: None,
            expires_at: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 10,
            ),
            scopes: Some("openid profile email offline_access grok-cli:access api:access".into()),
        },
    }
}
impl AuthDriver for Driver {
    fn profile(&self) -> &'static str {
        "synthetic"
    }
    fn login_client(&self, _: &LoginOptions) -> Result<String, CredentialError> {
        Ok("synthetic-client".into())
    }
    fn validate(
        &self,
        _: &str,
        _: Option<&VerifiedIdentity>,
        _: Option<&Credential>,
    ) -> Result<(), CredentialError> {
        Ok(())
    }
    fn login<'a>(
        &'a self,
        _: &'a str,
        _: &'a LoginOptions,
        _: LoginObserver<'a>,
        _: RegistrationContext<'a>,
    ) -> DriverFuture<'a, Grant> {
        Box::pin(async { Ok(grant()) })
    }
    fn can_refresh(&self) -> bool {
        true
    }
    fn renew<'a>(
        &'a self,
        client: &'a str,
        identity: &'a VerifiedIdentity,
        previous: &'a Credential,
    ) -> DriverFuture<'a, Renewal> {
        if let Some(authority) = &self.authority {
            return authority.renew(client, identity, previous);
        }
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            if self.hold {
                self.release.notified().await;
            }
            Ok(Renewal::Verified(grant()))
        })
    }
    fn verify_renewal<'a>(
        &'a self,
        client: &'a str,
        identity: &'a VerifiedIdentity,
        pending: &'a PendingRenewal,
    ) -> DriverFuture<'a, VerifiedIdentity> {
        self.authority
            .as_ref()
            .expect("wire renewal fixture")
            .verify_renewal(client, identity, pending)
    }
}
async fn setup(
    hold: bool,
    limits: Limits,
) -> (
    tempfile::TempDir,
    Gateway,
    CredentialManager,
    Arc<AtomicUsize>,
    Arc<Notify>,
    Arc<Notify>,
) {
    let directory = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let manager = CredentialManager::new(
        directory.path().join("credentials"),
        vec![Arc::new(Driver {
            calls: calls.clone(),
            entered: entered.clone(),
            release: release.clone(),
            hold,
            authority: None,
        })],
    )
    .unwrap();
    manager
        .login("synthetic", "one", LoginOptions::default(), |_| {})
        .await
        .unwrap();
    let mut gate = gateway(limits);
    // Registration maintenance is independent of generation candidates.
    let mut credentials = crate::Credentials::new();
    for id in ["first", "duplicate"] {
        credentials.insert_account(
            crate::provider::CredentialBindingId::new(id).unwrap(),
            manager.bind_access("synthetic", "one").unwrap(),
        );
    }
    Arc::get_mut(&mut gate.state).unwrap().oauth_accounts = credentials.oauth_accounts;
    (directory, gate, manager, calls, entered, release)
}
async fn poll_maintenance(future: &mut std::pin::Pin<Box<impl std::future::Future<Output = ()>>>) {
    tokio::select! {
        biased;
        _ = future => panic!("maintenance should remain active"),
        _ = tokio::task::yield_now() => {},
    }
}
async fn scan_maintenance(
    gate: &Gateway,
    future: &mut std::pin::Pin<Box<impl std::future::Future<Output = ()>>>,
) {
    let scanned = gate.state.oauth_scan_complete.notified();
    tokio::pin!(scanned);
    scanned.as_mut().enable();
    let started = std::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = &mut *future => panic!("maintenance should remain active"),
            _ = &mut scanned => return,
            _ = tokio::task::yield_now() => {},
        }
        // Yield without advancing the paused clock while filesystem workers run.
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }
}
#[tokio::test(start_paused = true)]
async fn configured_scan_and_success_spacing_control_rotation_without_requests() {
    use std::time::Duration;
    let (_dir, gate, _, calls, _, _) = setup(
        false,
        Limits {
            oauth_scan_interval: Duration::from_secs(2),
            oauth_minimum_renewal_interval: Duration::from_secs(6),
            ..Limits::default()
        },
    )
    .await;
    let storage_tasks = tokio_util::task::TaskTracker::new();
    let mut maintenance = Box::pin(gate.renew_credentials(&storage_tasks));
    scan_maintenance(&gate, &mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_secs(5)).await;
    poll_maintenance(&mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    scan_maintenance(&gate, &mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    gate.shutdown();
    maintenance.await;
}

#[tokio::test(start_paused = true)]
async fn zero_scan_is_startup_only_and_zero_renewal_budget_never_consumes_material() {
    use std::time::Duration;
    for (limits, expected) in [
        (
            Limits {
                oauth_scan_interval: Duration::ZERO,
                ..Limits::default()
            },
            1,
        ),
        (
            Limits {
                oauth_renewal_timeout: Duration::ZERO,
                ..Limits::default()
            },
            0,
        ),
    ] {
        let (_dir, gate, manager, calls, _, _) = setup(false, limits).await;
        let storage_tasks = tokio_util::task::TaskTracker::new();
        let mut maintenance = Box::pin(gate.renew_credentials(&storage_tasks));
        if expected == 1 {
            scan_maintenance(&gate, &mut maintenance).await;
        } else {
            poll_maintenance(&mut maintenance).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), expected);
        tokio::time::advance(Duration::from_secs(3600)).await;
        poll_maintenance(&mut maintenance).await;
        assert_eq!(calls.load(Ordering::SeqCst), expected);
        assert_eq!(manager.list(None).unwrap()[0].state, AccountState::Active);
        gate.shutdown();
        maintenance.await;
    }
}

#[tokio::test(start_paused = true)]
async fn refresh_ahead_is_not_an_implicit_always_renew_window() {
    let (_dir, gate, manager, calls, _, _) = setup(
        false,
        Limits {
            oauth_refresh_ahead_seconds: 0,
            ..Limits::default()
        },
    )
    .await;
    let original = manager
        .bind_access("synthetic", "one")
        .unwrap()
        .borrow()
        .unwrap()
        .material_revision;
    let storage_tasks = tokio_util::task::TaskTracker::new();
    let mut maintenance = Box::pin(gate.renew_credentials(&storage_tasks));
    scan_maintenance(&gate, &mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        manager
            .bind_access("synthetic", "one")
            .unwrap()
            .borrow()
            .unwrap()
            .material_revision,
        original
    );
    gate.shutdown();
    maintenance.await;
}
#[tokio::test(start_paused = true)]
async fn duplicate_bindings_renew_without_requests_and_short_grants_are_rate_bounded() {
    let (_dir, gate, manager, calls, _, _) = setup(false, Limits::default()).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let _router = gate.router();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let binding = manager.bind_access("synthetic", "one").unwrap();
    let provenance = binding.provenance();
    let original_material = binding.borrow().unwrap().material_revision;
    let mut candidate = gate.state.entries.values().next().unwrap().candidates[0]
        .as_ref()
        .clone();
    candidate.secret = crate::startup::credentials::Source::Account(binding.clone());
    let now = tokio::time::Instant::now();
    gate.state.executors.failed(
        &candidate,
        crate::ApiError::failure(401, b"", None),
        now,
        Some(original_material),
    );
    assert!(
        gate.state
            .executors
            .unavailable(&candidate.health, now)
            .is_some()
    );
    let storage_tasks = tokio_util::task::TaskTracker::new();
    let mut maintenance = Box::pin(gate.renew_credentials(&storage_tasks));
    scan_maintenance(&gate, &mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let renewed = binding.borrow().unwrap();
    assert!(renewed.material_revision > original_material);
    assert_eq!(
        renewed.material_revision,
        manager.list(None).unwrap()[0].generation
    );
    assert_eq!(
        binding.borrow().unwrap().material_revision,
        renewed.material_revision
    );
    assert_eq!(binding.provenance(), provenance);
    let revision = candidate
        .secret
        .availability_for_request()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(revision, renewed.material_revision);
    gate.state.executors.verified_material(
        &candidate.health,
        revision,
        tokio::time::Instant::now(),
        None,
    );
    assert!(
        gate.state
            .executors
            .unavailable(&candidate.health, tokio::time::Instant::now())
            .is_none()
    );
    gate.state.executors.failed(
        &candidate,
        crate::ApiError::failure(401, b"", None),
        tokio::time::Instant::now(),
        Some(original_material),
    );
    assert!(
        gate.state
            .executors
            .unavailable(&candidate.health, tokio::time::Instant::now())
            .is_none()
    );
    gate.state.executors.failed(
        &candidate,
        crate::ApiError::failure(402, b"", None),
        tokio::time::Instant::now(),
        Some(revision),
    );
    // Another durable rotation cannot release independent account quota.
    manager.refresh("synthetic", "one").await.unwrap();
    let revision = candidate
        .secret
        .availability_for_request()
        .await
        .unwrap()
        .unwrap();
    gate.state.executors.verified_material(
        &candidate.health,
        revision,
        tokio::time::Instant::now(),
        None,
    );
    assert!(
        gate.state
            .executors
            .unavailable(&candidate.health, tokio::time::Instant::now())
            .is_some()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    tokio::time::advance(std::time::Duration::from_secs(45)).await;
    poll_maintenance(&mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    tokio::time::advance(std::time::Duration::from_secs(15)).await;
    scan_maintenance(&gate, &mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    gate.shutdown();
    maintenance.await;
}
#[tokio::test]
async fn contended_maintenance_storage_does_not_stall_listener_requests() {
    use std::time::{Duration, Instant};
    let (dir, gate, manager, _, _, _) = setup(false, Limits::default()).await;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.path().join("credentials/store.lock"))
        .unwrap();
    lock.lock().unwrap();
    let (release, released) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _ = released.recv_timeout(Duration::from_secs(2));
        drop(lock);
    });
    let owner = gate.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(gate.serve(listener, std::future::pending()));
    let started = Instant::now();
    // The first server poll also starts the maintenance scan.
    tokio::task::yield_now().await;
    let response = reqwest::Client::new()
        .get(format!("http://{address}/v1/models"))
        .bearer_auth(crate::tests::support::KEY)
        .timeout(Duration::from_millis(500))
        .send()
        .await;
    release.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(response.unwrap().status(), 200);
    assert!(started.elapsed() < Duration::from_millis(500));
    owner.shutdown();
    server.await.unwrap().unwrap();
    // Shutdown has drained storage and released renewal ownership.
    manager.logout("synthetic", "one", false).await.unwrap();
    assert_eq!(
        manager.list(None).unwrap()[0].state,
        AccountState::SignedOut
    );
}

#[tokio::test]
async fn listener_cancellation_stops_inflight_renewal_without_reusing_consumed_material() {
    for graceful in [false, true] {
        let (_dir, gate, manager, calls, entered, _) = setup(true, Limits::default()).await;
        let owner = gate.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = tokio::spawn(gate.serve(listener, std::future::pending()));
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        if graceful {
            owner.shutdown();
            server.await.unwrap().unwrap();
        } else {
            server.abort();
            assert!(server.await.unwrap_err().is_cancelled());
        }
        assert!(owner.state.shutdown.is_cancelled());
        assert_eq!(
            manager.list(None).unwrap()[0].state,
            AccountState::NeedsReauthorization
        );
        assert!(
            !manager
                .bind_access("synthetic", "one")
                .unwrap()
                .refresh_if_due(120, &tokio_util::task::TaskTracker::new())
                .await
                .unwrap()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Cancellation released the operation lock as well as the future.
        assert_eq!(
            manager.logout("synthetic", "one", false).await.unwrap(),
            LogoutOutcome::LocalOnly
        );
    }
}
#[tokio::test(start_paused = true)]
async fn renewal_timeout_is_bounded_and_never_retried() {
    let (_dir, mut gate, manager, calls, entered, _) = setup(
        true,
        Limits {
            oauth_renewal_timeout: std::time::Duration::from_secs(2),
            ..Limits::default()
        },
    )
    .await;
    let (sink, exporter) = crate::diagnostics::Sink::memory_at(crate::LogLevel::Warn);
    let state = Arc::get_mut(&mut gate.state).unwrap();
    state.diagnostics = Some(sink);
    state.oauth_accounts[0].name = Some("configured-account".into());
    let storage_tasks = tokio_util::task::TaskTracker::new();
    let mut maintenance = Box::pin(gate.renew_credentials(&storage_tasks));
    tokio::select! {
        _ = &mut maintenance => panic!("maintenance should remain active"),
        _ = entered.notified() => {},
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(gate.state.limits.oauth_renewal_timeout).await;
    poll_maintenance(&mut maintenance).await;
    let logs = exporter.logs();
    assert_eq!(logs.len(), 1);
    let context = &logs[0];
    let spans = exporter.spans();
    let renewal = spans
        .iter()
        .find(|span| {
            span["name"] == "gateway.credential.renewal" && span["span_id"] == context["span_id"]
        })
        .expect("failure must identify its renewal");
    assert_eq!(context["trace_id"], renewal["trace_id"]);
    assert!(renewal["attributes"]["morphiecore.outcome"] == "timeout");
    let prepare = spans
        .iter()
        .find(|span| span["name"] == "credential.storage")
        .unwrap();
    assert_eq!(prepare["parent_span_id"], context["span_id"]);
    assert_eq!(prepare["trace_id"], context["trace_id"]);
    assert_eq!(logs[0]["level"], "WARN");
    assert_eq!(logs[0]["attributes"]["account"], "configured-account");
    assert_eq!(
        manager.list(None).unwrap()[0].state,
        AccountState::NeedsReauthorization
    );
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    poll_maintenance(&mut maintenance).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    gate.shutdown();
    maintenance.await;
}

#[test]
fn graceful_shutdown_drains_queued_rotated_material_before_returning() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (_dir, mut gate, manager, _, entered, release) = setup(true, Limits::default()).await;
        let access = manager.bind_access("synthetic", "one").unwrap();
        let before = access.material_revision().unwrap();
        let (sink, exporter) = crate::diagnostics::Sink::memory_at(crate::LogLevel::Info);
        Arc::get_mut(&mut gate.state).unwrap().diagnostics = Some(sink);
        let owner = gate.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut server = Box::pin(gate.serve(listener, std::future::pending()));
        tokio::select! {
            _ = &mut server => panic!("listener ended before renewal"),
            _ = entered.notified() => {}
        }
        let (unblock, held) = std::sync::mpsc::channel();
        let (started, waiting) = std::sync::mpsc::channel();
        let worker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            held.recv().unwrap();
        });
        waiting.recv().unwrap();
        release.notify_one();
        // Drive renewal through the Provider reply into the queued commit.
        assert!(futures_util::poll!(&mut server).is_pending());
        owner.shutdown();
        let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut server)
            .await
            .is_ok();
        // Always release the test worker, even when the assertion will fail.
        unblock.send(()).unwrap();
        worker.await.unwrap();
        assert!(
            !early,
            "listener returned before rotated material was committed"
        );
        server.await.unwrap();
        assert_eq!(manager.list(None).unwrap()[0].state, AccountState::Active);
        assert!(access.material_revision().unwrap() > before);
        let spans = exporter.spans();
        let renewal = spans
            .iter()
            .find(|span| span["name"] == "gateway.credential.renewal")
            .unwrap();
        let commit = spans
            .iter()
            .find(|span| {
                span["name"] == "credential.storage"
                    && span["attributes"]["morphiecore.storage.phase"] == "commit"
            })
            .expect("durable commit outlives the listener caller");
        assert_eq!(commit["parent_span_id"], renewal["span_id"]);
        assert_eq!(commit["trace_id"], renewal["trace_id"]);
        assert!(commit["attributes"]["morphiecore.storage.published"] == true);
        assert!(renewal["attributes"]["morphiecore.outcome"] == "cancelled");
        let logs = exporter.logs();
        let caller = logs
            .iter()
            .find(|event| event["name"] == "gateway.credential.caller_finished")
            .unwrap();
        let (start, duration) = (
            commit["time_us"].as_u64().unwrap(),
            commit["duration_us"].as_u64().unwrap(),
        );
        let done = caller["time_us"].as_u64().unwrap();
        assert!(start <= done && done <= start + duration + 2);
        manager.logout("synthetic", "one", false).await.unwrap();
    });
}
#[tokio::test]
async fn oauth_http_and_durable_rotation_share_body_free_exported_context() {
    use axum::{
        Json, Router,
        body::{Body, Bytes},
        routing::{get, post},
    };
    use futures_util::StreamExt;
    use morphiecore_test_support::diagnostics::LogFile;
    use std::{convert::Infallible, time::Duration};

    let token_started = Arc::new(Notify::new());
    let release_token = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let token_calls = calls.clone();
    let userinfo_calls = calls.clone();
    let started = token_started.clone();
    let release = release_token.clone();
    let authority = Router::new()
        .route("/oauth2/token", post(move |form: Bytes| {
            let started = started.clone();
            let release = release.clone();
            assert_eq!(token_calls.fetch_add(1, Ordering::SeqCst), 0);
            assert!(std::str::from_utf8(&form).unwrap().contains("refresh_token=synthetic-refresh"));
            async move {
                let body = futures_util::stream::once(async move {
                    started.notify_one();
                    Ok::<_, Infallible>(Bytes::from_static(b"{"))
                }).chain(futures_util::stream::once(async move {
                    release.notified().await;
                    Ok(Bytes::from_static(br#""access_token":"synthetic-rotated-access",
                        "refresh_token":"synthetic-rotated-refresh","token_type":"Bearer","expires_in":900}"#))
                }));
                ([("content-type", "application/json")], Body::from_stream(body))
            }
        }))
        .route("/oauth2/userinfo", get(move |headers: axum::http::HeaderMap| {
            assert_eq!(userinfo_calls.fetch_add(1, Ordering::SeqCst), 1);
            assert_eq!(headers["authorization"], "Bearer synthetic-rotated-access");
            async { Json(serde_json::json!({"sub":"synthetic-subject"})) }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, authority).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let manager = CredentialManager::new(
        directory.path().join("credentials"),
        vec![Arc::new(Driver {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            hold: false,
            authority: Some(drivers::synthetic_grok(&origin).unwrap()),
        })],
    )
    .unwrap();
    manager
        .login("synthetic", "one", LoginOptions::default(), |_| {})
        .await
        .unwrap();
    let access = manager.bind_access("synthetic", "one").unwrap();
    let revision = access.material_revision().unwrap();
    let mut credentials = crate::Credentials::new();
    credentials.insert_account(
        crate::provider::CredentialBindingId::new("fixture").unwrap(),
        access.clone(),
    );
    let log_file = LogFile::new();
    let sink = crate::diagnostics::Sink::open(&crate::DiagnosticsConfig {
        log_file: log_file.path.clone(),
        timeline: true,
        level: crate::LogLevel::Info,
        generation_usage: false,
        private_bodies: false,
        body_bytes: 1024,
    })
    .unwrap();
    let mut gate = gateway(Limits {
        oauth_scan_interval: Duration::ZERO,
        ..Default::default()
    });
    let state = Arc::get_mut(&mut gate.state).unwrap();
    state.oauth_accounts = credentials.oauth_accounts;
    state.diagnostics = Some(sink.clone());
    state.oauth_accounts[0].provider = Some("fixture-provider".into());
    state.oauth_accounts[0].name = Some("fixture-account".into());
    let storage = tokio_util::task::TaskTracker::new();
    let scanned = gate.state.oauth_scan_complete.notified();
    tokio::pin!(scanned);
    scanned.as_mut().enable();
    let maintenance = {
        let gate = gate.clone();
        let storage = storage.clone();
        tokio::spawn(async move { gate.renew_credentials(&storage).await })
    };
    tokio::time::timeout(Duration::from_secs(3), token_started.notified())
        .await
        .unwrap();
    sink.flush().await;
    assert!(
        log_file
            .spans()
            .iter()
            .all(|span| span["name"] != "credential.http")
    );
    release_token.notify_one();
    tokio::time::timeout(Duration::from_secs(3), scanned)
        .await
        .unwrap();
    gate.shutdown();
    maintenance.await.unwrap();
    storage.close();
    storage.wait().await;
    gate.shutdown_diagnostics().await;
    server.abort();
    let _ = server.await;

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(access.material_revision().unwrap() > revision);
    let spans = log_file.spans();
    let renewal = spans
        .iter()
        .find(|span| span["name"] == "gateway.credential.renewal")
        .unwrap();
    assert_eq!(renewal["attributes"]["morphiecore.outcome"], "renewed");
    let logs = log_file.logs();
    let caller = logs
        .iter()
        .find(|event| event["name"] == "gateway.credential.caller_finished")
        .unwrap();
    assert_eq!(caller["attributes"]["morphiecore.outcome"], "renewed");
    assert_eq!(caller["attributes"]["provider"], "fixture-provider");
    assert_eq!(caller["attributes"]["account"], "fixture-account");
    assert_eq!(caller["attributes"]["profile"], "synthetic");
    assert_eq!(caller["trace_id"], renewal["trace_id"]);
    let client: Vec<_> = spans
        .iter()
        .filter(|span| span["name"] == "credential.http")
        .collect();
    assert_eq!(client.len(), 2);
    for http in client {
        assert_eq!(http["trace_id"], renewal["trace_id"]);
        assert_eq!(http["parent_span_id"], renewal["span_id"]);
        assert_eq!(http["attributes"]["morphiecore.io.outcome"], "eof");
    }
    let export = serde_json::to_string(&log_file.records()).unwrap();
    for value in [
        "synthetic-access",
        "synthetic-refresh",
        "synthetic-rotated-access",
        "synthetic-rotated-refresh",
        "synthetic-subject",
        "synthetic-client",
        "/oauth2/token",
        "/oauth2/userinfo",
        &origin,
    ] {
        assert!(!export.contains(value), "{value}");
    }
}
