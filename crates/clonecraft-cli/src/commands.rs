//! The eight CLI commands, each a thin, readable pass over the crates.

use crate::Args;
use clonecraft_capture::{ingest_hars, mirror_site, MirrorOptions};
use clonecraft_core::contract::SharedContract;
use clonecraft_core::events::DriftLog;
use clonecraft_core::{Contract, MaskRules, SafetyPolicy};
use clonecraft_replay::{start, Answerer, ContractAnswerer};
use clonecraft_sync::{run, SyncOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

/// `record`: HAR captures -> one contract file.
pub fn record(args: &Args) -> Result<(), String> {
    let mut hars = args.positional.clone();
    hars.extend(args.all("more"));
    if hars.is_empty() {
        return Err("record needs at least one HAR file (browser devtools export, or the craft-anything recording tools)".into());
    }
    let out = args.value_or("out", "clonecraft-contract.json");
    let paths: Vec<PathBuf> = hars.iter().map(PathBuf::from).collect();
    let mut contract = ingest_hars(&paths)?;
    if let Some(site) = args.opt("site") {
        contract.site = Some(site.to_string());
    }
    let endpoints = contract.endpoints.len();
    let templates = contract.templates.entries.len();
    contract.save(Path::new(&out))?;
    println!(
        "recorded {endpoints} endpoints ({templates} learned templates) from {} file(s) -> {out}",
        hars.len()
    );
    for template in contract.templates.entries.iter().take(10) {
        println!(
            "  template {} {} <- {}",
            template.method, template.pattern, template.sample_key
        );
    }
    Ok(())
}

/// `mirror`: crawl an authorized site into a static mirror.
pub fn mirror(args: &Args) -> Result<(), String> {
    let url = args.opt("url").ok_or("mirror needs --url")?.to_string();
    let authorize_host = args
        .opt("authorize")
        .ok_or("mirror needs --authorize HOST naming the host you own or are authorized to test")?
        .to_string();
    let out_dir = PathBuf::from(args.value_or("out", "mirror-out"));
    let opts = MirrorOptions {
        seed_url: url.clone(),
        out_dir: out_dir.clone(),
        authorize_host,
        max_pages: args.number_or("max-pages", 200usize),
        max_total_bytes: args.number_or("max-mb", 50u64) * 1024 * 1024,
        max_depth: args.number_or("max-depth", 3usize),
        delay_ms: args.number_or("delay-ms", 250u64),
        respect_robots: !args.flag("ignore-robots"),
    };
    let report = mirror_site(&opts)?;
    println!("mirrored {} -> {}", report.site, out_dir.display());
    println!(
        "  pages: {}, assets: {}, bytes: {}",
        report.pages_saved, report.assets_saved, report.bytes
    );
    println!(
        "  skipped by robots: {}, errors: {}, stopped early: {}",
        report.skipped_by_robots, report.errors, report.stopped_early
    );
    println!("  manifest: {}", report.manifest);
    if report.errors > 0 {
        println!("  note: some requests failed; re-run to retry (visited URLs are not retried)");
    }
    Ok(())
}

/// `serve`: replay the contract (and optionally the mirror) on loopback.
pub fn serve(args: &Args) -> Result<(), String> {
    let contract_path =
        args.positional.first().cloned().unwrap_or_else(|| "clonecraft-contract.json".to_string());
    let port: u16 = args.number_or("port", 7777u16);
    let mirror_dir = args.opt("mirror-dir").map(PathBuf::from);
    let shared = if Path::new(&contract_path).exists() {
        SharedContract::new(&contract_path)?
    } else if mirror_dir.is_some() {
        println!("note: no contract at {contract_path}; serving the mirror only");
        SharedContract::from_contract(Contract::new())
    } else {
        return Err(format!(
            "no contract at {contract_path}; run `clonecraft record` first, or pass --mirror-dir"
        ));
    };
    let answerer: Arc<dyn Answerer + Send + Sync> = Arc::new(ContractAnswerer::new(shared));
    let server = start("127.0.0.1", port, answerer, mirror_dir, SafetyPolicy::default())?;
    println!("serving on http://127.0.0.1:{} (Ctrl-C to stop)", server.port);
    println!("  endpoints answer with x-clonecraft-source: recorded | template | mirror | miss");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// `snapshot`: a verified SQLite clone with row counts.
pub fn snapshot(args: &Args) -> Result<(), String> {
    let db = args.positional.first().ok_or("snapshot needs a database file")?;
    let out_dir = PathBuf::from(args.value_or("out-dir", "snapshots"));
    let snap = clonecraft_db::snapshot(Path::new(db), &out_dir)?;
    println!(
        "snapshot {} (page size {} B, {} pages)",
        snap.path.display(),
        snap.page_size,
        snap.page_count
    );
    for (name, rows) in &snap.tables {
        println!("  {name:<28} {rows:>8} rows");
    }
    for name in &snap.partial_decode {
        println!("  note: {name} has overflow rows counted but not decoded");
    }
    Ok(())
}

/// `watch`: the live loop. Ctrl-C stops it.
pub fn watch(args: &Args) -> Result<(), String> {
    let contract_path =
        args.positional.first().cloned().unwrap_or_else(|| "clonecraft-contract.json".to_string());
    let hars = args.all("har");
    if hars.is_empty() {
        return Err(
            "watch needs at least one --har capture file; re-export the HAR when the source changes and the loop picks it up".into(),
        );
    }
    let dbs = args.all("db");
    let opts = SyncOptions {
        contract_path: PathBuf::from(&contract_path),
        har_paths: hars.iter().map(PathBuf::from).collect(),
        db_paths: dbs.iter().map(PathBuf::from).collect(),
        state_path: PathBuf::from(args.value_or("state", "clonecraft-state.json")),
        log_path: PathBuf::from(args.value_or("log", "clonecraft-drift.jsonl")),
        snapshot_dir: PathBuf::from(args.value_or("snapshot-dir", "snapshots")),
        interval_secs: args.number_or("interval", 5u64),
        auto_apply: !args.flag("review"),
    };
    println!(
        "watching {} capture(s), {} database(s); interval {}s; mode {}",
        opts.har_paths.len(),
        opts.db_paths.len(),
        opts.interval_secs,
        if opts.auto_apply { "auto-apply" } else { "review" }
    );
    println!("Ctrl-C to stop");
    run(opts, &AtomicBool::new(false))
}

/// `diff`: structural comparison of two contracts.
pub fn diff(args: &Args) -> Result<(), String> {
    let old = args.positional.first().ok_or("diff needs <old> <new>")?;
    let new = args.positional.get(1).ok_or("diff needs <old> <new>")?;
    let a = Contract::load(Path::new(old))?;
    let b = Contract::load(Path::new(new))?;
    let d = clonecraft_core::diff_contracts(&a, &b);
    println!(
        "+{} ~{} -{} ({} endpoints vs {})",
        d.added.len(),
        d.changed.len(),
        d.removed.len(),
        a.endpoints.len(),
        b.endpoints.len()
    );
    for key in d.added.iter().take(20) {
        println!("  + {key}");
    }
    for key in d.removed.iter().take(20) {
        println!("  - {key}");
    }
    for changed in d.changed.iter().take(20) {
        println!("  ~ {} ({})", changed.key, changed.change.as_str());
    }
    if d.total() > 60 {
        println!("  ... and {} more", d.total() - 60);
    }
    Ok(())
}

/// `mask`: strip secrets and regulated fields under masking rules.
pub fn mask(args: &Args) -> Result<(), String> {
    let path = args.positional.first().ok_or("mask needs a contract file")?;
    let rules_path = args.opt("rules").ok_or("mask needs --rules rules.json")?;
    let rules = MaskRules::load(Path::new(rules_path))?;
    let mut contract = Contract::load(Path::new(path))?;
    let changed = rules.apply_to_contract(&mut contract);
    let out = if args.flag("in-place") {
        path.clone()
    } else {
        args.opt("out").map(String::from).ok_or("mask needs --out (or --in-place)")?
    };
    contract.save(Path::new(&out))?;
    println!("masked {changed} endpoint(s) -> {out}");
    Ok(())
}

/// `status`: what does the clone know right now?
pub fn status(args: &Args) -> Result<(), String> {
    let path = args.positional.first().cloned().unwrap_or_else(|| "clonecraft-contract.json".to_string());
    if Path::new(&path).exists() {
        let contract = Contract::load(Path::new(&path))?;
        println!("contract: {path}");
        println!("  site: {}", contract.site.as_deref().unwrap_or("(unknown)"));
        println!("  endpoints: {}", contract.endpoints.len());
        println!("  templates: {}", contract.templates.entries.len());
        let bytes: usize = contract.endpoints.values().map(|e| e.body.len()).sum();
        println!("  total body size: {bytes} bytes");
        println!("  fingerprint: {:016x}", contract.fingerprint());
        for (key, endpoint) in contract.endpoints.iter().take(10) {
            println!("  {key} -> {} ({} B, {})", endpoint.status, endpoint.body.len(), endpoint.kind.as_str());
        }
        if contract.endpoints.len() > 10 {
            println!("  ... and {} more", contract.endpoints.len() - 10);
        }
    } else {
        println!("contract: {path} (not created yet)");
    }
    let log_path = args.value_or("log", "clonecraft-drift.jsonl");
    if Path::new(&log_path).exists() {
        let events = DriftLog::read_all(Path::new(&log_path))?;
        println!("drift log: {log_path} ({} events, last 10)", events.len());
        let start = events.len().saturating_sub(10);
        for event in &events[start..] {
            println!("  [{}] {} {}", event.ts, event.kind.as_str(), event.detail);
        }
    }
    // Same derivation the watch loop uses, so custom contract paths match.
    let pending = clonecraft_sync::pending_path(Path::new(&path));
    if pending.exists() {
        println!(
            "review pending: {} exists; compare with `clonecraft diff` then apply manually",
            pending.display()
        );
    }
    Ok(())
}
