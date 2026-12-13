//! Upstream evidence for one selected Generation target across both sends.
use crate::{ApiError, routing::executors::FailureObservation};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::Instant;

#[derive(Default)]
struct FailureState {
    /// The first failure time survives later classification and error-body cleanup.
    head: Option<FailureObservation>,
    /// A later I/O interruption does not replace the classified upstream failure.
    interruption: Option<FailureObservation>,
    material_revision: Option<u64>,
    previous: Vec<FailureObservation>,
}

#[derive(Default)]
pub(crate) struct Observations {
    failures: Mutex<FailureState>,
    waiting_upstream: AtomicBool,
}

impl Observations {
    pub(super) fn bind_material(&self, revision: Option<u64>) {
        self.failures
            .lock()
            .expect("failure state")
            .material_revision = revision;
    }

    pub(super) fn material_revision(&self) -> Option<u64> {
        self.failures
            .lock()
            .expect("failure state")
            .material_revision
    }

    pub(super) fn head(&self) -> Option<FailureObservation> {
        self.failures.lock().expect("failure state").head
    }

    pub(super) fn first_failure_at(&self) -> Option<Instant> {
        let state = self.failures.lock().expect("failure state");
        state.head.or(state.interruption).map(|failure| failure.at)
    }

    /// A timer winning a select drops the read before local delivery starts.
    pub(super) async fn wait<T>(&self, io: impl Future<Output = T>) -> T {
        struct Waiting<'a>(&'a AtomicBool);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        self.waiting_upstream.store(true, Ordering::Release);
        let _waiting = Waiting(&self.waiting_upstream);
        io.await
    }

    pub(super) fn retain_attempt(&self, error: ApiError) {
        self.failures
            .lock()
            .expect("failure state")
            .retain(Some(error));
    }
    pub(super) fn observe_failure(&self, error: ApiError) {
        let mut failures = self.failures.lock().expect("failure state");
        let material_revision = failures.material_revision;
        let observation = failures.head.get_or_insert_with(|| FailureObservation {
            error,
            at: Instant::now(),
            material_revision,
        });
        observation.error = error;
    }
    pub(super) fn observe_interruption(&self, error: ApiError) {
        let mut failures = self.failures.lock().expect("failure state");
        let material_revision = failures.material_revision;
        failures
            .interruption
            .get_or_insert_with(|| FailureObservation {
                error,
                at: Instant::now(),
                material_revision,
            });
    }
    pub(super) fn take_failures(&self, final_error: Option<ApiError>) -> Vec<FailureObservation> {
        let mut state = self.failures.lock().expect("failure state");
        state.retain(final_error);
        std::mem::take(&mut state.previous)
    }
    pub(crate) fn timeout_error(&self) -> ApiError {
        let observed = {
            let failures = self.failures.lock().expect("failure state");
            failures.interruption.or(failures.head)
        };
        if let Some(failure) = observed {
            failure.error
        } else if self.waiting_upstream.load(Ordering::Acquire) {
            ApiError::transport_fact(crate::transport::http::TransportError::Timeout)
        } else {
            ApiError::timeout()
        }
    }
}

impl FailureState {
    fn retain(&mut self, final_error: Option<ApiError>) {
        self.previous.extend(self.head.take());
        self.previous.extend(self.interruption.take());
        if let Some(error) = final_error
            && error.recovery.affects_health
            && !self.previous.iter().any(|failure| failure.error == error)
        {
            self.previous.push(FailureObservation {
                error,
                at: Instant::now(),
                material_revision: self.material_revision,
            });
        }
    }
}
