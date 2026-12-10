//! Structural comparison of two contracts: what the live loop should apply.

use serde::{Deserialize, Serialize};

use crate::contract::Contract;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EndpointChange {
    Added,
    Removed,
    BodyChanged,
    StatusChanged,
    MetadataChanged,
}

impl EndpointChange {
    pub fn as_str(self) -> &'static str {
        match self {
            EndpointChange::Added => "added",
            EndpointChange::Removed => "removed",
            EndpointChange::BodyChanged => "body_changed",
            EndpointChange::StatusChanged => "status_changed",
            EndpointChange::MetadataChanged => "metadata_changed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedEndpoint {
    pub key: String,
    pub change: EndpointChange,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ContractDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<ChangedEndpoint>,
}

impl ContractDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }

    pub fn total(&self) -> usize {
        self.added.len() + self.removed.len() + self.changed.len()
    }
}

/// Compare `old` (what the clone serves) against `new` (what the source now
/// does). The result is expressed from the clone's point of view: which
/// endpoints must be added, removed, or updated.
pub fn diff_contracts(old: &Contract, new: &Contract) -> ContractDiff {
    let mut diff = ContractDiff::default();
    for (key, new_ep) in &new.endpoints {
        match old.endpoints.get(key) {
            None => diff.added.push(key.clone()),
            Some(old_ep) => {
                let change = if old_ep.status != new_ep.status {
                    Some(EndpointChange::StatusChanged)
                } else if old_ep.body != new_ep.body {
                    Some(EndpointChange::BodyChanged)
                } else if old_ep.content_type != new_ep.content_type {
                    Some(EndpointChange::MetadataChanged)
                } else {
                    None
                };
                if let Some(change) = change {
                    diff.changed.push(ChangedEndpoint { key: key.clone(), change });
                }
            }
        }
    }
    for key in old.endpoints.keys() {
        if !new.endpoints.contains_key(key) {
            diff.removed.push(key.clone());
        }
    }
    diff.added.sort();
    diff.removed.sort();
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BodyKind, Endpoint};

    fn ep(method: &str, path: &str, status: u16, body: &[u8]) -> Endpoint {
        Endpoint {
            method: method.into(),
            path: path.into(),
            status,
            content_type: Some("application/json".into()),
            body: body.to_vec(),
            kind: BodyKind::Json,
            headers: Vec::new(),
            recorded_at: 0,
        }
    }

    fn build(list: &[Endpoint]) -> Contract {
        let mut c = Contract::new();
        for e in list {
            c.insert(e.clone());
        }
        c
    }

    #[test]
    fn detects_add_remove_and_change() {
        let old = build(&[ep("GET", "/keep", 200, b"a"), ep("GET", "/gone", 200, b"b")]);
        let new = build(&[ep("GET", "/keep", 200, b"a"), ep("GET", "/fresh", 200, b"c"), ep("GET", "/changed", 200, b"x")]);
        let mut old = old;
        old.insert(ep("GET", "/changed", 200, b"y"));
        let d = diff_contracts(&old, &new);
        assert!(d.added.contains(&"GET /fresh".to_string()));
        assert!(d.removed.contains(&"GET /gone".to_string()));
        assert_eq!(d.changed.len(), 1);
        assert_eq!(d.changed[0].change, EndpointChange::BodyChanged);
        assert!(!d.is_empty());
    }

    #[test]
    fn identical_contracts_are_empty() {
        let c = build(&[ep("GET", "/a", 200, b"1")]);
        assert!(diff_contracts(&c, &c).is_empty());
    }

    #[test]
    fn status_change_beats_body_change() {
        let old = build(&[ep("GET", "/a", 200, b"1")]);
        let new = build(&[ep("GET", "/a", 500, b"2")]);
        let d = diff_contracts(&old, &new);
        assert_eq!(d.changed[0].change, EndpointChange::StatusChanged);
    }
}
