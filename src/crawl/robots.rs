//! `robots.txt` parsing and matching (RFC 9309).

use crate::brand;
use crate::fetch::{FetchOptions, Fetcher};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::OnceCell;
use url::Url;

/// Whether `s` is a valid robots.txt product token (RFC 9309 §2.2.1:
/// letters, `_` and `-`).
pub fn valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphabetic() || c == '_' || c == '-')
}

/// The robots.txt product token a User-Agent identifies as: the name in a
/// `(compatible; NAME/1.0)` comment, else `LocalCrawl` when the User-Agent
/// carries that product token. `None` means no group names this crawler,
/// so only the `*` group applies.
pub fn token_from_user_agent(ua: &str) -> Option<String> {
    for comment in ua.split('(').skip(1) {
        let comment = comment.split(')').next().unwrap_or("");
        let mut parts = comment.split(';');
        if parts
            .next()
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("compatible"))
            && let Some(name) = parts.next()
        {
            let name: String = name
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphabetic() || *c == '_' || *c == '-')
                .collect();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    ua.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ';'))
        .any(|t| {
            t.split('/')
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case(brand::UA_TOKEN))
        })
        .then(|| brand::UA_TOKEN.to_string())
}

/// RFC 9309 asks crawlers to parse at least 500 KiB.
pub const MAX_ROBOTS_BYTES: usize = 512 * 1024;
pub const ROBOTS_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_CRAWL_DELAY_SECS: f64 = 30.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    allow: bool,
    pattern: String,
}

#[derive(Debug, Clone, Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
    crawl_delay: Option<f64>,
}

/// A parsed robots.txt file.
#[derive(Debug, Clone, Default)]
pub struct RobotsTxt {
    groups: Vec<Group>,
    pub sitemaps: Vec<String>,
}

/// Rules applying to one user-agent.
#[derive(Debug, Clone, Default)]
pub struct RobotsRules {
    rules: Vec<Rule>,
    disallow_all: bool,
    /// `Crawl-delay` in seconds, clamped to `0.0..=30.0`.
    pub crawl_delay: Option<f64>,
}

/// Percent-decodes unreserved characters and upper-cases escapes so that
/// equivalent encodings compare equal.
fn normalize_encoding(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            let b = (h * 16 + l) as u8;
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                out.push(b as char);
            } else {
                out.push('%');
                out.push(bytes[i + 1].to_ascii_uppercase() as char);
                out.push(bytes[i + 2].to_ascii_uppercase() as char);
            }
            i += 3;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        i += ch.len_utf8();
    }
    out
}

impl RobotsTxt {
    pub fn parse(text: &str) -> RobotsTxt {
        let mut robots = RobotsTxt::default();
        let mut current: Option<Group> = None;
        let mut in_rules = false;
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    if in_rules || current.is_none() {
                        if let Some(g) = current.take() {
                            robots.groups.push(g);
                        }
                        current = Some(Group::default());
                        in_rules = false;
                    }
                    if let Some(g) = current.as_mut() {
                        g.agents.push(value.to_ascii_lowercase());
                    }
                }
                "allow" | "disallow" => {
                    in_rules = true;
                    if let Some(g) = current.as_mut()
                        && !value.is_empty()
                    {
                        g.rules.push(Rule {
                            allow: key == "allow",
                            pattern: normalize_encoding(value),
                        });
                    }
                }
                "crawl-delay" => {
                    in_rules = true;
                    if let Some(g) = current.as_mut()
                        && let Ok(d) = value.parse::<f64>()
                        && d.is_finite()
                    {
                        g.crawl_delay = Some(d.clamp(0.0, MAX_CRAWL_DELAY_SECS));
                    }
                }
                "sitemap" if !value.is_empty() => {
                    robots.sitemaps.push(value.to_string());
                }
                _ => {}
            }
        }
        if let Some(g) = current {
            robots.groups.push(g);
        }
        robots
    }

    /// Rules for a product token, falling back to the `*` group(s).
    pub fn rules_for(&self, token: &str) -> RobotsRules {
        let token = token.to_ascii_lowercase();
        let product = |agent: &str| -> bool {
            let name = agent
                .split(|c: char| c == '/' || c.is_whitespace())
                .next()
                .unwrap_or("");
            name == token
        };
        let mut matched: Vec<&Group> = self
            .groups
            .iter()
            .filter(|g| g.agents.iter().any(|a| product(a)))
            .collect();
        if matched.is_empty() {
            matched = self
                .groups
                .iter()
                .filter(|g| g.agents.iter().any(|a| a == "*"))
                .collect();
        }
        let mut out = RobotsRules::default();
        for g in matched {
            out.rules.extend(g.rules.iter().cloned());
            if g.crawl_delay.is_some() {
                out.crawl_delay = g.crawl_delay;
            }
        }
        out
    }
}

