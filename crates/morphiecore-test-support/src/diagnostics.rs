//! Inspect synthetic diagnostic output without sockets or a telemetry service.
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct Records(Arc<Mutex<Vec<Value>>>);
impl Records {
    pub fn push(&self, entry: Value) {
        self.0.lock().unwrap().push(entry);
    }
    pub fn reset(&self) {
        self.0.lock().unwrap().clear();
    }
    pub fn logs(&self) -> Vec<Value> {
        of_kind(self.0.lock().unwrap().iter(), "event")
    }
    pub fn spans(&self) -> Vec<Value> {
        of_kind(self.0.lock().unwrap().iter(), "span")
    }
    pub fn milestones(&self) -> Vec<Value> {
        of_kind(self.0.lock().unwrap().iter(), "milestone")
    }
}

pub struct LogFile {
    dir: tempfile::TempDir,
    pub path: PathBuf,
}
impl LogFile {
    pub fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        Self { dir, path }
    }
    pub fn records(&self) -> Vec<Value> {
        debug_assert!(self.path.starts_with(self.dir.path()));
        match std::fs::read(&self.path) {
            Ok(content) => content
                .split_inclusive(|byte| *byte == b'\n')
                .filter(|line| line.ends_with(b"\n"))
                .map(|line| serde_json::from_slice(line).expect("complete diagnostic line"))
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => panic!("failed to read test diagnostics: {e}"),
        }
    }
    pub fn logs(&self) -> Vec<Value> {
        of_kind(self.records().iter(), "event")
    }
    pub fn spans(&self) -> Vec<Value> {
        of_kind(self.records().iter(), "span")
    }
}
impl Default for LogFile {
    fn default() -> Self {
        Self::new()
    }
}

fn of_kind<'a>(records: impl Iterator<Item = &'a Value>, kind: &str) -> Vec<Value> {
    records
        .filter(|value| value["kind"] == kind)
        .cloned()
        .collect()
}
