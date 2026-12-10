//! Path templates: endpoints that share method and shape but differ in
//! id-like segments collapse into `{pN}` patterns so a clone answers near
//! misses (for example `/api/products/37` when only 1 and 2 were recorded).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::types::Endpoint;

const MAX_PATTERN_SEGMENTS: usize = 12;

/// One learned path template; its response comes from a recorded sample.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathTemplate {
    pub method: String,
    /// Pattern such as `/api/products/{p2}`.
    pub pattern: String,
    /// Key of the recorded endpoint whose response is served for matches.
    pub sample_key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TemplateTable {
    #[serde(default)]
    pub entries: Vec<PathTemplate>,
}

impl TemplateTable {
    /// First template whose pattern matches `path`.
    pub fn match_path(&self, path: &str) -> Option<&PathTemplate> {
        self.entries.iter().find(|t| template_matches(&t.pattern, path))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Does `path` (actual request) match `pattern` (template)?
pub fn template_matches(pattern: &str, path: &str) -> bool {
    let p = split_segments(pattern);
    let s = split_segments(path);
    if p.len() != s.len() {
        return false;
    }
    p.iter().zip(s.iter()).all(|(pv, sv)| is_param(pv) || pv == sv)
}

fn is_param(segment: &str) -> bool {
    segment.starts_with('{') && segment.ends_with('}')
}

fn split_segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// Learn templates from an endpoint set. Segments that take two or more
/// distinct values across a (method, shape) group become parameters.
pub fn learn_templates(endpoints: &BTreeMap<String, Endpoint>) -> TemplateTable {
    // Group by (method, segment count): same shape, same verb.
    let mut groups: BTreeMap<(String, usize), Vec<&Endpoint>> = BTreeMap::new();
    for ep in endpoints.values() {
        if ep.path.contains('{') {
            continue; // already a template, nothing to learn
        }
        let segs = split_segments(&ep.path);
        if segs.len() > MAX_PATTERN_SEGMENTS {
            continue;
        }
        groups
            .entry((ep.method.to_ascii_uppercase(), segs.len()))
            .or_default()
            .push(ep);
    }

    let mut entries = Vec::new();
    for ((method, _), eps) in groups {
        if eps.len() < 2 {
            continue;
        }
        // eps are &[&Endpoint]; count distinct values per segment index.
        let width = split_segments(&eps[0].path).len();
        let varying: Vec<usize> = (0..width)
            .filter(|&i| {
                let mut vals: Vec<&str> = eps
                    .iter()
                    .filter_map(|e| split_segments(&e.path).get(i).copied())
                    .collect();
                vals.sort_unstable();
                vals.dedup();
                vals.len() >= 2
            })
            .collect();
        if varying.is_empty() {
            continue;
        }
        let mut pattern_segs: Vec<String> =
            split_segments(&eps[0].path).iter().map(|s| (*s).to_string()).collect();
        for &i in &varying {
            pattern_segs[i] = format!("{{p{i}}}");
        }
        let pattern = format!("/{}", pattern_segs.join("/"));
        if entries.iter().any(|t: &PathTemplate| t.pattern == pattern && t.method == method) {
            continue;
        }
        entries.push(PathTemplate {
            method,
            pattern,
            sample_key: eps[0].key_self(),
        });
    }
    TemplateTable { entries }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BodyKind;

    fn ep(method: &str, path: &str) -> Endpoint {
        Endpoint {
            method: method.to_string(),
            path: path.to_string(),
            status: 200,
            content_type: Some("application/json".into()),
            body: b"{}".to_vec(),
            kind: BodyKind::Json,
            headers: Vec::new(),
            recorded_at: 0,
        }
    }

    #[test]
    fn two_id_paths_collapse_into_template() {
        let mut map = BTreeMap::new();
        let a = ep("GET", "/api/products/1");
        let b = ep("GET", "/api/products/2");
        map.insert(a.key_self(), a);
        map.insert(b.key_self(), b);
        let table = learn_templates(&map);
        assert_eq!(table.entries.len(), 1);
        assert_eq!(table.entries[0].pattern, "/api/products/{p2}");
        assert!(table.match_path("/api/products/99").is_some());
        assert!(table.match_path("/api/products/99/reviews").is_none());
        assert!(table.match_path("/api/other/99").is_none());
    }

    #[test]
    fn single_path_learns_nothing() {
        let mut map = BTreeMap::new();
        let a = ep("GET", "/api/products/1");
        map.insert(a.key_self(), a);
        assert!(learn_templates(&map).is_empty());
    }

    #[test]
    fn literal_mismatch_never_matches_template() {
        let mut map = BTreeMap::new();
        let a = ep("GET", "/u/alice/posts");
        let b = ep("GET", "/u/bob/posts");
        map.insert(a.key_self(), a);
        map.insert(b.key_self(), b);
        let table = learn_templates(&map);
        assert_eq!(table.entries[0].pattern, "/u/{p1}/posts");
        assert!(table.match_path("/u/carol/posts").is_some());
        assert!(table.match_path("/x/carol/posts").is_none());
    }
}
