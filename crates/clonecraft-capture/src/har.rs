//! HAR ingestion: a captured exchange stream becomes the clone's contract.
//! Only the replay-relevant subset of the HAR model is parsed; bodies are
//! kept byte-exact (base64-decoded when the capture says so), and path
//! templates are learned after ingestion.

use serde::Deserialize;
use std::path::{Path, PathBuf};

use clonecraft_core::types::{BodyKind, Endpoint};
use clonecraft_core::util::{b64_decode, now_ts};
use clonecraft_core::Contract;

use crate::urlx;

#[derive(Deserialize)]
struct HarFile {
    log: HarLog,
}

#[derive(Deserialize)]
struct HarLog {
    #[serde(default)]
    entries: Vec<HarEntry>,
}

#[derive(Deserialize)]
struct HarEntry {
    request: HarRequest,
    response: HarResponse,
}

#[derive(Deserialize)]
struct HarRequest {
    method: String,
    url: String,
}

#[derive(Deserialize)]
struct HarResponse {
    status: i64,
    #[serde(default)]
    headers: Vec<HarHeader>,
    content: HarContent,
}

#[derive(Deserialize)]
struct HarHeader {
    name: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct HarContent {
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    encoding: Option<String>,
}

/// Parse HAR text into a fresh contract. Entries with unusable URLs are
/// rejected; everything else is learned.
pub fn parse_har_str(raw: &str) -> Result<Contract, String> {
    let har: HarFile = serde_json::from_str(raw).map_err(|e| format!("cannot parse HAR: {e}"))?;
    let mut contract = Contract::new();
    let mut site: Option<String> = None;
    let now = now_ts();

    for entry in har.log.entries {
        let url = urlx::Url::parse(&entry.request.url)
            .ok_or_else(|| format!("unusable URL in HAR: {}", entry.request.url))?;
        if site.is_none() {
            site = Some(url.host.clone());
        }
        let body = match (entry.response.content.text, entry.response.content.encoding.as_deref()) {
            (Some(text), Some("base64")) => b64_decode(&text).unwrap_or_default(),
            (Some(text), _) => text.into_bytes(),
            (None, _) => Vec::new(),
        };
        // Prefer the content block's mime; fall back to the Content-Type header.
        // An empty mime string (common in exports for unknown types) counts as
        // absent: replaying it verbatim would emit an invalid empty header.
        let mime = entry
            .response
            .content
            .mime_type
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                entry
                    .response
                    .headers
                    .iter()
                    .find(|h| h.name.eq_ignore_ascii_case("content-type"))
                    .map(|h| h.value.clone())
                    .filter(|v| !v.trim().is_empty())
            });
        // Content-Type and Content-Length are reconstructed by the replay
        // server; everything else is worth carrying verbatim.
        let headers: Vec<(String, String)> = entry
            .response
            .headers
            .iter()
            .filter(|h| {
                !h.name.eq_ignore_ascii_case("content-type")
                    && !h.name.eq_ignore_ascii_case("content-length")
            })
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect();
        let kind = match &mime {
            Some(m) => BodyKind::from_mime(m, &body),
            None => BodyKind::from_mime("", &body),
        };
        let endpoint = Endpoint {
            method: entry.request.method,
            path: url.path,
            status: entry.response.status.clamp(0, 599) as u16,
            content_type: mime,
            body,
            kind,
            headers,
            recorded_at: now,
        };
        contract.insert(endpoint);
    }

    contract.site = site;
    contract.relearn_templates();
    Ok(contract)
}

/// Ingest one HAR file.
pub fn ingest_har(path: &Path) -> Result<Contract, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_har_str(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Ingest several HAR files into one merged contract.
pub fn ingest_hars(paths: &[PathBuf]) -> Result<Contract, String> {
    let mut merged = Contract::new();
    let mut first_site: Option<String> = None;
    for path in paths {
        let contract = ingest_har(path)?;
        if first_site.is_none() {
            first_site = contract.site.clone();
        }
        merged.merge(&contract);
    }
    merged.site = first_site;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"log":{"entries":[
        {"request":{"method":"GET","url":"https://shop.test/api/products/1"},
         "response":{"status":200,
           "headers":[{"name":"Content-Type","value":"application/json"},{"name":"X-Trace","value":"t1"}],
           "content":{"text":"{\"id\":1}"}}},
        {"request":{"method":"GET","url":"https://shop.test/api/products/2"},
         "response":{"status":200,"headers":[],
           "content":{"text":"{\"id\":2}"}}},
        {"request":{"method":"GET","url":"https://shop.test/logo.png"},
         "response":{"status":200,"headers":[{"name":"Content-Type","value":"image/png"}],
           "content":{"text":"iVBORw0KGgo=","encoding":"base64"}}},
        {"request":{"method":"POST","url":"https://shop.test/empty-mime"},
         "response":{"status":200,"headers":[],
           "content":{"text":"plain","mime_type":""}}}
    ]}}"#;

    #[test]
    fn ingests_endpoints_headers_and_templates() {
        let contract = parse_har_str(SAMPLE).unwrap();
        assert_eq!(contract.site.as_deref(), Some("shop.test"));
        assert_eq!(contract.endpoints.len(), 4);

        let ep = contract.exact("GET", "/api/products/1").unwrap();
        assert_eq!(ep.status, 200);
        assert_eq!(ep.body, br#"{"id":1}"#.to_vec());
        assert_eq!(ep.kind, BodyKind::Json);
        assert!(ep.headers.iter().any(|(n, v)| n == "X-Trace" && v == "t1"));
        assert!(ep.headers.iter().all(|(n, _)| n != "Content-Type"));

        let bin = contract.exact("GET", "/logo.png").unwrap();
        assert_eq!(bin.kind, BodyKind::Binary);
        assert_eq!(bin.body, [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);

        // An empty mime_type is treated as absent, never replayed verbatim as
        // an invalid empty Content-Type header.
        let empty = contract.exact("POST", "/empty-mime").unwrap();
        assert_eq!(empty.content_type, None);
        assert!(!empty.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type")));

        // Two id-shaped paths collapse into one template.
        assert_eq!(contract.templates.entries.len(), 1);
        assert_eq!(contract.templates.entries[0].pattern, "/api/products/{p2}");
        assert!(contract.template_match("/api/products/37").is_some());
    }

    #[test]
    fn rejects_broken_har() {
        assert!(parse_har_str("not json").is_err());
        assert!(parse_har_str(r#"{"log":{"entries":[]}}"#).is_ok());
    }
}
