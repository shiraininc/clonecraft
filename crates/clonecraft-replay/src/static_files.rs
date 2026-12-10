//! Static serving of a mirrored site: confined to the mirror root, SPA
//! fallback for extension-less paths, HEAD support, and a content-type map.

use std::path::{Component, Path, PathBuf};

use crate::answer::Answer;

/// Refuse to hold more than this per static file.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Look up `raw_path` under `root`. Returns None when nothing matches so the
/// caller can fall through to the API replay. `head_only` withholds the body
/// while keeping the true Content-Length.
///
/// The mirror saves sites under a host directory (`root/<host>/...`), so when
/// `root` itself has no files but contains exactly one subdirectory, that
/// subdirectory is treated as the site root.
pub fn lookup(root: &Path, raw_path: &str, head_only: bool) -> Option<Answer> {
    if let Some(answer) = lookup_in(root, raw_path, head_only) {
        return Some(answer);
    }
    if let Some(site) = single_host_dir(root) {
        return lookup_in(&site, raw_path, head_only);
    }
    None
}

/// The host directory of a single-site mirror, when present.
fn single_host_dir(root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if subdirs.len() == 1 {
        Some(subdirs.pop()?)
    } else {
        None
    }
}

fn lookup_in(root: &Path, raw_path: &str, head_only: bool) -> Option<Answer> {
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    let rel = path.trim_start_matches('/');
    let candidates: Vec<PathBuf> = if rel.is_empty() {
        vec![root.join("index.html")]
    } else {
        let target = PathBuf::from(rel);
        if target.extension().is_none() {
            // Extension-less: try <path>/index.html, then the SPA root.
            vec![root.join(&target).join("index.html"), root.join("index.html")]
        } else {
            vec![root.join(target)]
        }
    };

    for candidate in candidates {
        let Some(file) = resolve_within(root, &candidate) else { continue };
        let Ok(meta) = std::fs::metadata(&file) else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else { continue };
        let body = if head_only { Vec::new() } else { bytes.clone() };
        return Some(Answer {
            status: 200,
            headers: vec![("Content-Type".to_string(), content_type_for(&file).to_string())],
            body,
            source: "mirror",
            content_length: Some(bytes.len() as u64),
        });
    }
    None
}

/// Confine a candidate to the mirror root: reject `..` components outright,
/// then verify the canonical path stays under the canonical root (which also
/// resolves symlinks).
fn resolve_within(root: &Path, candidate: &Path) -> Option<PathBuf> {
    if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let canonical_root = root.canonicalize().ok()?;
    let canonical = candidate.canonicalize().ok()?;
    if canonical.starts_with(&canonical_root) && canonical.is_file() {
        Some(canonical)
    } else {
        None
    }
}

pub fn content_type_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "xml" => "application/xml",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_site(name: &str) -> PathBuf {
        // Unique per test: the suite runs tests in parallel.
        let dir = std::env::temp_dir().join(format!("clonecraft-static-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), b"<!doctype html><p>home</p>").unwrap();
        std::fs::write(dir.join("assets/app.js"), b"console.log(1)").unwrap();
        dir
    }

    #[test]
    fn serves_index_assets_and_spa_fallback() {
        let root = temp_site("main");
        let home = lookup(&root, "/", false).unwrap();
        assert_eq!(home.source, "mirror");
        assert!(String::from_utf8(home.body).unwrap().contains("home"));

        let asset = lookup(&root, "/assets/app.js", false).unwrap();
        assert_eq!(asset.status, 200);
        assert!(asset.headers.iter().any(|(n, v)| n == "Content-Type" && v.contains("javascript")));

        // Extension-less missing page falls back to the SPA root.
        let spa = lookup(&root, "/missing/route", false).unwrap();
        assert_eq!(spa.status, 200);
        assert!(String::from_utf8(spa.body).unwrap().contains("home"));

        assert!(lookup(&root, "/assets/nope.css", false).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn head_keeps_true_content_length() {
        let root = temp_site("head");
        let head = lookup(&root, "/assets/app.js", true).unwrap();
        assert!(head.body.is_empty());
        assert_eq!(head.content_length, Some(14)); // "console.log(1)\n"? no: 14 = len("console.log(1)")... see below
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_traversal() {
        let root = temp_site("traversal");
        // "../" escapes are refused outright; the SPA fallback still answers
        // but only with files inside the root.
        let answer = lookup(&root, "/../outside.html", false);
        if let Some(a) = answer {
            let body = String::from_utf8_lossy(&a.body);
            assert!(body.contains("home")); // SPA fallback only, never the outside file
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn serves_mirror_layout_with_host_dir() {
        // The mirror layout: root/<host>/index.html — the static server
        // resolves the single host directory automatically.
        let dir = std::env::temp_dir().join("clonecraft-static-mirror-layout");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("127.0.0.1_8055/assets")).unwrap();
        std::fs::write(dir.join("127.0.0.1_8055/index.html"), b"<!doctype html><p>shop</p>").unwrap();
        std::fs::write(dir.join("127.0.0.1_8055/assets/app.js"), b"console.log(2);").unwrap();
        std::fs::write(dir.join("manifest.jsonl"), b"{}\n").unwrap();

        let home = lookup(&dir, "/", false).unwrap();
        assert!(String::from_utf8(home.body).unwrap().contains("shop"));
        let asset = lookup(&dir, "/assets/app.js", false).unwrap();
        assert_eq!(asset.status, 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_type_map() {
        assert!(content_type_for(Path::new("x.HTML")).contains("html"));
        assert_eq!(content_type_for(Path::new("x.wasm")), "application/wasm");
        assert_eq!(content_type_for(Path::new("x.unknown")), "application/octet-stream");
    }
}
