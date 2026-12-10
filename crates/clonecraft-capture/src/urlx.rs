//! A tiny URL model: parse absolute http(s) URLs, resolve relative links,
//! and normalize dot segments. Hand-rolled so the crawler carries no URL
//! crate dependency; behavior is covered by tests.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Normalized path, no query, no fragment, always starts with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(input: &str) -> Option<Url> {
        let (scheme, rest) = input.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let default_port: u16 = if scheme == "https" { 443 } else { 80 };
        let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..split_at];
        let tail = &rest[split_at..];
        let path_raw = if tail.starts_with('/') { tail } else { "/" };

        // Strip userinfo, then split host and port (IPv6-aware).
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host_raw, port) = if let Some(inner) = authority.strip_prefix('[') {
            let close = inner.find(']')?;
            let host = &inner[..close];
            let after = &inner[close + 1..];
            let port = match after.strip_prefix(':') {
                Some(p) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                    p.parse().unwrap_or(default_port)
                }
                _ => default_port,
            };
            (host.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                    (h.to_string(), p.parse().unwrap_or(default_port))
                }
                _ => (authority.to_string(), default_port),
            }
        };
        if host_raw.is_empty() {
            return None;
        }
        Some(Url {
            scheme,
            host: host_raw.to_ascii_lowercase(),
            port,
            path: normalize_path(path_raw.split(['?', '#']).next().unwrap_or("/")),
        })
    }

    fn is_default_port(&self) -> bool {
        (self.scheme == "http" && self.port == 80) || (self.scheme == "https" && self.port == 443)
    }

    /// `scheme://host[:port]` with the port omitted when default.
    pub fn origin(&self) -> String {
        if self.is_default_port() {
            format!("{}://{}", self.scheme, self.host)
        } else {
            format!("{}://{}:{}", self.scheme, self.host, self.port)
        }
    }

    /// Directory name used by the mirror: host, suffixed with the port only
    /// when non-default, so two services on one host never collide.
    pub fn host_dir(&self) -> String {
        if self.is_default_port() {
            self.host.clone()
        } else {
            format!("{}_{}", self.host, self.port)
        }
    }

    /// Same scheme, host, and port: what the crawler treats as "same site".
    pub fn same_site(&self, other: &Url) -> bool {
        self.scheme == other.scheme && self.host == other.host && self.port == other.port
    }

    /// Resolve `href` against this URL. Returns None for empty and
    /// fragment-only links; non-http(s) absolute links fail to parse.
    pub fn resolve(&self, href: &str) -> Option<Url> {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return None;
        }
        if let Some(u) = Url::parse(href) {
            return Some(u);
        }
        let rest = href.strip_prefix("//")?;
        if let Some(u) = Url::parse(&format!("{}://{}", self.scheme, rest)) {
            return Some(u);
        }
        None
    }

    /// Resolve a same-document relative path (no scheme, maybe relative).
    pub fn resolve_path(&self, href: &str) -> Option<Url> {
        let href = href.split(['?', '#']).next().unwrap_or("");
        if href.is_empty() {
            return None;
        }
        let path = if href.starts_with('/') {
            normalize_path(href)
        } else {
            let dir = match self.path.rsplit_once('/') {
                Some((d, _)) => d.to_string(),
                None => String::new(),
            };
            normalize_path(&format!("{dir}/{href}"))
        };
        Some(Url {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            port: self.port,
            path,
        })
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.origin(), self.path)
    }
}

/// Remove dot segments; keep a bare `/` as the root.
pub fn normalize_path(raw: &str) -> String {
    let raw = raw.strip_prefix('/').unwrap_or(raw);
    let mut out: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    if out.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", out.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_absolute_urls() {
        let u = Url::parse("HTTPS://Shop.Example.com/a/b?x=1#frag").unwrap();
        assert_eq!(u.scheme, "https");
        assert_eq!(u.host, "shop.example.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/a/b");
        assert_eq!(u.origin(), "https://shop.example.com");
        assert_eq!(u.host_dir(), "shop.example.com");

        let u = Url::parse("http://localhost:8080").unwrap();
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/");
        assert_eq!(u.host_dir(), "localhost_8080");
        assert_eq!(u.origin(), "http://localhost:8080");
    }

    #[test]
    fn rejects_non_http_and_broken() {
        assert!(Url::parse("ftp://x/y").is_none());
        assert!(Url::parse("mailto:a@b").is_none());
        assert!(Url::parse("https://").is_none());
        assert!(Url::parse("javascript:alert(1)").is_none());
    }

    #[test]
    fn handles_ipv6_and_userinfo() {
        let u = Url::parse("http://[::1]:9000/x").unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.port, 9000);
        let u = Url::parse("http://user:pass@example.com/y").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.path, "/y");
    }

    #[test]
    fn resolves_relative_links() {
        let base = Url::parse("https://s.test/docs/page.html").unwrap();
        assert_eq!(base.resolve_path("/img/a.png").unwrap().path, "/img/a.png");
        assert_eq!(base.resolve_path("b.html").unwrap().path, "/docs/b.html");
        assert_eq!(base.resolve_path("../c.css").unwrap().path, "/c.css");
        assert_eq!(base.resolve_path("./d.js?v=2").unwrap().path, "/docs/d.js");
        assert!(base.resolve("#anchor").is_none());
        let abs = base.resolve("https://other.test/x").unwrap();
        assert_eq!(abs.host, "other.test");
        let proto = base.resolve("//other.test/y").unwrap();
        assert_eq!(proto.scheme, "https");
        assert_eq!(proto.host, "other.test");
        assert!(base.resolve("mailto:a@b.c").is_none());
    }

    #[test]
    fn normalizes_dot_segments() {
        assert_eq!(normalize_path("/a/./b"), "/a/b");
        assert_eq!(normalize_path("/a/../b"), "/b");
        assert_eq!(normalize_path("/../../x"), "/x");
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn same_site_respects_port() {
        let a = Url::parse("http://h:8080/x").unwrap();
        let b = Url::parse("http://h/x").unwrap();
        assert!(!a.same_site(&b));
        assert!(a.same_site(&Url::parse("http://h:8080/y").unwrap()));
    }
}
