//! The endpoint contract: the clone's normalized, inspectable description of
//! an API's behavior, plus the shared handle servers use to hot-reload it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::template::{learn_templates, TemplateTable};
use crate::types::Endpoint;

/// Every endpoint a capture taught us, keyed by `METHOD /path`, plus the
/// learned path templates. This file is the clone's single source of truth.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Contract {
    /// The authorized source this contract was captured from (informational).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default)]
    pub endpoints: BTreeMap<String, Endpoint>,
    #[serde(default)]
    pub templates: TemplateTable,
}

impl Contract {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an endpoint; returns true when it is new or its answer changed.
    pub fn insert(&mut self, ep: Endpoint) -> bool {
        let changed = self
            .endpoints
            .get(ep.key_self().as_str())
            .map_or(true, |old| {
                old.status != ep.status || old.body != ep.body || old.content_type != ep.content_type
            });
        self.endpoints.insert(ep.key_self(), ep);
        changed
    }

    /// Merge another contract; returns how many endpoints were new or changed.
    pub fn merge(&mut self, other: &Contract) -> usize {
        let mut changed = 0;
        for ep in other.endpoints.values() {
            if self.insert(ep.clone()) {
                changed += 1;
            }
        }
        self.relearn_templates();
        changed
    }

    /// Rebuild the template table from the current endpoint set.
    pub fn relearn_templates(&mut self) {
        self.templates = learn_templates(&self.endpoints);
    }

    pub fn exact(&self, method: &str, path: &str) -> Option<&Endpoint> {
        self.endpoints.get(&Endpoint::key(method, path))
    }

    pub fn template_match(&self, path: &str) -> Option<&crate::template::PathTemplate> {
        self.templates.match_path(path)
    }

    /// Stable content fingerprint (FNV over keys, metadata, and bodies).
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x100000001b3);
            }
        };
        for (key, ep) in &self.endpoints {
            mix(key.as_bytes());
            mix(format!("|{}|{}|{:?}|", ep.status, ep.body.len(), ep.content_type).as_bytes());
            mix(&ep.body);
        }
        for t in &self.templates.entries {
            mix(format!("{} {} {}", t.method, t.pattern, t.sample_key).as_bytes());
        }
        h
    }

    /// Persist the contract atomically: write a sibling temp file, then rename
    /// over the target. A concurrent hot-reload reader (`SharedContract`) can
    /// never observe a torn, half-written JSON file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let tmp = path.with_file_name(format!(".{name}.clonecraft-tmp"));
        std::fs::write(&tmp, &json).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("cannot rename {}: {e}", tmp.display()))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&raw).map_err(|e| e.to_string())
    }
}

/// The replay server's view of a contract, hot-reloaded when the file on disk
/// changes. The live sync loop writes the file; the server picks it up without
/// a restart.
#[derive(Clone)]
pub struct SharedContract {
    path: Option<PathBuf>,
    inner: Arc<RwLock<Arc<Contract>>>,
    last_file_hash: Arc<RwLock<Option<u64>>>,
}

impl SharedContract {
    /// Load from a contract file and watch it for changes.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let contract = Contract::load(&path)?;
        let hash = crate::util::file_hash(&path);
        Ok(Self {
            path: Some(path),
            inner: Arc::new(RwLock::new(Arc::new(contract))),
            last_file_hash: Arc::new(RwLock::new(hash)),
        })
    }

    /// An in-memory contract with no file behind it (tests, static-only mode).
    pub fn from_contract(contract: Contract) -> Self {
        Self {
            path: None,
            inner: Arc::new(RwLock::new(Arc::new(contract))),
            last_file_hash: Arc::new(RwLock::new(None)),
        }
    }

    pub fn get(&self) -> Arc<Contract> {
        self.inner.read().expect("contract lock poisoned").clone()
    }

    /// Replace the contract in place and persist it when there is a file.
    pub fn replace(&self, contract: Contract) -> Result<(), String> {
        if let Some(path) = &self.path {
            contract.save(path)?;
            *self.last_file_hash.write().expect("hash lock poisoned") =
                crate::util::file_hash(path);
        }
        *self.inner.write().expect("contract lock poisoned") = Arc::new(contract);
        Ok(())
    }

    /// Reload from disk when the file's hash changed. Returns true if reloaded.
    pub fn reload_if_changed(&self) -> bool {
        let Some(path) = &self.path else { return false };
        let Some(hash) = crate::util::file_hash(path) else { return false };
        if *self.last_file_hash.read().expect("hash lock poisoned") == Some(hash) {
            return false;
        }
        let loaded = Contract::load(path).ok();
        match loaded {
            Some(fresh) => {
                // Record the new hash only once the file parsed cleanly; a torn
                // or corrupt write is retried on the next request instead of
                // being silently pinned forever.
                *self.last_file_hash.write().expect("hash lock poisoned") = Some(hash);
                *self.inner.write().expect("contract lock poisoned") = Arc::new(fresh);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BodyKind;

    fn ep(method: &str, path: &str, body: &[u8]) -> Endpoint {
        Endpoint {
            method: method.into(),
            path: path.into(),
            status: 200,
            content_type: Some("application/json".into()),
            body: body.to_vec(),
            kind: BodyKind::Json,
            headers: Vec::new(),
            recorded_at: 0,
        }
    }

    #[test]
    fn insert_reports_changes() {
        let mut c = Contract::new();
        assert!(c.insert(ep("GET", "/a", b"1")));
        assert!(!c.insert(ep("GET", "/a", b"1")));
        assert!(c.insert(ep("GET", "/a", b"2")));
    }

    #[test]
    fn fingerprint_reflects_body_change() {
        let mut c = Contract::new();
        c.insert(ep("GET", "/a", b"1"));
        let before = c.fingerprint();
        c.insert(ep("GET", "/a", b"2"));
        assert_ne!(before, c.fingerprint());
    }

    #[test]
    fn shared_contract_round_trip_file() {
        let dir = std::env::temp_dir().join("clonecraft-core-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("contract.json");
        let mut c = Contract::new();
        c.insert(ep("GET", "/a", b"1"));
        c.save(&path).unwrap();
        let shared = SharedContract::new(&path).unwrap();
        assert_eq!(shared.get().endpoints.len(), 1);
        // External edit is picked up by reload_if_changed.
        let mut c2 = Contract::new();
        c2.insert(ep("GET", "/a", b"1"));
        c2.insert(ep("GET", "/b", b"2"));
        c2.save(&path).unwrap();
        assert!(shared.reload_if_changed());
        assert_eq!(shared.get().endpoints.len(), 2);
        // No change -> no reload.
        assert!(!shared.reload_if_changed());
        let _ = std::fs::remove_file(&path);
    }
}
