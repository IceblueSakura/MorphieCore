use super::*;
use morphiecore::account::Account;
use morphiecore::credential::{
    AuthDriver, Credential, DriverFuture, Grant, LoginObserver, LoginOptions, PendingRenewal,
    Renewal, VerifiedIdentity,
};
use morphiecore::provider::AuthScheme;
use morphiecore_test_support::filesystem;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn command(args: &[&str]) -> Command {
    let selected: Vec<_> = if args.contains(&"--account") {
        args.to_vec()
    } else {
        args.iter()
            .copied()
            .chain(["--account", "primary"])
            .collect()
    };
    Options::try_parse_from(std::iter::once("upstream").chain(selected))
        .unwrap()
        .command
}
#[test]
fn shared_metadata_selects_targets_without_cli_endpoint_overrides() {
    let plan = command(&["models", "deepseek"]).plan().unwrap();
    assert_eq!(plan.provider.origin.as_str(), "https://api.deepseek.com");
    assert_eq!(
        plan.provider.entry(plan.operation).unwrap().path.as_str(),
        "/models"
    );
    assert!(plan.probe.is_none());
    let plan = command(&[
        "probe",
        "deepseek",
        "--protocol",
        "openai-chat",
        "--model",
        "not-in-catalog",
    ])
    .plan()
    .unwrap();
    assert_eq!(
        plan.provider.entry(plan.operation).unwrap().path.as_str(),
        "/beta/chat/completions"
    );
    assert_eq!(
        plan.probe.unwrap().body,
        json!({"model":"not-in-catalog","messages":[{"role":"user","content":"Reply with the single word OK."}],"stream":false})
    );
    let plan = command(&[
        "probe",
        "chatgpt",
        "--protocol",
        "openai-responses",
        "--model",
        "new-model",
    ])
    .plan()
    .unwrap();
    assert_eq!(
        plan.probe.unwrap().body,
        json!({"model":"new-model","input":[{"role":"user","content":"Reply with the single word OK."}],"stream":true,"store":false})
    );
    for args in [
        vec!["models", "unknown"],
        vec!["models", "aliyun-tokenplan-cn"],
        vec![
            "probe",
            "google",
            "--protocol",
            "openai-responses",
            "--model",
            "x",
        ],
        vec![
            "probe",
            "chatgpt",
            "--protocol",
            "openai-chat",
            "--model",
            "new",
        ],
    ] {
        assert!(command(&args).plan().is_err());
    }
    let api_key = command(&[
        "probe",
        "openai",
        "--protocol",
        "openai-responses",
        "--model",
        "new",
    ])
    .plan()
    .unwrap();
    assert_eq!(api_key.provider.origin.as_str(), "https://api.openai.com");
    assert_eq!(api_key.probe.unwrap().body["stream"], false);
    for args in [
        vec!["models", "deepseek"],
        vec!["models", "openai", "--api-key", "one"],
        vec!["models", "deepseek", "--protocol", "openai-chat"],
        vec!["models", "deepseek", "--origin", "https://other.invalid"],
        vec!["models", "deepseek", "--path", "/other"],
        vec!["models", "deepseek", "--auth", "bearer"],
        vec!["models", "deepseek", "--api-key", "one", "--account", "two"],
    ] {
        assert!(Options::try_parse_from(std::iter::once("upstream").chain(args)).is_err());
    }
}
#[test]
fn native_probe_paths_and_headers_follow_the_shared_entries() {
    for (provider, protocol, path, auth, body) in [
        (
            "opencode-go",
            "anthropic",
            "/inference/go/anthropic/v1/messages",
            AuthScheme::ApiKeyHeader("x-api-key"),
            json!({"model":"new","messages":[{"role":"user","content":"Reply with the single word OK."}],"max_tokens":1024,"stream":false}),
        ),
        (
            "google",
            "google",
            "/v1/interactions",
            AuthScheme::ApiKeyHeader("x-goog-api-key"),
            json!({"model":"new","input":"Reply with the single word OK.","store":false,"stream":false}),
        ),
    ] {
        let plan = command(&["probe", provider, "--protocol", protocol, "--model", "new"])
            .plan()
            .unwrap();
        let entry = plan.provider.entry(plan.operation).unwrap();
        assert_eq!(entry.path.as_str(), path);
        assert_eq!(entry.auth, auth);
        assert_eq!(plan.probe.unwrap().body, body);
    }
    for model in ["", "x y", "x\ny"] {
        assert!(
            command(&["probe", "google", "--protocol", "google", "--model", model])
                .plan()
                .is_err()
        );
    }
}
fn probe(bytes: &[u8], protocol: Protocol) -> Result<Value, Error> {
    wire::prepare(protocol, "new", false)?.complete(bytes)
}