/// RFC 9309 pattern match (`*` wildcard, `$` end anchor) against a path.
fn pattern_matches(pattern: &str, path: &str) -> bool {
    let (pat, anchored) = match pattern.strip_suffix('$') {
        Some(p) => (p, true),
        None => (pattern, false),
    };
    let parts: Vec<&str> = pat.split('*').collect();
    let mut pos = 0usize;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            if !path.starts_with(part) {
                return false;
            }
            pos = part.len();
            continue;
        }
        let is_last = i == parts.len() - 1;
        if is_last && anchored {
            return path.len() >= pos + part.len() && path.ends_with(part);
        }
        match path[pos..].find(part) {
            Some(idx) => pos += idx + part.len(),
            None => return false,
        }
    }
    !anchored || pos == path.len()
}

impl RobotsRules {
    /// Everything allowed (missing robots.txt).
    pub fn allow_all() -> RobotsRules {
        RobotsRules::default()
    }

    /// Everything disallowed (robots.txt unreachable, RFC 9309 §2.3.1.4).
    pub fn disallow_all() -> RobotsRules {
        RobotsRules {
            disallow_all: true,
            ..RobotsRules::default()
        }
    }

    /// Longest-match evaluation; on equal length `allow` wins.
    pub fn allowed_path(&self, path_and_query: &str) -> bool {
        if path_and_query == "/robots.txt" {
            return true;
        }
        if self.disallow_all {
            return false;
        }
        let path = normalize_encoding(path_and_query);
        let mut best: Option<(usize, bool)> = None;
        for r in &self.rules {
            if pattern_matches(&r.pattern, &path) {
                let len = r.pattern.len();
                best = match best {
                    Some((l, a)) if l > len || (l == len && a) => Some((l, a)),
                    _ => Some((len, r.allow)),
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }

    pub fn allowed(&self, url: &Url) -> bool {
        let mut pq = url.path().to_string();
        if let Some(q) = url.query() {
            pq.push('?');
            pq.push_str(q);
        }
        self.allowed_path(&pq)
    }
}

/// robots.txt of one origin, as fetched.
#[derive(Debug, Clone, Default)]
pub struct RobotsInfo {
    pub rules: RobotsRules,
    pub sitemaps: Vec<Url>,
}

/// Fetches and parses `<origin>/robots.txt` through the guarded fetcher.
/// 4xx and policy refusals mean "no restrictions"; 5xx and transport errors
/// mean "complete disallow" (RFC 9309 §2.3.1.3–§2.3.1.4).
pub async fn load_robots(fetcher: &Fetcher, origin: &Url, token: &str) -> RobotsInfo {
    let Ok(robots_url) = origin.join("/robots.txt") else {
        return RobotsInfo::default();
    };
    let opts = FetchOptions {
        timeout: ROBOTS_TIMEOUT,
        max_bytes: MAX_ROBOTS_BYTES * 4,
        ..FetchOptions::default()
    };
    match fetcher.fetch(&robots_url, &opts).await {
        Ok(resp) if (200..300).contains(&resp.status) => {
            let body = &resp.body[..resp.body.len().min(MAX_ROBOTS_BYTES)];
            let text = String::from_utf8_lossy(body);
            let parsed = RobotsTxt::parse(&text);
            let sitemaps = parsed
                .sitemaps
                .iter()
                .filter_map(|s| resp.url.join(s).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .collect();
            RobotsInfo {
                rules: parsed.rules_for(token),
                sitemaps,
            }
        }
        Ok(resp) if resp.status >= 500 => RobotsInfo {
            rules: RobotsRules::disallow_all(),
            sitemaps: Vec::new(),
        },
        Ok(_) => RobotsInfo::default(),
        Err(e) if e.code == crate::ErrorCode::BlockedTarget => RobotsInfo::default(),
        Err(e) if e.code == crate::ErrorCode::ResponseTooLarge => RobotsInfo::default(),
        Err(_) => RobotsInfo {
            rules: RobotsRules::disallow_all(),
            sitemaps: Vec::new(),
        },
    }
}

/// Checks URLs against their own origin's robots.txt, fetching each
/// origin's file once. One guard covers every URL a crawl, scrape or map
/// requests, redirect targets included.
#[derive(Debug)]
pub struct RobotsGuard {
    fetcher: Fetcher,
    token: String,
    origins: Mutex<HashMap<String, Arc<OnceCell<RobotsRules>>>>,
}

impl RobotsGuard {
    /// A guard that obeys the robots.txt group for `token`.
    pub fn new(fetcher: Fetcher, token: &str) -> Self {
        RobotsGuard {
            fetcher,
            token: token.to_string(),
            origins: Mutex::default(),
        }
    }

    /// Uses `rules` for `url`'s origin instead of fetching its robots.txt.
    pub fn preload(&self, url: &Url, rules: RobotsRules) {
        self.origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                url.origin().ascii_serialization(),
                Arc::new(OnceCell::from(rules)),
            );
    }

    /// Whether `url`'s robots.txt allows it.
    pub async fn allowed(&self, url: &Url) -> bool {
        let cell = self
            .origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(url.origin().ascii_serialization())
            .or_default()
            .clone();
        // Boxed: fetching robots.txt goes through the fetcher, which calls
        // this guard for redirect hops (never for robots.txt itself).
        cell.get_or_init(|| async {
            Box::pin(load_robots(&self.fetcher, url, &self.token))
                .await
                .rules
        })
        .await
        .allowed(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# comment
User-agent: Googlebot
Disallow: /

User-agent: *
Disallow: /private/
Allow: /private/public
Disallow: /*.json$
Disallow: /tmp*/cache
Crawl-delay: 2.5

User-agent: LocalCrawl/1.0
User-agent: other
Disallow: /nolocal
Allow: /nolocal/ok

Sitemap: https://example.com/sitemap.xml
sitemap: /relative-sitemap.xml
";

    #[test]
    fn agent_specific_group_wins() {
        let r = RobotsTxt::parse(SAMPLE);
        assert_eq!(r.sitemaps.len(), 2);
        let ours = r.rules_for("LocalCrawl");
        assert!(!ours.allowed_path("/nolocal/x"));
        assert!(ours.allowed_path("/nolocal/ok/y"));
        // The * group does not apply when a specific group matched.
        assert!(ours.allowed_path("/private/x"));
        assert_eq!(ours.crawl_delay, None);
    }

    #[test]
    fn wildcard_group_fallback() {
        let r = RobotsTxt::parse(SAMPLE);
        let star = r.rules_for("SomeBot");
        assert!(!star.allowed_path("/private/x"));
        assert!(star.allowed_path("/private/public/page"));
        assert!(!star.allowed_path("/data/file.json"));
        assert!(star.allowed_path("/data/file.json?x=1"));
        assert!(!star.allowed_path("/tmp123/cache/x"));
        assert!(star.allowed_path("/tmp123/other"));
        assert!(star.allowed_path("/"));
        assert!(star.allowed_path("/robots.txt"));
        assert_eq!(star.crawl_delay, Some(2.5));
    }

    #[test]
    fn tie_prefers_allow_and_encoding_is_normalized() {
        let r = RobotsTxt::parse(
            "User-agent: *\nDisallow: /page\nAllow: /page\nDisallow: /%7euser\nDisallow: /caf%c3%a9\n",
        );
        let rules = r.rules_for("x");
        assert!(rules.allowed_path("/page"));
        assert!(!rules.allowed_path("/~user/home"));
        assert!(!rules.allowed_path("/café"));
    }

    #[test]
    fn empty_disallow_and_no_groups() {
        let r = RobotsTxt::parse("User-agent: *\nDisallow:\n");
        assert!(r.rules_for("LocalCrawl").allowed_path("/anything"));
        let r = RobotsTxt::parse("");
        assert!(r.rules_for("LocalCrawl").allowed_path("/anything"));
        assert!(!RobotsRules::disallow_all().allowed_path("/x"));
        assert!(RobotsRules::disallow_all().allowed_path("/robots.txt"));
    }

    #[test]
    fn crawl_delay_is_clamped() {
        let r = RobotsTxt::parse("User-agent: *\nCrawl-delay: 500\n");
        assert_eq!(r.rules_for("x").crawl_delay, Some(30.0));
        let r = RobotsTxt::parse("User-agent: *\nCrawl-delay: -3\n");
        assert_eq!(r.rules_for("x").crawl_delay, Some(0.0));
    }

    #[test]
    fn anchors_and_wildcards() {
        assert!(pattern_matches("/a*b$", "/axxb"));
        assert!(!pattern_matches("/a*b$", "/axxbc"));
        assert!(pattern_matches("/a$", "/a"));
        assert!(!pattern_matches("/a$", "/ab"));
        assert!(pattern_matches("*", "/anything"));
        assert!(pattern_matches("/*", "/"));
    }

    #[test]
    fn robots_token_comes_from_the_user_agent() {
        let token = |ua: &str| token_from_user_agent(ua);
        // The default User-Agent names LocalCrawl.
        assert_eq!(
            token(&crate::brand::default_user_agent()).as_deref(),
            Some("LocalCrawl")
        );
        // A crawler that names itself in a "compatible" comment.
        assert_eq!(
            token("Mozilla/5.0 (compatible; my-crawler/1.0)").as_deref(),
            Some("my-crawler")
        );
        assert_eq!(
            token("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)")
                .as_deref(),
            Some("Googlebot")
        );
        assert_eq!(
            token("Mozilla/5.0 (Compatible;  Some_Bot; v2)").as_deref(),
            Some("Some_Bot")
        );
        // A "compatible" comment wins over a LocalCrawl product token.
        assert_eq!(
            token("Mozilla/5.0 (compatible; acme) LocalCrawl/1.0").as_deref(),
            Some("acme")
        );
        assert_eq!(
            token("Tool/1 localcrawl/0.1").as_deref(),
            Some("LocalCrawl")
        );
        // Nothing to go on: only the * group applies.
        assert_eq!(token("curl/8.5.0"), None);
        assert_eq!(
            token("Mozilla/5.0 (X11; Linux x86_64) Chrome/141.0 Safari/537.36"),
            None
        );
        assert_eq!(token("Mozilla/5.0 (compatible; )"), None);
        // "LocalCrawler" is not LocalCrawl.
        assert_eq!(token("LocalCrawler/1.0"), None);
    }

    #[test]
    fn robots_agent_tokens_are_validated() {
        assert!(valid_token("my-crawler"));
        assert!(valid_token("Some_Bot"));
        assert!(!valid_token(""));
        assert!(!valid_token("my crawler"));
        assert!(!valid_token("bot/1.0"));
    }
}
