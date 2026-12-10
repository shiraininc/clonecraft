//! CloneCraft replay layer: what a clone serves, and how safely it serves it.
//!
//! Two servers share one socket: the API replay answers recorded endpoints
//! (exact matches first, learned path templates second, a *marked* 404
//! otherwise), and the static server serves the mirrored site with SPA
//! fallback. Every connection is bounded, every answer carries the clone
//! marker header, and the server binds loopback only.

pub mod answer;
pub mod static_files;

pub use answer::{endpoint_answer, Answer, Answerer, ChainAnswerer, ContractAnswerer};
pub use clonecraft_core::SafetyPolicy;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// One parsed HTTP/1.1 request, already bounds-checked.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}

/// A running server. Dropping it stops the listener and joins its thread.
pub struct ServerHandle {
    pub port: u16,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Start the replay + static server. With `port: 0` an ephemeral port is
/// bound (useful for tests); the actual port is in the returned handle.
pub fn start(
    addr: &str,
    port: u16,
    answerer: Arc<dyn Answerer + Send + Sync>,
    static_root: Option<PathBuf>,
    policy: SafetyPolicy,
) -> Result<ServerHandle, String> {
    if policy.bind_loopback_only && !is_loopback_addr(addr) {
        return Err(format!("refusing to bind non-loopback address {addr} (SafetyPolicy.bind_loopback_only)"));
    }
    let listener = TcpListener::bind((addr, port)).map_err(|e| e.to_string())?;
    let bound_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));

    let stop_thread = stop.clone();
    let join = std::thread::spawn(move || {
        // Non-blocking accept: the stop flag is checked every 50 ms, so
        // dropping the handle always stops the server promptly (a blocking
        // accept would only wake on the NEXT connection).
        let _ = listener.set_nonblocking(true);
        loop {
            if stop_thread.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((stream, _addr)) => {
                    if active.load(Ordering::Relaxed) >= policy.max_connections {
                        drop(stream); // shed load rather than queue forever
                        continue;
                    }
                    let answerer = answerer.clone();
                    let root = static_root.clone();
                    let policy = policy.clone();
                    let active = active.clone();
                    active.fetch_add(1, Ordering::Relaxed);
                    std::thread::spawn(move || {
                        handle_connection(stream, answerer, root, policy);
                        active.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => continue,
            }
        }
    });

    Ok(ServerHandle { port: bound_port, stop, join: Some(join) })
}

fn is_loopback_addr(addr: &str) -> bool {
    addr == "localhost" || addr == "::1" || addr.starts_with("127.")
}

fn handle_connection(
    mut stream: TcpStream,
    answerer: Arc<dyn Answerer + Send + Sync>,
    static_root: Option<PathBuf>,
    policy: SafetyPolicy,
) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    match read_request(&mut stream, &policy) {
        Ok(Some(request)) => {
            let answer = route(&answerer, &static_root, &request);
            let _ = write_answer(&mut stream, &answer, &policy);
        }
        Ok(None) => {}
        Err(reason) => {
            let _ = write_answer(&mut stream, &Answer::bad_request(&reason), &policy);
        }
    }
}

/// Resolution order on one socket: a known API endpoint (exact or template)
/// beats everything; mirrored static files answer next, with SPA fallback for
/// extension-less paths; otherwise the caller gets the API's *marked* miss.
fn route(
    answerer: &Arc<dyn Answerer + Send + Sync>,
    static_root: &Option<PathBuf>,
    request: &Request,
) -> Answer {
    let api = answerer.answer(&request.method, &request.path, &request.body);
    if api.source != "miss" {
        return api;
    }
    if let Some(root) = static_root {
        if request.method == "GET" || request.method == "HEAD" {
            if let Some(answer) = static_files::lookup(root, &request.path, request.method == "HEAD") {
                return answer;
            }
        }
    }
    api
}

