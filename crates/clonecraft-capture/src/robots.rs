//! robots.txt: parsed conservatively, matched by longest prefix. The crawler
//! honors it by default; `--ignore-robots` exists only for targets you own
//! where robots.txt does not describe internal tooling.

#[derive(Debug, Clone, Default)]
pub struct RobotsRules {
    allow: Vec<String>,
    disallow: Vec<String>,
    pub crawl_delay_ms: Option<u64>,
}

impl RobotsRules {
    /// Allows everything: used when robots.txt is absent or unreadable, which
    /// the de-facto standard interprets as "no restrictions".
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parse the rules that apply to this tool: the first group naming
    /// `clonecraft`, else the first group naming `*`. Unsupported wildcards
    /// inside patterns are treated as literal characters (documented limit).
    pub fn parse(text: &str) -> Self {
        struct Group {
            agents: Vec<String>,
            allow: Vec<String>,
            disallow: Vec<String>,
            delay: Option<u64>,
        }

        let mut groups: Vec<Group> = Vec::new();
        let mut current: Option<Group> = None;
        let mut last_was_agent = false;

        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else { continue };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            match key.as_str() {
                "user-agent" => {
                    if !last_was_agent {
                        if let Some(g) = current.take() {
                            groups.push(g);
                        }
                    }
                    current
                        .get_or_insert_with(|| Group { agents: Vec::new(), allow: Vec::new(), disallow: Vec::new(), delay: None })
                        .agents
                        .push(value.to_ascii_lowercase());
                    last_was_agent = true;
                }
                "disallow" | "allow" | "crawl-delay" => {
                    last_was_agent = false;
                    let Some(group) = current.as_mut() else { continue };
                    match key.as_str() {
                        "disallow" => group.disallow.push(value),
                        "allow" => group.allow.push(value),
                        _ => {
                            group.delay = value.parse::<f64>().ok().map(|secs| {
                                (secs * 1000.0).max(0.0) as u64
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(group) = current.take() {
            groups.push(group);
        }

        let chosen = groups
            .iter()
            .find(|g| g.agents.iter().any(|a| a == "clonecraft"))
            .or_else(|| groups.iter().find(|g| g.agents.iter().any(|a| a == "*")));
        match chosen {
            Some(g) => Self {
                allow: g.allow.clone(),
                disallow: g.disallow.clone(),
                crawl_delay_ms: g.delay,
            },
            None => Self::empty(),
        }
    }

    /// Longest-prefix match wins; a tie (or no rules) allows.
    /// An empty `Disallow:` value means "no restriction" per the standard.
    pub fn allows(&self, path: &str) -> bool {
        let longest = |patterns: &[String]| -> usize {
            patterns
                .iter()
                .filter(|p| !p.is_empty() && path.starts_with(p.as_str()))
                .map(|p| p.len())
                .max()
                .unwrap_or(0)
        };
        longest(&self.allow) >= longest(&self.disallow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_group_applies_to_us() {
        let rules = RobotsRules::parse(
            "User-agent: Googlebot\nDisallow: /private\n\nUser-agent: *\nDisallow: /admin\nAllow: /admin/public\nCrawl-delay: 1.5\n",
        );
        assert!(!rules.allows("/admin/secret"));
        assert!(rules.allows("/admin/public/page"));
        assert!(rules.allows("/anything/else"));
        assert_eq!(rules.crawl_delay_ms, Some(1500));
    }

    #[test]
    fn clonecraft_group_wins_when_present() {
        let rules = RobotsRules::parse(
            "User-agent: *\nDisallow: /\n\nUser-agent: clonecraft\nAllow: /\n",
        );
        assert!(rules.allows("/deep/path"));
    }

    #[test]
    fn missing_or_empty_robots_allow_all() {
        assert!(RobotsRules::empty().allows("/x"));
        assert!(RobotsRules::parse("").allows("/x"));
        assert!(RobotsRules::parse("# just comments\n").allows("/x"));
    }

    #[test]
    fn empty_disallow_value_is_not_a_rule() {
        let rules = RobotsRules::parse("User-agent: *\nDisallow:\n");
        assert!(rules.allows("/x"));
    }
}
