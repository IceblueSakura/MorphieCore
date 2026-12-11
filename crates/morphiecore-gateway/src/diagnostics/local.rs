//! Scoped tracing subscriber and bounded, best-effort local JSONL output.
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tracing::{
    Event, Level, Span,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    Layer, Registry,
    filter::filter_fn,
    layer::{Context, SubscriberExt},
    registry::LookupSpan,
};

/// Append-only diagnostics at an operator-selected local path.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsConfig {
    pub log_file: PathBuf,
    #[serde(default)]
    pub level: LogLevel,
    /// Record completed spans as well as ordinary events.
    #[serde(default)]
    pub timeline: bool,
    #[serde(default)]
    pub generation_usage: bool,
    #[serde(default)]
    pub private_bodies: bool,
    #[serde(default = "body_bytes")]
    pub body_bytes: usize,
}

fn body_bytes() -> usize {
    16 << 10
}

impl DiagnosticsConfig {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.log_file.file_name().is_none() || !(1024..=64 << 10).contains(&self.body_bytes) {
            return Err(io::Error::other("invalid diagnostics path or body bound"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}
impl LogLevel {
    fn allows(self, level: Level) -> bool {
        level
            <= match self {
                Self::Error => Level::ERROR,
                Self::Warn => Level::WARN,
                Self::Info => Level::INFO,
                Self::Debug => Level::DEBUG,
            }
    }
}

pub(crate) type Fields = Vec<(&'static str, Value)>;

fn serialize_fields<S: Serializer>(fields: &Fields, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(fields.len()))?;
    for (key, value) in fields {
        map.serialize_entry(key, value)?;
    }
    map.end()
}

pub(crate) fn timestamp_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct Link {
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    span_id: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_span_id: Option<NonZeroU64>,
}
impl Link {
    pub(super) fn root(&self) -> Self {
        Self {
            trace_id: self.trace_id,
            span_id: self.trace_id,
            parent_span_id: None,
        }
    }
}

#[derive(Serialize)]
struct Entry {
    kind: &'static str,
    name: &'static str,
    level: &'static str,
    time_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_us: Option<u64>,
    #[serde(flatten)]
    link: Link,
    #[serde(serialize_with = "serialize_fields")]
    attributes: Fields,
    #[serde(skip_serializing_if = "Value::is_null")]
    body: Value,
}
impl Entry {
    fn event(
        name: &'static str,
        level: Level,
        link: Link,
        attributes: Fields,
        body: Value,
    ) -> Self {
        Self {
            kind: "event",
            name,
            level: level.as_str(),
            time_us: timestamp_us(),
            duration_us: None,
            link,
            attributes,
            body,
        }
    }
}

#[derive(Default)]
struct FieldsVisitor(Fields);
impl Visit for FieldsVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name(), value.into()));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name(), value.into()));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name(), value.into()));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name(), value.into()));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.push((field.name(), value.into()));
    }
    // Only explicitly typed application fields cross this boundary. Debug and
    // Error formatters can contain third-party URLs, credentials or bodies.
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

struct SpanInfo {
    link: Link,
    timing: Option<(u64, Instant)>,
    attributes: Fields,
    request_id: Option<Arc<str>>,
}

