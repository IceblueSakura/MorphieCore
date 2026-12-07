//! Admission, permit lifetime and the single authorized standalone attempt.
use super::{BoundTask, TaskRoute, exchange};
use crate::{
    ApiError, Limits, Runtime, body, diagnostics::Trace, execution::task::PreparedTaskRequest,
    ingress::admission,
};
use axum::{extract::Request, http::HeaderMap, response::Response};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{sync::OwnedSemaphorePermit, time::Instant};

pub(super) struct Admission {
    started: Instant,
    permit: OwnedSemaphorePermit,
    trace: Trace,
}

impl Admission {
    pub(super) fn begin(runtime: &Runtime, request: &Request) -> Result<Self, ApiError> {
        let started = Instant::now();
        let trace = Trace::for_request(runtime.diagnostics.as_ref(), request);
        let permit = admission::acquire_permit(runtime)?;
        Ok(Self {
            started,
            permit,
            trace,
        })
    }

    pub(super) fn deadline(&self, limits: &Limits, timeout_ms: u64) -> Instant {
        self.started
            + limits
                .exchange_timeout
                .min(Duration::from_millis(timeout_ms))
    }
    pub(super) fn routing_span(&self) -> tracing::Span {
        self.trace.routing_span()
    }
    pub(super) async fn upload<H>(
        runtime: &Runtime,
        request: Request,
        limit: usize,
        check_head: impl FnOnce(&HeaderMap, usize) -> Result<H, ApiError>,
    ) -> Result<(Self, H, Vec<u8>), ApiError> {
        let mut admitted = Self::begin(runtime, &request)?;
        let head = check_head(request.headers(), limit)?;
        let bytes = crate::ingress::http::read_body(
            runtime,
            request.into_body(),
            limit,
            admitted.started + runtime.limits.exchange_timeout,
            &mut admitted.trace,
        )
        .await?;
        Ok((admitted, head, bytes))
    }

    pub(super) async fn respond<T: TaskOutput>(
        self,
        runtime: Arc<Runtime>,
        entry: Arc<BoundTask<T::Route>>,
        prepared: PreparedTaskRequest,
        output: T,
    ) -> Result<Response, ApiError> {
        let (_, _, execution) = entry.route.delivery();
        let timeout_ms = execution.timeout_ms;
        let response_type = output.response_type();
        self.respond_with(
            &runtime,
            timeout_ms,
            response_type,
            Exchange {
                runtime: runtime.clone(),
                entry,
                prepared,
                output,
            },
        )
        .await
    }

    pub(super) async fn respond_with(
        self,
        runtime: &Runtime,
        timeout_ms: u64,
        response_type: body::ResponseType,
        producer: impl body::Produce,
    ) -> Result<Response, ApiError> {
        let deadline = self.deadline(&runtime.limits, timeout_ms);
        body::respond_producer(
            producer,
            response_type,
            runtime.limits.clone(),
            deadline,
            runtime.shutdown.clone(),
            self.permit,
            self.trace,
        )
        .await
    }
}

pub(super) trait TaskOutput: Send + 'static {
    type Route: TaskRoute + Send + Sync + 'static;

    fn response_type(&self) -> body::ResponseType;
    fn expected_status(&self, _entry: &BoundTask<Self::Route>) -> u16 {
        200
    }
    fn receive_limit(
        &self,
        entry: &BoundTask<Self::Route>,
        limits: &Limits,
        wire_limit: usize,
    ) -> usize;
    fn publish(
        self,
        receiver: exchange::Receiver,
        entry: &BoundTask<Self::Route>,
        limits: &Limits,
        lane: &body::Lane<'_>,
        trace: &mut Trace,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
}

struct Exchange<T: TaskOutput> {
    runtime: Arc<Runtime>,
    entry: Arc<BoundTask<T::Route>>,
    prepared: PreparedTaskRequest,
    output: T,
}

impl<T: TaskOutput> body::Produce for Exchange<T> {
    async fn produce(
        self,
        limits: &Limits,
        deadline: Instant,
        lane: &body::Lane<'_>,
        trace: &mut Trace,
    ) -> Result<(), ApiError> {
        let Self {
            runtime,
            entry,
            prepared,
            output,
        } = self;
        let (model, upstream, execution) = entry.route.delivery();
        trace.begin_candidate(1);
        trace.models(model, upstream);
        let result = async {
            let limit = output.receive_limit(
                &entry,
                limits,
                limits.response_bytes.min(execution.response_body_limit),
            );
            let receiver = exchange::send_with_status(
                &runtime,
                &entry,
                prepared,
                deadline,
                limit,
                trace,
                output.expected_status(&entry),
            )
            .await?;
            output.publish(receiver, &entry, limits, lane, trace).await
        }
        .await;
        trace.end_candidate(result.as_ref().err().map(|e| e.diagnostic_code()), false);
        result.map_err(|error| error.bound_task_retry_hint(limits.retry_hint_horizon))
    }
}
