//! CloneCraft sync: the live loop. Watch, diff, apply, verify.
//!
//! Each tick:
//! 1. re-ingest changed HAR captures; diff the contract; apply (or propose
//!    for review);
//! 2. snapshot changed SQLite sources; log table-level deltas;
//! 3. verify a sample of endpoints through the replay answerer;
//! 4. persist state and append every event to the drift JSONL log.
//!
//! Review mode (`--review`) never mutates the live contract; it writes the
//! proposed contract next to it and logs `review_required` events.

use clonecraft_capture::ingest_hars;
use clonecraft_core::contract::SharedContract;
use clonecraft_core::events::{DriftEventKind, DriftLog};
use clonecraft_core::util::file_hash;
use clonecraft_core::Contract;
use clonecraft_db::{diff_counts, snapshot};
use clonecraft_replay::Answerer;
use clonecraft_replay::ContractAnswerer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What changed in one tick, in counts.
#[derive(Debug, Default, Serialize)]
pub struct RunSummary {
    pub captures_changed: usize,
    pub endpoints_added: usize,
    pub endpoints_changed: usize,
    pub endpoints_removed: usize,
    pub applied: bool,
    pub pending_review: bool,
    pub dbs_changed: usize,
    pub table_deltas: usize,
    pub verified_endpoints: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub har_hashes: BTreeMap<String, u64>,
    #[serde(default)]
    pub db_hashes: BTreeMap<String, u64>,
    /// Per database path: last seen row counts per table.
    #[serde(default)]
    pub table_rows: BTreeMap<String, BTreeMap<String, u64>>,
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub contract_path: PathBuf,
    pub har_paths: Vec<PathBuf>,
    pub db_paths: Vec<PathBuf>,
    pub state_path: PathBuf,
    pub log_path: PathBuf,
    pub snapshot_dir: PathBuf,
    pub interval_secs: u64,
    pub auto_apply: bool,
}

