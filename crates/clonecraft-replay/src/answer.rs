//! Answers and answerers. An `Answerer` turns a request into an `Answer`;
//! `ContractAnswerer` does it from the contract (exact match, then learned
//! template, then a *marked* miss), and `ChainAnswerer` composes answerers.

use clonecraft_core::contract::SharedContract;
use clonecraft_core::types::Endpoint;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Which part of the clone produced this: `recorded`, `template`,
    /// `mirror`, `miss`, or `rejected`. Sent in the marker header.
    pub source: &'static str,
    /// Overrides Content-Length when the body is withheld (HEAD requests).
    pub content_length: Option<u64>,
}

impl Answer {
    pub fn json(status: u16, value: serde_json::Value) -> Answer {
        Answer {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: serde_json::to_vec(&value).unwrap_or_default(),
            source: "clonecraft",
            content_length: None,
        }
    }

    /// The marked 404: never a silent guess, always labeled as a miss.
    pub fn miss(method: &str, path: &str) -> Answer {
        let key = Endpoint::key(method, path);
        let mut answer = Self::json(
            404,
            serde_json::json!({
                "error": "no recorded endpoint",
                "key": key,
                "hint": "re-capture with `clonecraft record` or check the contract",
            }),
        );
        answer.source = "miss";
        answer
    }

    pub fn bad_request(reason: &str) -> Answer {
        let mut answer = Answer {
            status: 400,
            headers: vec![("Content-Type".to_string(), "text/plain; charset=utf-8".to_string())],
            body: format!("rejected: {reason}\n").into_bytes(),
            source: "rejected",
            content_length: None,
        };
        answer.source = "rejected";
        answer
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Answer {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

/// Turn a recorded endpoint into an answer. `source` labels the replay path.
pub fn endpoint_answer(endpoint: &Endpoint, source: &'static str) -> Answer {
    let mut headers = endpoint.headers.clone();
    if let Some(content_type) = &endpoint.content_type {
        headers.push(("Content-Type".to_string(), content_type.clone()));
    }
    Answer {
        status: endpoint.status,
        headers,
        body: endpoint.body.clone(),
        source,
        content_length: None,
    }
}

pub trait Answerer: Send + Sync {
    fn answer(&self, method: &str, path: &str, body: &[u8]) -> Answer;
}

/// Answers from a contract, hot-reloading it when the file changes.
/// Resolution order: exact recorded endpoint, then a learned path template
/// whose sample has the same method, then the marked 404.
pub struct ContractAnswerer {
    pub contract: SharedContract,
    /// Reload check on every request: one file hash per request, cheap.
    pub reload_on_request: bool,
}

impl ContractAnswerer {
    pub fn new(contract: SharedContract) -> Self {
        Self { contract, reload_on_request: true }
    }

    pub fn without_reload(contract: SharedContract) -> Self {
        Self { contract, reload_on_request: false }
    }
}

impl Answerer for ContractAnswerer {
    fn answer(&self, method: &str, path: &str, _body: &[u8]) -> Answer {
        if self.reload_on_request {
            self.contract.reload_if_changed();
        }
        let contract = self.contract.get();
        if let Some(endpoint) = contract.exact(method, path) {
            return endpoint_answer(endpoint, "recorded");
        }
        if let Some(template) = contract.template_match(path) {
            if template.method == method {
                if let Some(sample) = contract.endpoints.get(&template.sample_key) {
                    return endpoint_answer(sample, "template");
                }
            }
        }
        Answer::miss(method, path)
    }
}

/// Try one answerer, fall back to another on a marked miss.
pub struct ChainAnswerer {
    pub primary: Arc<dyn Answerer>,
    pub fallback: Arc<dyn Answerer>,
}

impl Answerer for ChainAnswerer {
    fn answer(&self, method: &str, path: &str, body: &[u8]) -> Answer {
        let answer = self.primary.answer(method, path, body);
        if answer.source == "miss" {
            self.fallback.answer(method, path, body)
        } else {
            answer
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clonecraft_core::types::BodyKind;

    fn ep(method: &str, path: &str, body: &[u8]) -> Endpoint {
        Endpoint {
            method: method.into(),
            path: path.into(),
            status: 200,
            content_type: Some("application/json".into()),
            body: body.to_vec(),
            kind: BodyKind::Json,
            headers: vec![("X-Recorded".to_string(), "yes".to_string())],
            recorded_at: 0,
        }
    }

    fn contract_with(paths: &[&str]) -> SharedContract {
        let mut contract = clonecraft_core::Contract::new();
        for p in paths {
            contract.insert(ep("GET", p, format!("body-of{p}").as_bytes()));
        }
        contract.relearn_templates();
        SharedContract::from_contract(contract)
    }

    #[test]
    fn exact_hit_marks_recorded() {
        let answerer = ContractAnswerer::without_reload(contract_with(&["/a"]));
        let answer = answerer.answer("GET", "/a", &[]);
        assert_eq!(answer.status, 200);
        assert_eq!(answer.source, "recorded");
        assert_eq!(answer.body, b"body-of/a".to_vec());
        assert!(answer.headers.iter().any(|(n, v)| n == "X-Recorded" && v == "yes"));
    }

    #[test]
    fn template_hit_marks_template() {
        let answerer = ContractAnswerer::without_reload(contract_with(&["/api/products/1", "/api/products/2"]));
        let answer = answerer.answer("GET", "/api/products/37", &[]);
        assert_eq!(answer.status, 200);
        assert_eq!(answer.source, "template");
    }

    #[test]
    fn miss_is_marked_and_specific() {
        let answerer = ContractAnswerer::without_reload(contract_with(&["/a"]));
        let answer = answerer.answer("GET", "/nowhere", &[]);
        assert_eq!(answer.status, 404);
        assert_eq!(answer.source, "miss");
        let body = String::from_utf8(answer.body).unwrap();
        assert!(body.contains("GET /nowhere"));
    }

    #[test]
    fn method_must_match_for_templates() {
        let answerer = ContractAnswerer::without_reload(contract_with(&["/api/products/1", "/api/products/2"]));
        let answer = answerer.answer("DELETE", "/api/products/3", &[]);
        assert_eq!(answer.source, "miss");
    }

    #[test]
    fn chain_falls_back_on_miss() {
        struct Fixed(&'static str);
        impl Answerer for Fixed {
            fn answer(&self, _: &str, _: &str, _: &[u8]) -> Answer {
                let mut a = Answer::json(200, serde_json::json!({"fallback": true}));
                a.source = self.0;
                a
            }
        }
        let chain = ChainAnswerer {
            primary: Arc::new(ContractAnswerer::without_reload(contract_with(&[]))),
            fallback: Arc::new(Fixed("fallback")),
        };
        assert_eq!(chain.answer("GET", "/x", &[]).source, "fallback");
    }
}
