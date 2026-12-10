//! Guardrail masking: strip secrets and regulated fields out of a contract
//! before it is stored or served. Wallet and personal-data captures must run
//! through this before anything else touches them.

use serde::{Deserialize, Serialize};

use crate::types::{BodyKind, Endpoint};

/// Rules naming what to remove. Header names match case-insensitively; JSON
/// keys match at any depth; everything else is left untouched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MaskRules {
    /// Response headers to remove entirely, e.g. `set-cookie`, `authorization`.
    #[serde(default)]
    pub headers: Vec<String>,
    /// JSON object keys to replace at any depth, e.g. `token`, `iban`, `ssn`.
    #[serde(default)]
    pub json_keys: Vec<String>,
    /// Replacement value for masked JSON keys.
    #[serde(default = "default_replacement")]
    pub replacement: String,
}

fn default_replacement() -> String {
    "[masked]".to_string()
}

impl MaskRules {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&raw).map_err(|e| e.to_string())
    }

    pub fn is_empty(&self) -> bool {
        self.headers.is_empty() && self.json_keys.is_empty()
    }

    /// Apply the rules to one endpoint in place. Returns true if it changed.
    pub fn apply(&self, ep: &mut Endpoint) -> bool {
        if self.is_empty() {
            return false;
        }
        let before_body = ep.body.clone();
        let before_headers = ep.headers.len();

        ep.headers.retain(|(name, _)| {
            !self.headers.iter().any(|rule| rule.eq_ignore_ascii_case(name))
        });

        if self.json_keys.is_empty() {
            return ep.headers.len() != before_headers;
        }
        let is_json = ep.kind == BodyKind::Json
            || ep
                .content_type
                .as_deref()
                .map(|c| c.to_ascii_lowercase().contains("json"))
                .unwrap_or(false);
        if is_json {
            if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&ep.body) {
                mask_json(&mut value, &self.json_keys, &self.replacement);
                if let Ok(masked) = serde_json::to_vec(&value) {
                    ep.body = masked;
                }
            }
        }
        ep.body != before_body || ep.headers.len() != before_headers
    }

    /// Apply to every endpoint of a contract; returns the number changed.
    pub fn apply_to_contract(
        &self,
        contract: &mut crate::contract::Contract,
    ) -> usize {
        let mut changed = 0;
        for ep in contract.endpoints.values_mut() {
            if self.apply(ep) {
                changed += 1;
            }
        }
        changed
    }
}

fn mask_json(value: &mut serde_json::Value, keys: &[String], replacement: &str) {
    match value {
        serde_json::Value::Object(map) => {
            let hits: Vec<String> = map
                .keys()
                .filter(|k| keys.iter().any(|rule| rule.eq_ignore_ascii_case(k)))
                .cloned()
                .collect();
            for k in hits {
                map.insert(k, serde_json::Value::String(replacement.to_string()));
            }
            for (_k, child) in map.iter_mut() {
                mask_json(child, keys, replacement);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                mask_json(item, keys, replacement);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(ct: &str, body: &[u8]) -> Endpoint {
        Endpoint {
            method: "GET".into(),
            path: "/x".into(),
            status: 200,
            content_type: Some(ct.into()),
            body: body.to_vec(),
            kind: BodyKind::from_mime(ct, body),
            headers: vec![
                ("Set-Cookie".to_string(), "session=abc".to_string()),
                ("Cache-Control".to_string(), "max-age=60".to_string()),
            ],
            recorded_at: 0,
        }
    }

    #[test]
    fn masks_headers_and_nested_json_keys() {
        let rules = MaskRules {
            headers: vec!["set-cookie".into()],
            json_keys: vec!["token".into(), "iban".into()],
            replacement: "[masked]".into(),
        };
        let body = br#"{"token":"s3cret","user":{"name":"a","iban":"DE00"},"keep":1}"#;
        let mut endpoint = ep("application/json", body);
        assert!(rules.apply(&mut endpoint));
        assert!(endpoint.headers.iter().all(|(n, _)| n != "Set-Cookie"));
        assert!(endpoint.headers.iter().any(|(n, _)| n == "Cache-Control"));
        let v: serde_json::Value = serde_json::from_slice(&endpoint.body).unwrap();
        assert_eq!(v["token"], "[masked]");
        assert_eq!(v["user"]["iban"], "[masked]");
        assert_eq!(v["user"]["name"], "a");
        assert_eq!(v["keep"], 1);
    }

    #[test]
    fn leaves_non_json_bodies_alone_except_headers() {
        let rules = MaskRules {
            headers: vec![],
            json_keys: vec!["token".into()],
            replacement: "[masked]".into(),
        };
        let mut endpoint = ep("text/html", b"<p>token</p>");
        assert!(!rules.apply(&mut endpoint));
        assert_eq!(endpoint.body, b"<p>token</p>".to_vec());
    }

    #[test]
    fn empty_rules_change_nothing() {
        let rules = MaskRules::default();
        let mut endpoint = ep("application/json", br#"{"token":1}"#);
        assert!(!rules.apply(&mut endpoint));
    }
}
