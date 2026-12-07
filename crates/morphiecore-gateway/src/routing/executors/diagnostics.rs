use super::{Class, Instant};
use tracing::Span;

#[derive(Clone, Copy)]
pub(crate) struct CandidateLog<'a> {
    pub span: &'a Span,
    pub provider: &'a str,
    pub account: Option<&'a str>,
}

impl<'a> CandidateLog<'a> {
    pub(crate) fn generation(span: &'a Span, candidate: &'a crate::BoundCandidate) -> Self {
        Self {
            span,
            provider: candidate.provider.id.as_str(),
            account: candidate.account.as_deref(),
        }
    }
}

pub(super) enum Phase {
    Started(Instant),
    Extended(Instant),
    Blocked,
    Released(&'static str),
}

impl CandidateLog<'_> {
    pub(super) fn cooldown(self, class: Class, phase: Phase, until: Instant, now: Instant) {
        let Some(dispatch) = self.span.with_subscriber(|(_, dispatch)| dispatch.clone()) else {
            return;
        };
        let (phase, reason, failure_at) = match phase {
            Phase::Started(at) => ("started", None, Some(at)),
            Phase::Extended(at) => ("extended", None, Some(at)),
            Phase::Blocked => ("blocked", None, None),
            Phase::Released(reason) => ("released", Some(reason), None),
        };
        let class_name = match class {
            Class::Auth => "auth",
            Class::Quota => "quota",
            Class::Transient => "transient",
            Class::RateLimit => "rate_limit",
            Class::Permission => "permission",
        };
        tracing::dispatcher::with_default(&dispatch, || {
            let wall_now = crate::diagnostics::timestamp_us();
            // Routing uses monotonic time; translate only for log correlation.
            let wall = |instant: Instant| {
                wall_now
                    .saturating_add(instant.saturating_duration_since(now).as_micros() as u64)
                    .saturating_sub(now.saturating_duration_since(instant).as_micros() as u64)
            };
            tracing::info!(name: "gateway.routing.cooldown", target: "morphiecore.routing", parent: self.span,
                {
                    provider = self.provider,
                    account = self.account,
                    cooldown.phase = phase,
                    cooldown.class = class_name,
                    cooldown.scope = if class.scope() == 0 { "account" } else { "target" },
                    cooldown.expires_at_us = wall(until),
                    cooldown.failure_at_us = failure_at.map(wall),
                    cooldown.release_reason = reason,
                }, "routing cooldown observed");
        });
    }
}
