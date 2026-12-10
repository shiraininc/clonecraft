//! The site mirror: a budgeted, robots-respecting, same-site crawler that
//! saves pages and assets under an output directory with a JSONL manifest.
//!
//! Hard rules, enforced here rather than promised in a README:
//! - the operator must pass an `authorize_host` that exactly matches the
//!   seed URL's host (the consent gate);
//! - same-site only, bounded page count, depth, bytes, and per-response cap;
//! - robots.txt honored unless explicitly disabled;
//! - every request sleeps `delay_ms` so the source is never hammered.

use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use crate::robots::RobotsRules;
use crate::urlx::Url;

/// Never hold more than this in memory per response.
pub const MAX_RESPONSE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MirrorOptions {
    pub seed_url: String,
    pub out_dir: PathBuf,
    /// Consent gate: must exactly equal the seed URL's host.
    pub authorize_host: String,
    pub max_pages: usize,
    pub max_total_bytes: u64,
    pub max_depth: usize,
    pub delay_ms: u64,
    pub respect_robots: bool,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            seed_url: String::new(),
            out_dir: PathBuf::from("mirror-out"),
            authorize_host: String::new(),
            max_pages: 200,
            max_total_bytes: 50 * 1024 * 1024,
            max_depth: 3,
            delay_ms: 250,
            respect_robots: true,
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct MirrorReport {
    pub site: String,
    pub pages_saved: usize,
    pub assets_saved: usize,
    pub bytes: u64,
    pub skipped_by_robots: usize,
    pub errors: usize,
    pub stopped_early: bool,
    pub manifest: String,
}

/// Crawl the authorized site and save it. See the module docs for the rules.
pub fn mirror_site(opts: &MirrorOptions) -> Result<MirrorReport, String> {
    let seed = Url::parse(&opts.seed_url)
        .ok_or_else(|| format!("invalid seed URL: {}", opts.seed_url))?;

    if opts.authorize_host.is_empty() || !opts.authorize_host.eq_ignore_ascii_case(&seed.host) {
        return Err(format!(
            "authorization gate: the --authorize host ({:?}) must exactly match the seed URL host ({:?}). \
             CloneCraft mirrors only systems you own or are authorized to test.",
            opts.authorize_host, seed.host
        ));
    }

    std::fs::create_dir_all(&opts.out_dir).map_err(|e| e.to_string())?;
    let manifest_path = opts.out_dir.join("manifest.jsonl");
    let manifest_file = std::fs::File::create(&manifest_path)
        .map_err(|e| format!("cannot create manifest: {e}"))?;
    let mut manifest = std::io::BufWriter::new(manifest_file);

    // Redirects are never followed: a 3xx to another host would silently break
    // the same-site-only rule, so it surfaces as a counted error instead.
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(15))
        .user_agent("clonecraft/0.1 (authorized mirroring)")
        .build();

    let robots = if opts.respect_robots {
        fetch_text(&agent, &format!("{}/robots.txt", seed.origin()), 512 * 1024)
            .map(|text| RobotsRules::parse(&text))
            .unwrap_or_else(RobotsRules::empty)
    } else {
        RobotsRules::empty()
    };
    let crawl_delay_ms = robots.crawl_delay_ms.unwrap_or(opts.delay_ms).max(opts.delay_ms);

    let mut report = MirrorReport {
        site: seed.host.clone(),
        manifest: manifest_path.display().to_string(),
        ..Default::default()
    };
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(Url, usize)> = VecDeque::new();
    queue.push_back((seed.clone(), 0));

    while let Some((url, depth)) = queue.pop_front() {
        let saved = report.pages_saved + report.assets_saved;
        if saved >= opts.max_pages || report.bytes >= opts.max_total_bytes {
            report.stopped_early = true;
            break;
        }
        let key = format!("{}{}", url.origin(), url.path);
        if !visited.insert(key) {
            continue;
        }
        if depth > opts.max_depth {
            continue;
        }
        if opts.respect_robots && !robots.allows(&url.path) {
            report.skipped_by_robots += 1;
            continue;
        }

        let Some((status, content_type, body)) = fetch(&agent, &url) else {
            report.errors += 1;
            continue;
        };
        if !(200..300).contains(&status) {
            report.errors += 1;
            continue;
        }
        report.bytes += body.len() as u64;

        let is_html = content_type.to_ascii_lowercase().contains("html")
            || (content_type.is_empty() && looks_like_html(&body));
        let rel = relative_path_for(&url, is_html);
        let file = opts.out_dir.join(&rel);
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&file, &body).is_err() {
            report.errors += 1;
            continue;
        }
        if is_html {
            report.pages_saved += 1;
        } else {
            report.assets_saved += 1;
        }

        let line = serde_json::json!({
            "url": url.to_string(),
            "file": rel,
            "status": status,
            "bytes": body.len(),
            "depth": depth,
            "content_type": content_type,
        });
        let _ = writeln!(manifest, "{line}");

        if is_html && depth < opts.max_depth {
            for link in scan_links(&body, &url) {
                if link.same_site(&seed)
                    && !visited.contains(&format!("{}{}", link.origin(), link.path))
                {
                    queue.push_back((link, depth + 1));
                }
            }
        }
        if crawl_delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(crawl_delay_ms));
        }
    }

    Ok(report)
}