fn load_state(path: &std::path::Path) -> SyncState {
    std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

fn save_state(opts: &SyncOptions, state: &SyncState) -> Result<(), String> {
    if let Some(parent) = opts.state_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    std::fs::write(&opts.state_path, json).map_err(|e| e.to_string())
}

/// One tick of the live loop. Errors in individual sources are logged as
/// events, not fatal: a missing capture must not stop database syncing.
pub fn run_once(
    opts: &SyncOptions,
    state: &mut SyncState,
    log: &DriftLog,
    contract: &SharedContract,
) -> RunSummary {
    let mut summary = RunSummary::default();

    // 1. Captures.
    if !opts.har_paths.is_empty() {
        let changed_files: Vec<String> = opts
            .har_paths
            .iter()
            .filter(|har| {
                match file_hash(har) {
                    Some(hash) => {
                        state.har_hashes.get(&har.display().to_string()) != Some(&hash)
                    }
                    None => false,
                }
            })
            .map(|p| p.display().to_string())
            .collect();

        if !changed_files.is_empty() {
            summary.captures_changed = changed_files.len();
            let _ = log.append(
                DriftEventKind::CaptureChanged,
                &format!("{} capture file(s) changed: {}", changed_files.len(), changed_files.join(", ")),
            );
            match ingest_hars(&opts.har_paths) {
                Ok(fresh) => {
                    let old = contract.get();
                    let diff = clonecraft_core::diff_contracts(&old, &fresh);
                    summary.endpoints_added = diff.added.len();
                    summary.endpoints_changed = diff.changed.len();
                    summary.endpoints_removed = diff.removed.len();
                    for key in diff.added.iter().take(50) {
                        let _ = log.append(DriftEventKind::EndpointAdded, key);
                    }
                    for key in diff.removed.iter().take(50) {
                        let _ = log.append(DriftEventKind::EndpointRemoved, key);
                    }
                    for changed in diff.changed.iter().take(50) {
                        let _ = log.append(
                            DriftEventKind::EndpointChanged,
                            &format!("{} ({})", changed.key, changed.change.as_str()),
                        );
                    }
                    if diff.is_empty() {
                        // Re-captured identical behavior; refresh hashes only.
                    } else if opts.auto_apply {
                        let detail = format!(
                            "contract updated: +{} ~{} -{} endpoints",
                            diff.added.len(),
                            diff.changed.len(),
                            diff.removed.len()
                        );
                        match contract.replace(fresh) {
                            Ok(()) => {
                                summary.applied = true;
                                let _ = log.append(DriftEventKind::Applied, &detail);
                            }
                            Err(e) => {
                                let _ = log.append(DriftEventKind::VerifyFailed, &format!("apply failed: {e}"));
                            }
                        }
                    } else {
                        let pending = pending_path(&opts.contract_path);
                        let detail = format!(
                            "{}: proposed contract with +{} ~{} -{} endpoints (review mode)",
                            pending.display(),
                            diff.added.len(),
                            diff.changed.len(),
                            diff.removed.len()
                        );
                        match fresh.save(&pending) {
                            Ok(()) => {
                                summary.pending_review = true;
                                let _ = log.append(DriftEventKind::ReviewRequired, &detail);
                            }
                            Err(e) => {
                                let _ = log.append(DriftEventKind::VerifyFailed, &format!("proposal write failed: {e}"));
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = log.append(DriftEventKind::VerifyFailed, &format!("capture ingest failed: {e}"));
                }
            }
            // Record what we saw regardless of apply, so drift is not re-detected forever.
            for har in &opts.har_paths {
                if let Some(hash) = file_hash(har) {
                    state.har_hashes.insert(har.display().to_string(), hash);
                }
            }
        }
    }

    // 2. Databases.
    for db_path in &opts.db_paths {
        let key = db_path.display().to_string();
        let Some(hash) = file_hash(db_path) else { continue };
        if state.db_hashes.get(&key) == Some(&hash) {
            continue;
        }
        match snapshot(db_path, &opts.snapshot_dir) {
            Ok(snap) => {
                let _ = log.append(
                    DriftEventKind::DbChanged,
                    &format!("{key} -> {} ({} tables)", snap.path.display(), snap.tables.len()),
                );
                let prev = state.table_rows.get(&key).cloned().unwrap_or_default();
                let deltas = diff_counts(&prev, &snap.tables);
                for delta in &deltas {
                    let from = delta
                        .prev_rows
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "new".to_string());
                    let _ = log.append(
                        DriftEventKind::TableDelta,
                        &format!("{}: {} -> {} rows", delta.table, from, delta.cur_rows),
                    );
                }
                summary.dbs_changed += 1;
                summary.table_deltas += deltas.len();
                state.db_hashes.insert(key.clone(), hash);
                state.table_rows.insert(key, snap.tables);
            }
            Err(e) => {
                let _ = log.append(DriftEventKind::VerifyFailed, &format!("snapshot failed for {key}: {e}"));
                state.db_hashes.insert(key, hash); // do not retry every tick on a broken file
            }
        }
    }

    // 3. Verify: sample endpoints through the actual replay answerer.
    let live = contract.get();
    let total = live.endpoints.len();
    let sample: Vec<String> = live.endpoints.keys().take(5).cloned().collect();
    let answerer = ContractAnswerer::new(contract.clone());
    let mut failures = Vec::new();
    for key in &sample {
        let Some((method, path)) = key.split_once(' ') else {
            failures.push(format!("malformed contract key {key:?}"));
            continue;
        };
        let answer = answerer.answer(method, path, &[]);
        if answer.source == "miss" {
            failures.push(key.clone());
        }
    }
    if total == 0 {
        let _ = log.append(DriftEventKind::VerifyFailed, "contract is empty: nothing to serve");
    } else if !failures.is_empty() {
        let _ = log.append(
            DriftEventKind::VerifyFailed,
            &format!("{} of {} sampled endpoints failed: {}", failures.len(), sample.len(), failures.join(", ")),
        );
    } else {
        let _ = log.append(
            DriftEventKind::VerifyOk,
            &format!("{total} endpoints, {}/{} sampled and verified", sample.len(), sample.len()),
        );
    }
    summary.verified_endpoints = total;

    // 4. Persist state.
    if let Err(e) = save_state(opts, state) {
        let _ = log.append(DriftEventKind::VerifyFailed, &format!("state save failed: {e}"));
    }
    summary
}

/// The proposed-contract file written in review mode: the live contract's
/// path with its extension replaced by `pending.json`. Used by both `watch`
/// (writer) and `status` (reader) so a custom contract path never diverges.
pub fn pending_path(contract_path: &std::path::Path) -> PathBuf {
    contract_path.with_extension("pending.json")
}

/// Run the live loop until `stop` is set. The contract file is created empty
/// if it does not exist yet, so `watch` can start before the first capture.
pub fn run(opts: SyncOptions, stop: &AtomicBool) -> Result<(), String> {
    let _ = std::fs::create_dir_all(&opts.snapshot_dir);
    if !opts.contract_path.exists() {
        Contract::new().save(&opts.contract_path)?;
    }
    let contract = SharedContract::new(&opts.contract_path)?;
    let log = DriftLog::new(&opts.log_path).with_echo(true);
    let mut state = load_state(&opts.state_path);

    loop {
        let _summary = run_once(&opts, &mut state, &log, &contract);
        for _ in 0..opts.interval_secs.max(1) {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clonecraft-sync-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const HAR: &str = r#"{"log":{"entries":[
        {"request":{"method":"GET","url":"https://shop.test/api/products"},
         "response":{"status":200,"headers":[{"name":"Content-Type","value":"application/json"}],
          "content":{"text":"{\"items\":[1,2]}"}}}
    ]}}"#;

    #[test]
    fn pending_path_matches_for_custom_contract_names() {
        assert_eq!(
            pending_path(std::path::Path::new("clonecraft-contract.json")),
            std::path::PathBuf::from("clonecraft-contract.pending.json")
        );
        assert_eq!(
            pending_path(std::path::Path::new("staging.json")),
            std::path::PathBuf::from("staging.pending.json")
        );
    }

    #[test]
    fn first_tick_records_state_and_applies() {
        let dir = temp_dir("apply");
        let har = dir.join("capture.har");
        fs::write(&har, HAR).unwrap();
        let contract_path = dir.join("contract.json");
        Contract::new().save(&contract_path).unwrap();

        let opts = SyncOptions {
            contract_path: contract_path.clone(),
            har_paths: vec![har.clone()],
            db_paths: vec![],
            state_path: dir.join("state.json"),
            log_path: dir.join("drift.jsonl"),
            snapshot_dir: dir.join("snapshots"),
            interval_secs: 1,
            auto_apply: true,
        };
        let log = DriftLog::new(&opts.log_path);
        let contract = SharedContract::new(&contract_path).unwrap();
        let mut state = SyncState::default();

        let summary = run_once(&opts, &mut state, &log, &contract);
        assert_eq!(summary.captures_changed, 1);
        assert!(summary.applied);
        assert_eq!(summary.endpoints_added, 1);
        assert_eq!(contract.get().endpoints.len(), 1);

        // Second tick: nothing changed, nothing applied.
        let summary = run_once(&opts, &mut state, &log, &contract);
        assert_eq!(summary.captures_changed, 0);
        assert!(!summary.applied);
        assert_eq!(summary.verified_endpoints, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_mode_writes_pending_contract() {
        let dir = temp_dir("review");
        let har = dir.join("capture.har");
        fs::write(&har, HAR).unwrap();
        let contract_path = dir.join("contract.json");
        Contract::new().save(&contract_path).unwrap();

        let opts = SyncOptions {
            contract_path: contract_path.clone(),
            har_paths: vec![har],
            db_paths: vec![],
            state_path: dir.join("state.json"),
            log_path: dir.join("drift.jsonl"),
            snapshot_dir: dir.join("snapshots"),
            interval_secs: 1,
            auto_apply: false,
        };
        let log = DriftLog::new(&opts.log_path);
        let contract = SharedContract::new(&contract_path).unwrap();
        let mut state = SyncState::default();

        let summary = run_once(&opts, &mut state, &log, &contract);
        assert!(summary.pending_review);
        assert!(!summary.applied);
        assert_eq!(contract.get().endpoints.len(), 0); // live contract untouched
        assert!(contract_path.with_extension("pending.json").is_file());
        let events = DriftLog::read_all(&opts.log_path).unwrap();
        assert!(events.iter().any(|e| e.kind == DriftEventKind::ReviewRequired));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn db_drift_is_detected_with_deltas() {
        let dir = temp_dir("db");
        let src = dir.join("source.db");
        fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../clonecraft-db/tests/fixtures/shop.db"),
            &src,
        )
        .unwrap();

        let opts = SyncOptions {
            contract_path: dir.join("contract.json"),
            har_paths: vec![],
            db_paths: vec![src.clone()],
            state_path: dir.join("state.json"),
            log_path: dir.join("drift.jsonl"),
            snapshot_dir: dir.join("snapshots"),
            interval_secs: 1,
            auto_apply: true,
        };
        let log = DriftLog::new(&opts.log_path);
        let contract = SharedContract::from_contract(Contract::new());
        let mut state = SyncState::default();
        let summary = run_once(&opts, &mut state, &log, &contract);
        assert_eq!(summary.dbs_changed, 1);
        assert_eq!(summary.table_deltas, 2); // both tables are new
        // No change on the next tick.
        let summary = run_once(&opts, &mut state, &log, &contract);
        assert_eq!(summary.dbs_changed, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