/// Read one HTTP/1.1 request head (+ body when Content-Length is present).
/// Returns `Ok(None)` on a clean EOF with no request bytes.
///
/// The head is read through a `take(max_head_bytes)` window: a client that
/// floods bytes without ever sending a newline hits the cap (and a 400) instead
/// of growing the server's memory without bound.
pub fn read_request(stream: &mut TcpStream, policy: &SafetyPolicy) -> Result<Option<Request>, String> {
    let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut head_reader = reader.take(policy.max_head_bytes as u64);

    let mut start_line = String::new();
    let n = head_reader.read_line(&mut start_line).map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    if !start_line.ends_with('\n') {
        return Err("request head too large".into());
    }
    if start_line.len() > policy.max_head_bytes {
        return Err("request head too large".into());
    }
    let mut parts = start_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let path = parts.next().unwrap_or("/").to_string();
    if method.is_empty() {
        return Err("empty request line".into());
    }

    let mut content_length = 0usize;
    let mut host = String::new();
    for _ in 0..128 {
        let mut line = String::new();
        let n = head_reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if !line.ends_with('\n') || line.len() > policy.max_head_bytes {
            return Err("header line too large".into());
        }
        let (name, value) = line.split_once(':').unwrap_or(("", ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.trim().parse().unwrap_or(0),
            "host" => host = value.trim().to_string(),
            _ => {}
        }
    }
    if content_length > policy.max_body_bytes {
        return Err("request body too large".into());
    }
    // Take back the buffered reader (any body bytes it pre-buffered are still
    // queued inside it) and read exactly Content-Length bytes.
    let mut body_reader = head_reader.into_inner();
    let mut body = vec![0u8; content_length];
    body_reader.read_exact(&mut body).map_err(|e| e.to_string())?;

    // Same DNS-rebinding refusal the craft-anything stand-in server applies.
    if policy.bind_loopback_only && !host.is_empty() && !is_loopback_host(&host) {
        return Err("refusing non-loopback Host header".into());
    }
    Ok(Some(Request { method, path, body }))
}

fn is_loopback_host(host: &str) -> bool {
    // Bracketed IPv6: "[::1]" or "[::1]:9000".
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.split(']').next().unwrap_or(inner);
        return inner == "::1";
    }
    let bare = match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    bare.eq_ignore_ascii_case("localhost") || bare == "::1" || bare.starts_with("127.")
}

/// Write one answer: status line, Content-Length, marker header, recorded
/// headers, body. Connection closes after the answer.
pub fn write_answer(stream: &mut TcpStream, answer: &Answer, policy: &SafetyPolicy) -> Result<(), String> {
    let content_length = answer.content_length.unwrap_or(answer.body.len() as u64);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n{}: {}\r\n",
        answer.status,
        status_text(answer.status),
        content_length,
        policy.marker_header,
        answer.source
    );
    for (name, value) in &answer.headers {
        let forbidden = name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case(&policy.marker_header)
            || name.bytes().any(|b| b == b'\r' || b == b'\n')
            || value.bytes().any(|b| b == b'\r' || b == b'\n');
        if forbidden {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    if !answer.body.is_empty() {
        stream.write_all(&answer.body).map_err(|e| e.to_string())?;
    }
    stream.flush().map_err(|e| e.to_string())
}

pub fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_host_checks() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.1:8080"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("localhost:7777"));
        assert!(is_loopback_host("[::1]:9000"));
        assert!(!is_loopback_host("evil.example.com"));
        assert!(!is_loopback_host("evil.example.com:80"));
    }

    #[test]
    fn loopback_addr_checks() {
        assert!(is_loopback_addr("127.0.0.1"));
        assert!(is_loopback_addr("localhost"));
        assert!(!is_loopback_addr("0.0.0.0"));
        assert!(!is_loopback_addr("10.0.0.1"));
    }

    /// A newline-less flood must hit the head-size cap and a marked 400, not
    /// grow the server's memory without bound (the pre-fix behavior).
    #[test]
    fn head_flood_is_rejected_not_buffered() {
        let answerer: Arc<dyn Answerer + Send + Sync> = Arc::new(ContractAnswerer::without_reload(
            clonecraft_core::SharedContract::from_contract(clonecraft_core::Contract::new()),
        ));
        let server = start("127.0.0.1", 0, answerer, None, SafetyPolicy::default()).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        // max_head_bytes is 16 KiB by default; send 64 KiB with no newline.
        let flood = vec![b'a'; 64 * 1024];
        stream.write_all(&flood).unwrap();
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let raw = String::from_utf8_lossy(&buf).into_owned();
        assert!(raw.starts_with("HTTP/1.1 400"), "got: {raw}");
        assert!(raw.contains("request head too large"), "got: {raw}");
    }
}