fn fetch(agent: &ureq::Agent, url: &Url) -> Option<(u16, String, Vec<u8>)> {
    let response = agent.get(&url.to_string()).call().ok()?;
    let status = response.status();
    let content_type = response.header("content-type").unwrap_or("").to_string();
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        body.truncate(MAX_RESPONSE_BYTES as usize);
    }
    Some((status, content_type, body))
}

fn fetch_text(agent: &ureq::Agent, url: &str, cap: u64) -> Option<String> {
    let response = agent.get(url).call().ok()?;
    let mut body = Vec::new();
    response.into_reader().take(cap).read_to_end(&mut body).ok()?;
    Some(String::from_utf8_lossy(&body).into_owned())
}

/// Map a URL to a file path under the mirror root: host dir first, then the
/// URL path; HTML without an extension lands as `<path>/index.html`.
pub fn relative_path_for(url: &Url, is_html: bool) -> String {
    let path = url.path.trim_start_matches('/');
    let mut rel = if path.is_empty() {
        "index.html".to_string()
    } else if path.ends_with('/') {
        format!("{path}index.html")
    } else {
        path.to_string()
    };
    if is_html && !rel.ends_with(".html") && !rel.contains('.') {
        rel = format!("{rel}/index.html");
    }
    std::iter::once(url.host_dir())
        .chain(
            rel.split('/')
                .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                .map(|s| s.to_string()),
        )
        .collect::<Vec<_>>()
        .join("/")
}

/// Extract http(s) links from an HTML body: `href` and `src` attributes,
/// resolved against the base URL. No regex, no DOM - a scanner good enough
/// for mirroring, with the crawler's same-site filter applied upstream.
pub fn scan_links(html: &[u8], base: &Url) -> Vec<Url> {
    let text = String::from_utf8_lossy(html);
    let mut out = Vec::new();
    for attr in ["href", "src"] {
        for quote in ['"', '\''] {
            let pattern = format!("{attr}={quote}");
            let mut search_from = 0usize;
            while let Some(found) = text[search_from..].find(&pattern) {
                let start = search_from + found + pattern.len();
                let Some(end_offset) = text[start..].find(quote) else { break };
                let href = &text[start..start + end_offset];
                if let Some(u) = base.resolve(href).or_else(|| base.resolve_path(href)) {
                    out.push(u);
                }
                search_from = start + end_offset;
            }
        }
    }
    out.sort_by_cached_key(|u| format!("{}/{:05}", u.origin(), u.path));
    out.dedup();
    out
}

/// Does a body look like HTML when the server sent no useful content type?
pub fn looks_like_html(body: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
    head.starts_with("<!doctype") || head.starts_with("<html") || head.contains("<head")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://s.test/docs/page.html").unwrap()
    }

    #[test]
    fn scan_links_finds_and_resolves() {
        let html = br##"<html><body>
            <a href="/top">top</a>
            <a href="sibling.html">s</a>
            <img src="/img/logo.png">
            <a href="https://else.where/x">offsite</a>
            <a href="#anchor">self</a>
            <script src="//cdn.s.test/a.js"></script>
        </body></html>"##;
        let links = scan_links(html, &base());
        let paths: Vec<&str> = links.iter().map(|u| u.path.as_str()).collect();
        assert!(paths.contains(&"/top"));
        assert!(paths.contains(&"/docs/sibling.html"));
        assert!(paths.contains(&"/img/logo.png"));
        assert!(paths.contains(&"/x")); // else.where
        assert!(paths.contains(&"/a.js")); // cdn.s.test
        assert!(!paths.contains(&"/docs/page.html")); // #anchor skipped
    }

    #[test]
    fn relative_path_rules() {
        let root = Url::parse("https://h.test/").unwrap();
        assert_eq!(relative_path_for(&root, true), "h.test/index.html");
        let page = Url::parse("https://h.test/docs/guide").unwrap();
        assert_eq!(relative_path_for(&page, true), "h.test/docs/guide/index.html");
        let asset = Url::parse("https://h.test/a/b.png").unwrap();
        assert_eq!(relative_path_for(&asset, false), "h.test/a/b.png");
        let nondefault = Url::parse("http://h.test:8080/x.js").unwrap();
        assert_eq!(relative_path_for(&nondefault, false), "h.test_8080/x.js");
    }

    #[test]
    fn html_sniff() {
        assert!(looks_like_html(b"<!DOCTYPE html><p>"));
        assert!(looks_like_html(b"<html lang=\"en\">"));
        assert!(!looks_like_html(b"{\"a\":1}"));
    }

    /// A cross-host redirect must never be followed (same-site-only rule):
    /// it counts as an error and nothing is fetched from the other host.
    #[test]
    fn redirects_are_counted_not_followed() {
        // One-shot server that answers every request with a redirect elsewhere.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = std::io::Write::write_all(
                    &mut &stream,
                    b"HTTP/1.1 302 Found\r\nLocation: http://else.where/stolen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let dir = std::env::temp_dir().join("clonecraft-mirror-redirect");
        let _ = std::fs::remove_dir_all(&dir);
        let opts = MirrorOptions {
            seed_url: format!("http://127.0.0.1:{port}/"),
            out_dir: dir,
            authorize_host: "127.0.0.1".into(),
            max_pages: 5,
            max_depth: 2,
            delay_ms: 0,
            respect_robots: false,
            ..Default::default()
        };
        let report = mirror_site(&opts).unwrap();
        assert_eq!(report.pages_saved, 0);
        assert_eq!(report.assets_saved, 0);
        assert!(report.errors >= 1, "redirect must count as an error");
    }
}