#[test]
fn google_decision_rejects_contradictory_reports() {
    let answer = json!({"type":"noul","noul":0.9,"confidence":0.9});
    for invalid in [
        json!({"answers":{"0":answer},"prompt_feedback":{"block_reason":"safety"}}),
        json!({"answers":{"0":{"type":"noul","noul":0.9,"confidence":0.1}}}),
        json!({"answers":{},"prompt_feedback":{"block_reason":"safety"}}),
        json!({"answers":{"0":answer},"usage":{"total_output_tokens":1}}),
    ] {
        assert!(probe(invalid.to_string().as_bytes(), Protocol::GoogleDecisions).is_err());
    }
}

#[test]
fn decision_probe_uses_native_shape_and_requires_the_requested_answer() {
    for (provider, protocol, name, path, input_key, answer) in [
        (
            "openai",
            Protocol::OpenaiDecisions,
            "openai-decisions",
            "/v1/decisions",
            "input",
            json!([{"name":"damaged","type":"predicate","probability":0.9}]),
        ),
        (
            "typesafe",
            Protocol::TypesafeSystemOne,
            "typesafe-system-one",
            "/v1/systemone",
            "state",
            json!({"damaged":{"type":"noul","noul":0.9}}),
        ),
        (
            "google",
            Protocol::GoogleDecisions,
            "google-decisions",
            "/v1beta/decisions",
            "input",
            json!({"0":{"type":"noul","noul":0.9,"confidence":0.9}}),
        ),
    ] {
        let plan = command(&["probe", provider, "--protocol", name, "--model", "new"])
            .plan()
            .unwrap();
        assert_eq!(
            plan.provider.entry(plan.operation).unwrap().path.as_str(),
            path
        );
        let prepared = plan.probe.unwrap();
        let body = &prepared.body;
        assert_eq!(body[input_key], "The package arrived with a broken screen.");
        assert!(body.get("stream").is_none());
        let question = if protocol == Protocol::OpenaiDecisions {
            assert_eq!(body["questions"][0]["name"], "damaged");
            &body["questions"][0]
        } else if protocol == Protocol::GoogleDecisions {
            &body["questions"]["0"]
        } else {
            &body["questions"]["damaged"]
        };
        assert_eq!(question["instructions"], "Was the item damaged on arrival?");
        let native = json!({"model":"actual","answers":answer,"usage":{
            "input_tokens":20, "output_tokens":0, "total_tokens":20,
            "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},
            "output_tokens_details":{"reasoning_tokens":0}
        }});
        let key = if protocol == Protocol::GoogleDecisions {
            r#""0""#
        } else {
            r#""damaged""#
        };
        let unbound = native.to_string().replace(key, r#""different""#);
        assert!(probe(unbound.as_bytes(), protocol).is_err());
        let report = prepared.complete(native.to_string().as_bytes()).unwrap();
        let kind = if protocol == Protocol::OpenaiDecisions {
            "predicate"
        } else {
            "noul"
        };
        assert_eq!(report, json!({"completed":true,"answers":1,"type":kind}));
    }
}

#[tokio::test]
async fn diagnostics_select_only_the_configured_named_account_without_alias_bypass() {
    let directory = filesystem::private_directory();
    let manager = CredentialManager::new(directory.path(), vec![]).unwrap();
    let first = manager
        .add_api_key(
            "deepseek",
            "one",
            Secret::new("synthetic-first".into()).unwrap(),
        )
        .unwrap();
    manager
        .add_api_key(
            "deepseek",
            "two",
            Secret::new("synthetic-second".into()).unwrap(),
        )
        .unwrap();
    let accounts: Accounts =
        serde_json::from_value(json!({"version":1,"providers":{"deepseek":{"accounts":[
            {"name":"primary","enabled":true,"credential":{"alias":"one"}},
            {"name":"backup","enabled":true,"credential":{"alias":"two"}}
        ]}}}))
        .unwrap();
    accounts.validate().unwrap();
    assert!(
        accounts.account("deepseek", "one").is_err(),
        "a credential locator is not an account name"
    );
    let (provider, primary) = accounts.account("deepseek", "primary").unwrap();
    let pinned = primary.bind(provider, &manager).unwrap();
    assert_eq!(
        credential(&pinned.credential).await.unwrap().0.expose(),
        "synthetic-first"
    );
    manager
        .set_api_key_enabled("deepseek", "one", first.revision, false)
        .unwrap();
    assert!(credential(&pinned.credential).await.is_err());
    let selected = command(&["models", "deepseek", "--account", "backup"]);
    let (provider, backup) = accounts
        .account("deepseek", &selected.target().account)
        .unwrap();
    let bound = backup.bind(provider, &manager).unwrap();
    assert_eq!(
        credential(&bound.credential).await.unwrap().0.expose(),
        "synthetic-second"
    );
}
#[test]
fn model_json_rejects_duplicate_keys_and_detects_nested_secrets() {
    let value = wire::decode(br#"{"data":[{"id":"new","metadata":{"context":123}}],"has_more":true,"last_id":"new","nextPageToken":"opaque"}"#).unwrap();
    assert!(wire::decode(br#"{"data":[],"data":[]}"#).is_err());
    assert!(contains_secret(
        &json!({"metadata":{"key":"synthetic-secret"}}),
        "synthetic-secret"
    ));
    assert!(!contains_secret(&value, "synthetic-secret"));
}
fn response() -> Value {
    json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"OK"}]}]})
}
#[test]
fn failed_probe_reports_only_closed_upstream_error_codes() {
    for event in [
        json!({"type":"error","code":"subscription_sharing_unsupported_capability","message":"private upstream detail"}),
        json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_unsupported_capability","message":"private upstream detail"}}}),
    ] {
        let bytes = format!("data: {event}\n\n");
        let error = wire::responses_stream(bytes.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("SharingCapability"));
        assert!(!error.to_string().contains("private upstream detail"));
    }
}
#[test]
fn probe_success_requires_text_and_an_honest_terminal() {
    for (protocol, source) in [
        (
            Protocol::OpenaiChat,
            json!({"choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}]}),
        ),
        (Protocol::OpenaiResponses, response()),
        (
            Protocol::Anthropic,
            json!({"type":"message","role":"assistant","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn"}),
        ),
        (
            Protocol::Google,
            json!({"status":"completed","steps":[{"type":"thought","summary":[{"type":"text","text":"private thought"}]},{"type":"model_output","content":[{"type":"text","text":"OK"}]}]}),
        ),
    ] {
        assert_eq!(
            probe(&serde_json::to_vec(&source).unwrap(), protocol).unwrap(),
            json!({"completed":true,"text_bytes":2})
        );
    }
    for source in [
        json!({"status":"incomplete","output":[]}),
        json!({"status":"completed","output":[]}),
        json!({"status":"failed","output":[]}),
    ] {
        assert!(
            probe(
                &serde_json::to_vec(&source).unwrap(),
                Protocol::OpenaiResponses
            )
            .is_err()
        );
    }
    assert!(probe(br#"{"choices":[{"message":{"role":"assistant","content":"partial"},"finish_reason":"length"}]}"#,Protocol::OpenaiChat).is_err());
    let terminal = format!(
        "event: response.completed\ndata: {}\n\n",
        json!({"type":"response.completed","response":response()})
    );
    assert!(wire::responses_stream(terminal.as_bytes()).is_ok());
    assert!(wire::responses_stream(format!("{terminal}data: [DONE]\n\n").as_bytes()).is_ok());
    for stream in [
        terminal.trim_end().to_owned(),
        format!("{terminal}{terminal}"),
        format!("{terminal}event: error\ndata: [DONE]\n\n"),
        format!("{terminal}data: [DONE]\n\ndata: [DONE]\n\n"),
        format!("{terminal}data: {{\"type\":\"error\"}}\n\n"),
        "data: [DONE]\n\n".into(),
        "data: {\"type\":\"response.failed\"}\n\n".into(),
        "event: wrong\ndata: {\"type\":\"response.completed\"}\n\n".into(),
    ] {
        assert!(wire::responses_stream(stream.as_bytes()).is_err());
    }
}

#[test]
fn siwc_summary_must_not_replace_closed_message_text_or_identity() {
    let mut summary = response();
    summary["output"][0]["id"] = json!("m");
    let done =
        json!({"type":"response.output_item.done","output_index":0,"item":summary["output"][0]});
    let check = |output: Value| {
        let terminal =
            json!({"type":"response.completed","response":{"status":"completed","output":output}});
        wire::responses_stream(format!("data: {done}\n\ndata: {terminal}\n\n").as_bytes())
    };
    let output = summary["output"].clone();
    assert!(check(json!([{"type":"reasoning"},output[0]])).is_err());
    for valid in [json!([]), output.clone()] {
        assert_eq!(
            check(valid).unwrap(),
            json!({"completed":true,"text_bytes":2})
        );
    }
    for (field, value) in [("/0/id", "other"), ("/0/content/0/text", "NO")] {
        let mut changed = output.clone();
        *changed.pointer_mut(field).unwrap() = json!(value);
        assert!(check(changed).is_err(), "{field}");
    }
}

struct Driver {
    refreshes: AtomicUsize,
    expired: bool,
    renewal: Renew,
}
enum Renew {
    Verified,
    InvalidGrant,
    Pending(Mutex<Option<CredentialError>>),
}
fn grant(access: &str, expiry: Option<u64>) -> Grant {
    Grant {
        identity: VerifiedIdentity {
            subject: "synthetic-person".into(),
            scope: None,
        },
        credential: Credential {
            access: Secret::new(access.into()).unwrap(),
            refresh: Some(Secret::new("synthetic-refresh".into()).unwrap()),
            id_token: None,
            expires_at: expiry,
            scopes: None,
        },
    }
}
impl AuthDriver for Driver {
    fn profile(&self) -> &'static str {
        "grok"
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
        _: morphiecore::credential::RegistrationContext<'a>,
    ) -> DriverFuture<'a, Grant> {
        Box::pin(async move { Ok(grant("synthetic-old-access", self.expired.then_some(1))) })
    }
    fn can_refresh(&self) -> bool {
        true
    }
    fn renew<'a>(
        &'a self,
        _: &'a str,
        _: &'a VerifiedIdentity,
        _: &'a Credential,
    ) -> DriverFuture<'a, Renewal> {
        Box::pin(async move {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            match self.renewal {
                Renew::InvalidGrant => Err(CredentialError::InvalidGrant),
                Renew::Verified => Ok(Renewal::Verified(grant("synthetic-new-access", None))),
                Renew::Pending(_) => Ok(Renewal::Pending(PendingRenewal {
                    credential: grant("synthetic-pending", None).credential,
                    verify_id_token: false,
                    requires_manual_verification: false,
                })),
            }
        })
    }
    fn verify_renewal<'a>(
        &'a self,
        _: &'a str,
        identity: &'a VerifiedIdentity,
        _: &'a PendingRenewal,
    ) -> DriverFuture<'a, VerifiedIdentity> {
        Box::pin(async move {
            let Renew::Pending(first_error) = &self.renewal else {
                panic!("unexpected renewal verification");
            };
            if let Some(error) = first_error.lock().unwrap().take() {
                return Err(error);
            }
            Ok(identity.clone())
        })
    }
}
#[tokio::test]
async fn probe_only_resumes_transient_pending_verification() {
    for (error, transient) in [
        (CredentialError::Denied, false),
        (CredentialError::Network, true),
    ] {
        let directory = filesystem::private_directory();
        let driver = Arc::new(Driver {
            refreshes: AtomicUsize::new(0),
            expired: true,
            renewal: Renew::Pending(Mutex::new(Some(error))),
        });
        let manager = CredentialManager::new(directory.path(), vec![driver.clone()]).unwrap();
        manager
            .login("grok", "one", LoginOptions::default(), |_| {})
            .await
            .unwrap();
        let binding = AccountCredential::OAuth(manager.bind_access("grok", "one").unwrap());
        let failure = manager.refresh("grok", "one").await.unwrap_err();
        assert_eq!(
            failure,
            if transient {
                CredentialError::Network
            } else {
                CredentialError::Denied
            }
        );
        let result = credential(&binding).await;
        assert_eq!(driver.refreshes.load(Ordering::SeqCst), 1);
        if transient {
            let (access, refreshed) = result.unwrap();
            assert!(refreshed);
            assert_eq!(access.expose(), "synthetic-pending");
        } else {
            assert!(result.is_err());
            assert!(manager.refresh("grok", "one").await.is_ok());
        }
    }
}
#[tokio::test]
async fn expired_oauth_refreshes_once_through_manager_and_persists_without_rebinding_identity() {
    for (expired, fail) in [(true, false), (false, false), (true, true)] {
        let directory = filesystem::private_directory();
        let driver = Arc::new(Driver {
            refreshes: AtomicUsize::new(0),
            expired,
            renewal: if fail {
                Renew::InvalidGrant
            } else {
                Renew::Verified
            },
        });
        let manager = CredentialManager::new(directory.path(), vec![driver.clone()]).unwrap();
        let refreshes = &driver.refreshes;
        manager
            .login("grok", "one", LoginOptions::default(), |_| {})
            .await
            .unwrap();
        let account = Account {
            name: "primary".into(),
            enabled: true,
            base_url: None,
            credential: morphiecore::account::CredentialRef {
                alias: "one".into(),
            },
        };
        let bound = account
            .bind(catalog::get("grok").unwrap(), &manager)
            .unwrap();
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);
        let result = credential(&bound.credential).await;
        assert_eq!(refreshes.load(Ordering::SeqCst), usize::from(expired));
        if fail {
            assert!(matches!(
                result,
                Err(Error::Credential(CredentialError::InvalidGrant))
            ));
            assert!(
                manager
                    .bind_access("grok", "one")
                    .unwrap()
                    .borrow()
                    .is_err()
            );
        } else {
            let (secret, refreshed) = result.unwrap();
            assert_eq!(refreshed, expired);
            assert_eq!(
                secret.expose(),
                if expired {
                    "synthetic-new-access"
                } else {
                    "synthetic-old-access"
                }
            );
            let (_, again) = credential(&bound.credential).await.unwrap();
            assert!(!again);
            assert_eq!(refreshes.load(Ordering::SeqCst), usize::from(expired));
        }
    }
}
