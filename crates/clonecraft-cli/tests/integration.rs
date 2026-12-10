//! End-to-end integration tests: the wired system over a real socket.
//! These exercise the exact path a user takes: capture -> contract -> serve,
//! plus snapshot, masking, and the safety checks.

use clonecraft_capture::parse_har_str;
use clonecraft_core::contract::SharedContract;
use clonecraft_core::{Contract, MaskRules, SafetyPolicy};
use clonecraft_replay::{start, ContractAnswerer};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const HAR: &str = r#"{"log":{"entries":[
    {"request":{"method":"GET","url":"https://shop.test/api/products/1"},
     "response":{"status":200,"headers":[{"name":"Content-Type","value":"application/json"}],
      "content":{"text":"{\"id\":1,\"name\":\"widget\"}"}}},
    {"request":{"method":"GET","url":"https://shop.test/api/products/2"},
     "response":{"status":200,"headers":[],
      "content":{"text":"{\"id\":2,\"name\":\"sprocket\"}"}}},
    {"request":{"method":"POST","url":"https://shop.test/api/cart"},
     "response":{"status":201,"headers":[{"name":"Content-Type","value":"application/json"}],
      "content":{"text":"{\"cart\":77}"}}}
]}}"#;

fn http_exchange(port: u16, raw_request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(raw_request.as_bytes()).unwrap();
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).unwrap();
    String::from_utf8_lossy(&buffer).into_owned()
}

fn get(port: u16, target: &str) -> String {
    http_exchange(
        port,
        &format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    )
}