struct LocalLayer {
    output: Output,
    next: AtomicU64,
    timeline: bool,
}
impl Layer<Registry> for LocalLayer {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, Registry>) {
        let span = ctx.span(id).expect("registered span");
        let parent = span.parent().and_then(|p| {
            let ext = p.extensions();
            let parent = ext.get::<SpanInfo>()?;
            Some((parent.link, parent.request_id.clone()))
        });
        let span_id = NonZeroU64::new(self.next.fetch_add(1, Ordering::Relaxed));
        let mut fields = FieldsVisitor::default();
        if self.timeline || parent.is_none() {
            attrs.record(&mut fields);
        }
        let request_id = parent.as_ref().and_then(|(_, id)| id.clone()).or_else(|| {
            fields.0.iter().find_map(|(key, value)| {
                (*key == "request_id")
                    .then(|| value.as_str())
                    .flatten()
                    .map(Arc::from)
            })
        });
        let link = Link {
            trace_id: parent
                .as_ref()
                .and_then(|(link, _)| link.trace_id)
                .or(span_id),
            parent_span_id: parent.and_then(|(link, _)| link.span_id),
            span_id,
        };
        span.extensions_mut().insert(SpanInfo {
            link,
            request_id,
            timing: self.timeline.then(|| (timestamp_us(), Instant::now())),
            attributes: if self.timeline { fields.0 } else { Vec::new() },
        });
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, Registry>) {
        if !self.timeline {
            return;
        }
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut ext = span.extensions_mut();
        let Some(info) = ext.get_mut::<SpanInfo>() else {
            return;
        };
        let mut fields = FieldsVisitor::default();
        values.record(&mut fields);
        for (key, value) in fields.0 {
            if let Some((_, old)) = info.attributes.iter_mut().find(|(field, _)| *field == key) {
                *old = value;
            } else {
                info.attributes.push((key, value));
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, Registry>) {
        let mut fields = FieldsVisitor::default();
        event.record(&mut fields);
        let link = ctx
            .event_span(event)
            .and_then(|span| {
                let ext = span.extensions();
                let info = ext.get::<SpanInfo>()?;
                add_request_id(&mut fields.0, &info.request_id);
                Some(info.link)
            })
            .unwrap_or_default();
        let meta = event.metadata();
        self.output.push(Entry::event(
            meta.name(),
            *meta.level(),
            link,
            fields.0,
            Value::Null,
        ));
    }

    fn on_close(&self, id: Id, ctx: Context<'_, Registry>) {
        if !self.timeline {
            return;
        }
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let Some(mut info) = span.extensions_mut().remove::<SpanInfo>() else {
            return;
        };
        let (time_us, started) = info.timing.expect("timeline span");
        add_request_id(&mut info.attributes, &info.request_id);
        self.output.push(Entry {
            kind: "span",
            name: span.name(),
            level: span.metadata().level().as_str(),
            time_us,
            duration_us: Some(started.elapsed().as_micros() as u64),
            link: info.link,
            attributes: info.attributes,
            body: Value::Null,
        });
    }
}

pub(super) fn close_span(span: Span) {
    // Registry releases an explicit parent's reference via the current
    // dispatch. Bodies and embedded callers can close off the creating task.
    if let Some(dispatch) = span.with_subscriber(|(_, dispatch)| dispatch.clone()) {
        tracing::dispatcher::with_default(&dispatch, || drop(span));
    }
}

fn add_request_id(fields: &mut Fields, request_id: &Option<Arc<str>>) {
    if let Some(id) = request_id
        && !fields.iter().any(|(key, _)| *key == "request_id")
    {
        fields.push(("request_id", id.as_ref().into()));
    }
}

#[derive(Clone)]
enum Output {
    File(Arc<Writer>),
    #[cfg(any(test, feature = "test-hooks"))]
    Memory(morphiecore_test_support::diagnostics::Records),
}
impl Output {
    fn push(&self, entry: Entry) {
        match self {
            Self::File(writer) => {
                if !writer.closed.load(Ordering::Relaxed)
                    && writer.send.try_send(Message::Entry(entry)).is_err()
                {
                    writer.lost.store(true, Ordering::Relaxed);
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Memory(records) => {
                records.push(serde_json::to_value(entry).expect("diagnostic data"))
            }
        }
    }
}

enum Message {
    Entry(Entry),
    Drain {
        stop: bool,
        ack: mpsc::SyncSender<()>,
    },
}
struct Writer {
    send: mpsc::SyncSender<Message>,
    closed: AtomicBool,
    lost: Arc<AtomicBool>,
    warned: Arc<AtomicBool>,
}
impl Writer {
    fn warn(&self) {
        warn_once(&self.warned);
    }
}
fn warn_once(warned: &AtomicBool) {
    if !warned.swap(true, Ordering::Relaxed) {
        eprintln!("MorphieCore local diagnostics lost records");
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("invalid log file"))?;
    let mut builder = fs_mistrust::Mistrust::builder();
    builder.ignore_environment();
    #[cfg(unix)]
    builder.trust_no_group_id();
    let mistrust = builder.build().map_err(io::Error::other)?;
    let dir = mistrust
        .verifier()
        .secure_dir(parent)
        .map_err(io::Error::other)?;
    match dir.join(name).map_err(io::Error::other)?.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other(
                "diagnostics destination is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    let file = dir.open(name, &options).map_err(io::Error::other)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other(
            "diagnostics destination is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err(io::Error::other("diagnostics destination is not private"));
        }
    }
    file.try_lock().map_err(io::Error::other)?;
    Ok(file)
}

#[derive(Clone)]
pub(crate) struct Sink {
    dispatch: tracing::Dispatch,
    output: Output,
    level: LogLevel,
    timeline: bool,
    usage_key: Option<Arc<[u8; 32]>>,
}
impl Sink {
    pub(crate) fn open(config: &DiagnosticsConfig) -> io::Result<Self> {
        config.validate()?;
        let mut seed = [0; 8];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let seed = (u64::from_le_bytes(seed) & ((1 << 52) - 1)) + 1;
        let usage_key = if config.generation_usage && config.level.allows(Level::INFO) {
            let mut key = [0; 32];
            getrandom::fill(&mut key).map_err(io::Error::other)?;
            Some(Arc::new(key))
        } else {
            None
        };
        let file = open_file(&config.log_file)?;
        let mut sink = Self::worker(file, config.level, config.timeline, seed)?;
        sink.usage_key = usage_key;
        Ok(sink)
    }
    fn worker(
        mut file: impl Write + Send + 'static,
        level: LogLevel,
        timeline: bool,
        seed: u64,
    ) -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel(256);
        let warned = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicBool::new(false));
        let worker_warning = warned.clone();
        let worker_loss = lost.clone();
        std::thread::Builder::new()
            .name("morphiecore-log".into())
            .spawn(move || {
                let mut buf = Vec::new();
                let mut failed = false;
                for msg in receive {
                    if worker_loss.swap(false, Ordering::Relaxed) {
                        warn_once(&worker_warning);
                    }
                    match msg {
                        Message::Entry(entry) if !failed => {
                            buf.clear();
                            if serde_json::to_writer(&mut buf, &entry).is_ok() {
                                buf.push(b'\n');
                                if file.write_all(&buf).is_err() {
                                    failed = true;
                                    warn_once(&worker_warning);
                                }
                            } else {
                                warn_once(&worker_warning);
                            }
                        }
                        Message::Drain { stop, ack } => {
                            if file.flush().is_err() {
                                warn_once(&worker_warning);
                            }
                            if stop {
                                drop(file);
                                let _ = ack.send(());
                                break;
                            }
                            let _ = ack.send(());
                        }
                        _ => {}
                    }
                }
            })?;
        Ok(Self::new(
            Output::File(Arc::new(Writer {
                send,
                closed: AtomicBool::new(false),
                lost,
                warned,
            })),
            level,
            timeline,
            seed,
        ))
    }

    fn new(output: Output, level: LogLevel, timeline: bool, seed: u64) -> Self {
        let layer = LocalLayer {
            output: output.clone(),
            next: AtomicU64::new(seed),
            timeline,
        };
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(
            layer.with_filter(filter_fn(move |meta| {
                meta.target().starts_with("morphiecore.")
                    && (meta.is_span() || level.allows(*meta.level()))
            })),
        ));
        Self {
            dispatch,
            output,
            level,
            timeline,
            usage_key: None,
        }
    }
    pub(super) fn usage_key(&self) -> Option<&[u8; 32]> {
        self.usage_key.as_deref()
    }
    pub(crate) fn dispatch(&self) -> tracing::Dispatch {
        self.dispatch.clone()
    }
    pub(crate) fn link(span: &Span) -> Link {
        span.with_subscriber(|(id, dispatch)| {
            let registry = dispatch.downcast_ref::<Registry>()?;
            let span = registry.span(id)?;
            let extensions = span.extensions();
            Some(extensions.get::<SpanInfo>()?.link)
        })
        .flatten()
        .unwrap_or_default()
    }
    pub(crate) fn emit(
        &self,
        name: &'static str,
        level: Level,
        link: Link,
        fields: Fields,
        body: Value,
    ) {
        if self.enabled(level) {
            self.output
                .push(Entry::event(name, level, link, fields, body));
        }
    }
    pub(crate) fn enabled(&self, level: Level) -> bool {
        self.level.allows(level)
    }
    pub(super) fn milestones_enabled(&self) -> bool {
        self.timeline || self.enabled(Level::INFO)
    }
    pub(super) fn milestone(&self, name: &'static str, link: Link, fields: Fields) {
        let mut entry = Entry::event(name, Level::INFO, link, fields, Value::Null);
        entry.kind = "milestone";
        self.output.push(entry);
    }
    pub(crate) async fn flush(&self) {
        self.drain(false).await;
    }
    pub(crate) async fn shutdown(&self) {
        self.drain(true).await;
    }
    async fn drain(&self, stop: bool) {
        #[allow(irrefutable_let_patterns)]
        let Output::File(writer) = &self.output else {
            return;
        };
        if writer.closed.load(Ordering::Relaxed)
            || (stop && writer.closed.swap(true, Ordering::Relaxed))
        {
            return;
        }
        let writer = writer.clone();
        let pending = tokio::task::spawn_blocking(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            let (ack, wait) = mpsc::sync_channel(1);
            let mut msg = Message::Drain { stop, ack };
            loop {
                match writer.send.try_send(msg) {
                    Ok(()) => {
                        if wait
                            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            .is_err()
                        {
                            writer.warn();
                        }
                        break;
                    }
                    Err(mpsc::TrySendError::Full(value)) if Instant::now() < deadline => {
                        msg = value;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => {
                        writer.warn();
                        break;
                    }
                }
            }
        });
        let _ = pending.await;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn memory() -> (Self, morphiecore_test_support::diagnostics::Records) {
        Self::memory_at(LogLevel::Warn)
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn memory_at(
        level: LogLevel,
    ) -> (Self, morphiecore_test_support::diagnostics::Records) {
        let records = morphiecore_test_support::diagnostics::Records::default();
        (
            Self::new(Output::Memory(records.clone()), level, true, 1),
            records,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morphiecore_test_support::diagnostics::LogFile;

    fn config(log: &LogFile) -> DiagnosticsConfig {
        DiagnosticsConfig {
            log_file: log.path.clone(),
            level: LogLevel::Info,
            timeline: false,
            generation_usage: false,
            private_bodies: false,
            body_bytes: body_bytes(),
        }
    }

    #[tokio::test]
    async fn local_append_preserves_rows_and_disables_timeline_by_default() {
        let log = LogFile::new();
        for request in ["first", "second"] {
            let sink = Sink::open(&config(&log)).unwrap();
            let trace = super::super::request::RequestTrace::new(&sink, "responses", Some(request));
            tracing::dispatcher::with_default(&sink.dispatch(), || {
                trace.span().in_scope(|| {
                    tracing::warn!(target: "reqwest", "synthetic foreign detail");
                });
            });
            drop(trace);
            sink.shutdown().await;
        }
        let rows = log.records();
        assert_eq!(rows.len(), 4);
        for (pair, request) in rows.as_chunks::<2>().0.iter().zip(["first", "second"]) {
            assert_eq!(pair[0]["name"], "gateway.http.started");
            assert_eq!(pair[1]["name"], "gateway.http.finished");
            assert_eq!(
                pair[1]["attributes"]["morphiecore.delivery.outcome"],
                "consumer_closed"
            );
            assert!(pair.iter().all(|row| row["kind"] == "event" && row["attributes"]["request_id"] == request));
            assert_eq!(pair[0]["span_id"], pair[1]["span_id"]);
        }
        assert_ne!(rows[0]["trace_id"], rows[2]["trace_id"]);
        assert!(!format!("{rows:?}").contains("synthetic foreign detail"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_untrusted_or_shared_output() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
        let log = LogFile::new();
        let other = log.path.with_extension("other");
        std::fs::write(&other, "synthetic").unwrap();
        symlink(&other, &log.path).unwrap();
        assert!(Sink::open(&config(&log)).is_err());
        std::fs::remove_file(&log.path).unwrap();
        std::fs::hard_link(&other, &log.path).unwrap();
        assert!(Sink::open(&config(&log)).is_err());
        std::fs::remove_file(&log.path).unwrap();
        let file = Sink::open(&config(&log)).unwrap();
        assert_eq!(log.path.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(Sink::open(&config(&log)).is_err());
        drop(file);

        let shared = LogFile::new();
        std::fs::write(&shared.path, b"").unwrap();
        std::fs::set_permissions(&shared.path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Sink::open(&config(&shared)).is_err());
    }

    #[tokio::test]
    async fn stalled_and_failed_writes_do_not_block_producers() {
        struct HeldDisk(Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>);
        impl Write for HeldDisk {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                let (entered, release) = self.0.take().expect("disable the writer after failure");
                entered.send(()).unwrap();
                release.recv().unwrap();
                Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "synthetic full disk",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (entered, writing) = mpsc::sync_channel(1);
        let (release, held) = mpsc::sync_channel(1);
        let sink = Sink::worker(HeldDisk(Some((entered, held))), LogLevel::Info, false, 1).unwrap();
        sink.emit(
            "test",
            Level::WARN,
            Link::default(),
            Vec::new(),
            Value::Null,
        );
        writing.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..300 {
            sink.emit(
                "test",
                Level::WARN,
                Link::default(),
                Vec::new(),
                Value::Null,
            );
        }
        let Output::File(writer) = &sink.output else {
            unreachable!()
        };
        assert!(writer.lost.load(Ordering::Relaxed));
        release.send(()).unwrap();
        sink.shutdown().await;
        assert!(writer.warned.load(Ordering::Relaxed));
    }
}
