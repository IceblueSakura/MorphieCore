//! Listener-owned credential maintenance, independent of inference and routing.
#[cfg(test)]
mod tests;
use super::Gateway;
use super::startup::credentials::RenewalAccount;
use crate::diagnostics::Sink;
use serde_json::Value;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::Level;
use tracing::{Dispatch, Instrument, Span, instrument::WithSubscriber};

struct RenewalTrace {
    span: Option<Span>,
    dispatch: Dispatch,
}

impl RenewalTrace {
    fn new(sink: Option<&super::diagnostics::Sink>) -> Self {
        let dispatch = sink.map_or_else(Dispatch::none, |sink| sink.dispatch());
        let span = sink.map(|_| {
            tracing::dispatcher::with_default(&dispatch, || {
                tracing::info_span!(target: "morphiecore.credential", parent: None,
                    "gateway.credential.renewal", "morphiecore.outcome" = tracing::field::Empty)
            })
        });
        Self { span, dispatch }
    }

    fn finish(&mut self, outcome: &'static str, renewed: Option<&RenewalAccount>) {
        if let Some(span) = self.span.take() {
            tracing::dispatcher::with_default(&self.dispatch, || {
                span.record("morphiecore.outcome", outcome);
                tracing::info!(name: "gateway.credential.caller_finished",
                    target: "morphiecore.credential", parent: &span,
                    {
                        morphiecore.outcome = outcome,
                        profile = renewed.map(|account| account.binding.profile()),
                        provider = renewed.and_then(|account| account.provider.as_deref()),
                        account = renewed.and_then(|account| account.name.as_deref()),
                    }, "renewal caller ended");
                drop(span);
            });
        }
    }
}

impl Drop for RenewalTrace {
    fn drop(&mut self) {
        self.finish("cancelled", None);
    }
}

impl Gateway {
    pub(super) async fn renew_credentials(&self, storage_tasks: &tokio_util::task::TaskTracker) {
        let mut accounts: Vec<(RenewalAccount, Instant)> = self
            .state
            .oauth_accounts
            .iter()
            .cloned()
            .map(|binding| (binding, Instant::now()))
            .collect();
        if accounts.is_empty() {
            return;
        }
        let policy = &self.state.limits;
        if policy.oauth_renewal_timeout.is_zero() {
            self.state.shutdown.cancelled().await;
            return;
        }
        // Zero disables periodic scans, not the startup check or shutdown.
        let mut ticks = (!policy.oauth_scan_interval.is_zero()).then(|| {
            let mut ticks = tokio::time::interval_at(
                Instant::now() + policy.oauth_scan_interval,
                policy.oauth_scan_interval,
            );
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            ticks
        });
        loop {
            if self.state.shutdown.is_cancelled() {
                return;
            }
            for (account, next_attempt) in &mut accounts {
                if self.state.shutdown.is_cancelled() {
                    return;
                }
                if Instant::now() < *next_attempt {
                    continue;
                }
                let mut trace = RenewalTrace::new(self.state.diagnostics.as_ref());
                let refresh = account
                    .binding
                    .refresh_if_due(policy.oauth_refresh_ahead_seconds, storage_tasks)
                    .instrument(trace.span.clone().unwrap_or_else(Span::none))
                    .with_subscriber(trace.dispatch.clone());
                let result = tokio::select! {
                    biased;
                    _ = self.state.shutdown.cancelled() => return,
                    result = tokio::time::timeout(
                        policy.oauth_renewal_timeout,
                        refresh,
                    ) => result,
                };
                let outcome = match result {
                    Ok(Ok(true)) => {
                        // Short-lived replacement grants must not cause a refresh storm.
                        *next_attempt = Instant::now() + policy.oauth_minimum_renewal_interval;
                        "renewed"
                    }
                    Ok(Ok(false)) => "skipped",
                    Ok(Err(crate::credential::CredentialError::Busy)) => {
                        *next_attempt = Instant::now() + policy.oauth_failed_renewal_delay;
                        "busy"
                    }
                    failure @ (Ok(Err(_)) | Err(_)) => {
                        // A delay never restores uncertain material; the credential
                        // manager alone decides whether pending verification may resume.
                        *next_attempt = Instant::now() + policy.oauth_failed_renewal_delay;
                        use crate::credential::CredentialError as Error;
                        let (severity, code) = match failure {
                            Err(_) | Ok(Err(Error::Timeout)) => {
                                (Level::WARN, "oauth.renewal_timeout")
                            }
                            Ok(Err(Error::Network | Error::Unreachable)) => {
                                (Level::WARN, "oauth.renewal_network")
                            }
                            Ok(Err(Error::IdentityMismatch)) => {
                                (Level::ERROR, "oauth.identity_mismatch")
                            }
                            Ok(Err(Error::PersistenceUncertain | Error::Storage)) => {
                                (Level::ERROR, "oauth.persistence")
                            }
                            Ok(Err(
                                Error::InvalidGrant
                                | Error::GrantExpired
                                | Error::GrantReused
                                | Error::GrantRevoked
                                | Error::LoginRequired,
                            )) => (Level::ERROR, "oauth.login_required"),
                            Ok(Err(_)) => (Level::ERROR, "oauth.renewal_rejected"),
                            Ok(Ok(_)) => unreachable!("successful renewal handled"),
                        };
                        if let Some(sink) = &self.state.diagnostics {
                            let mut attributes = vec![
                                ("error.type", Value::from(code)),
                                ("stage", Value::from("credential_renewal")),
                                ("profile", Value::from(account.binding.profile().to_owned())),
                            ];
                            if let Some(provider) = &account.provider {
                                attributes.push(("provider", Value::from(provider.clone())));
                            }
                            if let Some(name) = &account.name {
                                attributes.push(("account", Value::from(name.clone())));
                            }
                            sink.emit(
                                "gateway.credential.failure",
                                severity,
                                trace.span.as_ref().map(Sink::link).unwrap_or_default(),
                                attributes,
                                Value::Null,
                            );
                        } else {
                            eprintln!(
                                "OAuth automatic renewal failed; inspect morphiecore-auth status"
                            );
                        }
                        if code == "oauth.renewal_timeout" {
                            "timeout"
                        } else {
                            "failed"
                        }
                    }
                };
                trace.finish(outcome, (outcome == "renewed").then_some(&*account));
            }
            #[cfg(test)]
            self.state.oauth_scan_complete.notify_waiters();
            tokio::select! {
                biased;
                _ = self.state.shutdown.cancelled() => return,
                _ = async {
                    match &mut ticks {
                        Some(ticks) => { ticks.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {},
            }
        }
    }
}