#[test]
fn record_serve_replay_template_and_miss() {
    let contract = parse_har_str(HAR).unwrap();
    assert_eq!(contract.endpoints.len(), 3);
    let shared = SharedContract::from_contract(contract);
    let server = start(
        "127.0.0.1",
        0,
        Arc::new(ContractAnswerer::new(shared)),
        None,
        SafetyPolicy::default(),
    )
    .unwrap();

    // Exact endpoint replays byte-exact, marked as recorded.
    let raw = get(server.port, "/api/products/1");
    assert!(raw.starts_with("HTTP/1.1 200"), "got: {raw}");
    assert!(raw.contains("x-clonecraft-source: recorded"));
    assert!(raw.contains("Content-Type: application/json"));
    assert!(raw.contains("\"id\":1,\"name\":\"widget\""));

    // POST replays too.
    let raw = http_exchange(
        server.port,
        "POST /api/cart HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    assert!(raw.starts_with("HTTP/1.1 201"));
    assert!(raw.contains("\"cart\":77"));

    // Learned template answers near misses, marked as template.
    let raw = get(server.port, "/api/products/77");
    assert!(raw.starts_with("HTTP/1.1 200"));
    assert!(raw.contains("x-clonecraft-source: template"));

    // Unknown paths are a marked 404, never a silent guess.
    let raw = get(server.port, "/nowhere");
    assert!(raw.starts_with("HTTP/1.1 404"));
    assert!(raw.contains("x-clonecraft-source: miss"));
    assert!(raw.contains("GET /nowhere"));
}

#[test]
fn api_and_mirror_share_one_socket() {
    let dir = std::env::temp_dir().join("clonecraft-it-static");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), b"<!doctype html><p>cloned home</p>").unwrap();
    std::fs::write(dir.join("assets/app.js"), b"console.log(1);").unwrap();

    let contract = parse_har_str(HAR).unwrap();
    let server = start(
        "127.0.0.1",
        0,
        Arc::new(ContractAnswerer::new(SharedContract::from_contract(contract))),
        Some(dir.clone()),
        SafetyPolicy::default(),
    )
    .unwrap();

    // Recorded API beats static.
    let raw = get(server.port, "/api/products/1");
    assert!(raw.contains("x-clonecraft-source: recorded"));
    // Static asset served from the mirror.
    let raw = get(server.port, "/assets/app.js");
    assert!(raw.contains("x-clonecraft-source: mirror"));
    assert!(raw.contains("console.log(1);"));
    // SPA fallback for extension-less paths, still marked as mirror.
    let raw = get(server.port, "/some/route");
    assert!(raw.contains("x-clonecraft-source: mirror"));
    assert!(raw.contains("cloned home"));
    // Missing asset with an extension -> marked miss.
    let raw = get(server.port, "/missing.png");
    assert!(raw.starts_with("HTTP/1.1 404"));
    assert!(raw.contains("x-clonecraft-source: miss"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn contract_hot_reload_changes_answers_live() {
    let dir = std::env::temp_dir().join("clonecraft-it-reload");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("contract.json");
    let mut contract = Contract::new();
    let ep = clonecraft_core::Endpoint {
        method: "GET".into(),
        path: "/v1".into(),
        status: 200,
        content_type: Some("application/json".into()),
        body: b"v1".to_vec(),
        kind: clonecraft_core::BodyKind::Text,
        headers: Vec::new(),
        recorded_at: 0,
    };
    contract.insert(ep);
    contract.save(&path).unwrap();
    let shared = SharedContract::new(&path).unwrap();
    let server = start(
        "127.0.0.1",
        0,
        Arc::new(ContractAnswerer::new(shared)),
        None,
        SafetyPolicy::default(),
    )
    .unwrap();
    assert!(get(server.port, "/v1").ends_with("v1"));

    // The sync loop "applies" an updated contract by writing the file.
    let mut updated = Contract::new();
    updated.insert(clonecraft_core::Endpoint {
        method: "GET".into(),
        path: "/v2".into(),
        status: 200,
        content_type: Some("application/json".into()),
        body: b"v2".to_vec(),
        kind: clonecraft_core::BodyKind::Text,
        headers: Vec::new(),
        recorded_at: 0,
    });
    updated.save(&path).unwrap();
    assert!(get(server.port, "/v2").ends_with("v2"));
    assert!(get(server.port, "/v1").starts_with("HTTP/1.1 404"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn foreign_host_header_is_refused() {
    let contract = parse_har_str(HAR).unwrap();
    let server = start(
        "127.0.0.1",
        0,
        Arc::new(ContractAnswerer::new(SharedContract::from_contract(contract))),
        None,
        SafetyPolicy::default(),
    )
    .unwrap();
    let raw = http_exchange(
        server.port,
        "GET /api/products/1 HTTP/1.1\r\nHost: rebinding.example.net\r\nConnection: close\r\n\r\n",
    );
    assert!(raw.starts_with("HTTP/1.1 400"), "got: {raw}");
    assert!(raw.contains("refusing non-loopback Host"));
}

#[test]
fn non_loopback_bind_is_refused() {
    let contract = parse_har_str(HAR).unwrap();
    let result = start(
        "0.0.0.0",
        0,
        Arc::new(ContractAnswerer::new(SharedContract::from_contract(contract))),
        None,
        SafetyPolicy::default(),
    );
    assert!(result.is_err());
}

#[test]
fn masking_removes_secrets_from_answers() {
    let mut contract = parse_har_str(HAR).unwrap();
    let rules = MaskRules {
        headers: vec!["set-cookie".into()],
        json_keys: vec!["name".into()],
        replacement: "[masked]".into(),
    };
    rules.apply_to_contract(&mut contract);
    let server = start(
        "127.0.0.1",
        0,
        Arc::new(ContractAnswerer::new(SharedContract::from_contract(contract))),
        None,
        SafetyPolicy::default(),
    )
    .unwrap();
    let raw = get(server.port, "/api/products/1");
    assert!(raw.contains("[masked]"));
    assert!(!raw.contains("widget"));
}

#[test]
fn snapshot_reads_the_fixture_clean_room() {
    let dir = std::env::temp_dir().join("clonecraft-it-db");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // One canonical fixture lives with the db crate.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../clonecraft-db/tests/fixtures/shop.db");
    let snap = clonecraft_db::snapshot(&fixture, &dir).unwrap();
    assert_eq!(snap.tables.get("products"), Some(&3));
    assert_eq!(snap.tables.get("cart_items"), Some(&2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn authorization_gate_blocks_mirror_of_unowned_hosts() {
    let opts = clonecraft_capture::MirrorOptions {
        seed_url: "https://shop.test/".into(),
        out_dir: std::env::temp_dir().join("clonecraft-it-mirror"),
        authorize_host: "other.test".into(),
        ..Default::default()
    };
    let err = clonecraft_capture::mirror_site(&opts).unwrap_err();
    assert!(err.contains("authorization gate"), "got: {err}");
}
