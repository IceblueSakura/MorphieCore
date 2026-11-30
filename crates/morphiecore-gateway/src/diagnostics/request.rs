//! Request spans follow body consumption, never just handler completion.
use super::Sink;
use axum::{
    body::{Body, HttpBody},
    response::Response,
};
use bytes::Bytes;
use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tracing::Span;

pub(crate) struct RequestTrace {
    span: Option<Span>,
    status: Option<u16>,
}
impl RequestTrace {
    pub(crate) fn new(sink: &Sink, operation: &'static str, request_id: Option<&str>) -> Self {
        let dispatch = sink.dispatch();
        let span = tracing::dispatcher::with_default(&dispatch, || {
            let span = tracing::info_span!(target: "morphiecore.request", parent: None, "gateway.request",
                "morphiecore.operation" = operation,
                request_id,
                "http.response.status_code" = tracing::field::Empty,
                "morphiecore.delivery.outcome" = tracing::field::Empty);
            span.in_scope(|| {
                tracing::info!(name: "gateway.http.started", target: "morphiecore.request",
                { morphiecore.operation = operation, request_id }, "request started")
            });
            span
        });
        Self {
            span: Some(span),
            status: None,
        }
    }
    pub(crate) fn span(&self) -> Span {
        self.span.as_ref().expect("active request").clone()
    }
    pub(crate) fn response(mut self, response: Response) -> Response {
        self.status = Some(response.status().as_u16());
        self.span
            .as_ref()
            .expect("active request")
            .record("http.response.status_code", response.status().as_u16());
        let (parts, body) = response.into_parts();
        if body.is_end_stream() {
            self.finish("body_complete");
            return Response::from_parts(parts, body);
        }
        Response::from_parts(parts, Body::new(Observed { body, trace: self }))
    }
    fn finish(&mut self, outcome: &'static str) {
        let Some(span) = self.span.take() else {
            return;
        };
        let Some(dispatch) = span.with_subscriber(|(_, dispatch)| dispatch.clone()) else {
            return;
        };
        tracing::dispatcher::with_default(&dispatch, || {
            span.record("morphiecore.delivery.outcome", outcome);
            tracing::info!(name: "gateway.http.finished", target: "morphiecore.request", parent: &span,
                { http.response.status_code = self.status, morphiecore.delivery.outcome = outcome }, "request ended");
            drop(span);
        });
    }
}
impl Drop for RequestTrace {
    fn drop(&mut self) {
        // No EOF observation means consumer closure, not proof of inference cancellation.
        self.finish("consumer_closed");
    }
}
struct Observed {
    body: Body,
    trace: RequestTrace,
}
impl HttpBody for Observed {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.body).poll_frame(cx);
        match &result {
            Poll::Ready(Some(Err(_))) => this.trace.finish("body_error"),
            Poll::Ready(None) => this.trace.finish("body_complete"),
            Poll::Ready(Some(Ok(_))) if this.body.is_end_stream() => {
                this.trace.finish("body_complete")
            }
            _ => {}
        }
        result
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}
