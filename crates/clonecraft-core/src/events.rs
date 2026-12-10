//! Drift events: the append-only JSONL record of what the live loop saw and
//! did. This is the clone's audit trail - what changed, when, and whether it
//! was applied automatically or awaits review.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DriftEventKind {
    CaptureChanged,
    EndpointAdded,
    EndpointChanged,
    EndpointRemoved,
    DbChanged,
    TableDelta,
    MirrorUpdated,
    VerifyOk,
    VerifyFailed,
    ReviewRequired,
    Applied,
}

impl DriftEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DriftEventKind::CaptureChanged => "capture_changed",
            DriftEventKind::EndpointAdded => "endpoint_added",
            DriftEventKind::EndpointChanged => "endpoint_changed",
            DriftEventKind::EndpointRemoved => "endpoint_removed",
            DriftEventKind::DbChanged => "db_changed",
            DriftEventKind::TableDelta => "table_delta",
            DriftEventKind::MirrorUpdated => "mirror_updated",
            DriftEventKind::VerifyOk => "verify_ok",
            DriftEventKind::VerifyFailed => "verify_failed",
            DriftEventKind::ReviewRequired => "review_required",
            DriftEventKind::Applied => "applied",
        }
    }
}

impl std::fmt::Display for DriftEventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftEvent {
    /// Unix seconds.
    pub ts: u64,
    pub kind: DriftEventKind,
    pub detail: String,
}

/// Append-only JSONL drift log. When `echo` is set, every event is also
/// printed to the console - the CLI turns this on, libraries stay quiet.
#[derive(Debug, Clone)]
pub struct DriftLog {
    path: PathBuf,
    echo: bool,
}

impl DriftLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), echo: false }
    }

    pub fn with_echo(mut self, echo: bool) -> Self {
        self.echo = echo;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, kind: DriftEventKind, detail: &str) -> Result<(), String> {
        let event = DriftEvent { ts: crate::util::now_ts(), kind, detail: detail.to_string() };
        let line = serde_json::to_string(&event).map_err(|e| e.to_string())?;
        if self.echo {
            println!("[{}] {}", event.kind.as_str(), event.detail);
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("cannot open drift log {}: {e}", self.path.display()))?;
        writeln!(file, "{line}")
            .map_err(|e| format!("cannot write drift log {}: {e}", self.path.display()))
    }

    /// Read a log back (used by `status` and tests). Torn trailing lines are
    /// skipped so an interrupted write never breaks reading.
    pub fn read_all(path: &Path) -> Result<Vec<DriftEvent>, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Ok(raw
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_read_back() {
        let dir = std::env::temp_dir().join("clonecraft-events-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drift.jsonl");
        let _ = std::fs::remove_file(&path);
        let log = DriftLog::new(&path);
        log.append(DriftEventKind::CaptureChanged, "3 files changed").unwrap();
        log.append(DriftEventKind::TableDelta, "products 3 -> 4").unwrap();
        let events = DriftLog::read_all(&path).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, DriftEventKind::CaptureChanged);
        assert_eq!(events[1].detail, "products 3 -> 4");
        // Torn line tolerated.
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"ts\":0,\"kind\":");
        std::fs::write(&path, raw).unwrap();
        assert_eq!(DriftLog::read_all(&path).unwrap().len(), 2);
        let _ = std::fs::remove_file(&path);
    }
}
