//! Minimal robots.txt implementation (RFC 9309 subset).
//!
//! Supports `User-agent` groups, `Allow`/`Disallow`, `*` wildcards and `$` end anchors.
//! The longest matching rule wins; on a tie, `Allow` wins. `Crawl-delay` is not honoured
//! (the fetcher's per-domain delay applies instead).

#[derive(Debug, Clone)]
struct Rule {
    allow: bool,
    pattern: String,
}

#[derive(Debug, Clone, Default)]
pub struct Robots {
    rules: Vec<Rule>,
    disallow_all: bool,
}

impl Robots {
    pub fn allow_all() -> Self {
        Self::default()
    }

    pub fn disallow_all() -> Self {
        Self {
            rules: vec![],
            disallow_all: true,
        }
    }

    /// Parse `txt`, using the rules of the group that best matches `agent` (a product token
    /// such as `webrecall`), falling back to the `*` group.
    pub fn parse(txt: &str, agent: &str) -> Self {
        let agent = agent.to_lowercase();
        let mut groups: Vec<(Vec<String>, Vec<Rule>)> = Vec::new();
        let mut agents: Vec<String> = Vec::new();
        let mut rules: Vec<Rule> = Vec::new();
        let mut seen_rule = false;

        for line in txt.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    if seen_rule {
                        groups.push((std::mem::take(&mut agents), std::mem::take(&mut rules)));
                        seen_rule = false;
                    }
                    agents.push(value.to_lowercase());
                }
                "allow" | "disallow" => {
                    if agents.is_empty() {
                        continue;
                    }
                    seen_rule = true;
                    if !value.is_empty() {
                        rules.push(Rule {
                            allow: key == "allow",
                            pattern: value.to_string(),
                        });
                    }
                }
                _ => {}
            }
        }
        if !agents.is_empty() {
            groups.push((agents, rules));
        }

        let specific: Vec<&(Vec<String>, Vec<Rule>)> = groups
            .iter()
            .filter(|(a, _)| {
                a.iter()
                    .any(|x| x != "*" && !x.is_empty() && agent.contains(x.as_str()))
            })
            .collect();
        let chosen: Vec<&(Vec<String>, Vec<Rule>)> = if specific.is_empty() {
            groups
                .iter()
                .filter(|(a, _)| a.iter().any(|x| x == "*"))
                .collect()
        } else {
            specific
        };
        Self {
            rules: chosen.into_iter().flat_map(|(_, r)| r.clone()).collect(),
            disallow_all: false,
        }
    }

    /// `path_and_query` is e.g. `/docs/page?x=1`.
    pub fn is_allowed(&self, path_and_query: &str) -> bool {
        if self.disallow_all {
            return false;
        }
        let mut best: Option<(usize, bool)> = None;
        for r in &self.rules {
            if pattern_matches(&r.pattern, path_and_query) {
                let len = r.pattern.len();
                best = match best {
                    None => Some((len, r.allow)),
                    Some((l, a)) if len > l || (len == l && r.allow && !a) => Some((len, r.allow)),
                    keep => keep,
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }
}

fn pattern_matches(pat: &str, path: &str) -> bool {
    let (pat, anchored) = match pat.strip_suffix('$') {
        Some(p) => (p, true),
        None => (pat, false),
    };
    let parts: Vec<&str> = pat.split('*').collect();
    if !path.starts_with(parts[0]) {
        return false;
    }
    let mut pos = parts[0].len();
    if parts.len() == 1 {
        return !anchored || path.len() == pos;
    }
    let last = parts.len() - 1;
    for (i, part) in parts.iter().enumerate().skip(1) {
        if i == last && anchored {
            return path[pos..].ends_with(part);
        }
        match path[pos..].find(part) {
            Some(idx) => pos += idx + part.len(),
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXT: &str = "User-agent: *\nDisallow: /private\nAllow: /private/public\nDisallow: /*.pdf$\n\n\
User-agent: webrecall\nDisallow: /secret\n";

    #[test]
    fn specific_group_overrides_star() {
        let r = Robots::parse(TXT, "webrecall");
        assert!(!r.is_allowed("/secret/x"));
        assert!(r.is_allowed("/private/x")); // star rules ignored for a specific match
    }

    #[test]
    fn star_group_longest_match_and_wildcards() {
        let r = Robots::parse(TXT, "otherbot");
        assert!(!r.is_allowed("/private/x"));
        assert!(r.is_allowed("/private/public/page"));
        assert!(!r.is_allowed("/files/report.pdf"));
        assert!(r.is_allowed("/files/report.pdf?download=1"));
        assert!(r.is_allowed("/docs"));
    }

    #[test]
    fn empty_disallow_allows_everything() {
        let r = Robots::parse("User-agent: *\nDisallow:\n", "x");
        assert!(r.is_allowed("/anything"));
    }

    #[test]
    fn disallow_all_and_allow_all() {
        assert!(!Robots::disallow_all().is_allowed("/"));
        assert!(Robots::allow_all().is_allowed("/"));
        assert!(!Robots::parse("User-agent: *\nDisallow: /\n", "x").is_allowed("/a"));
    }
}
