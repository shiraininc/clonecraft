//! Core value types: endpoints, body classes, and the safety policy every
//! server in the workspace is required to honor.

use serde::{Deserialize, Serialize};

/// The coarse body class of a recorded response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    Json,
    Html,
    Text,
    Binary,
}

impl BodyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BodyKind::Json => "json",
            BodyKind::Html => "html",
            BodyKind::Text => "text",
            BodyKind::Binary => "binary",
        }
    }

    /// Classify a response from its content type, with a conservative body
    /// sniff for JSON that arrives without a precise mime type.
    pub fn from_mime(mime: &str, body: &[u8]) -> BodyKind {
        let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if m.contains("json") {
            BodyKind::Json
        } else if m.contains("html") {
            BodyKind::Html
        } else if m.starts_with("text/") {
            BodyKind::Text
        } else if let Some(first) = body.iter().position(|b| !b.is_ascii_whitespace()) {
            let head = &body[first..];
            if head.starts_with(b"{") || head.starts_with(b"[") {
                BodyKind::Json
            } else {
                BodyKind::Binary
            }
        } else {
            BodyKind::Binary
        }
    }
}

/// One recorded endpoint: how to recognize a request and what to answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Endpoint {
    pub method: String,
    /// Request path without the query string, exactly as recorded.
    pub path: String,
    pub status: u16,
    pub content_type: Option<String>,
    /// Response body, base64-encoded in the contract file for binary safety.
    #[serde(with = "crate::util::base64_bytes")]
    pub body: Vec<u8>,
    pub kind: BodyKind,
    /// Selected response headers worth replaying (set-cookie and friends are
    /// usually removed by masking rules, never replayed blindly).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    pub recorded_at: u64,
}

impl Endpoint {
    /// The canonical contract key: `METHOD /path`, query stripped.
    pub fn key(method: &str, path: &str) -> String {
        let path = path.split('?').next().unwrap_or(path);
        format!("{} {}", method.to_ascii_uppercase(), path)
    }

    pub fn key_self(&self) -> String {
        Self::key(&self.method, &self.path)
    }
}

/// The non-negotiable safety bounds applied by every server in this workspace.
/// Mirrors the posture of the craft-anything `platform::standin_server`: a
/// clone binds to loopback, refuses foreign hosts, bounds everything a client
/// controls, and always identifies itself as a clone.
#[derive(Debug, Clone)]
pub struct SafetyPolicy {
    pub bind_loopback_only: bool,
    pub max_head_bytes: usize,
    pub max_body_bytes: usize,
    pub max_connections: usize,
    /// Every answer carries this header naming its source
    /// (`recorded`, `template`, `mirror`, `miss`), so a clone can always be
    /// recognized as a clone.
    pub marker_header: String,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            bind_loopback_only: true,
            max_head_bytes: 16 * 1024,
            max_body_bytes: 4 * 1024 * 1024,
            max_connections: 16,
            marker_header: "x-clonecraft-source".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_strips_query_and_uppercases_method() {
        assert_eq!(Endpoint::key("get", "/api/items?page=2"), "GET /api/items");
        assert_eq!(Endpoint::key("POST", "/x"), "POST /x");
    }

    #[test]
    fn mime_classification_with_sniff() {
        assert_eq!(BodyKind::from_mime("application/json", b"{}"), BodyKind::Json);
        assert_eq!(BodyKind::from_mime("text/html; charset=utf-8", b"<x/>"), BodyKind::Html);
        assert_eq!(BodyKind::from_mime("application/octet-stream", b"[1,2]"), BodyKind::Json);
        assert_eq!(BodyKind::from_mime("application/octet-stream", b"\x89PNG"), BodyKind::Binary);
    }
}
