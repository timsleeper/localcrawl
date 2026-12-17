//! Centralized branding strings.
//!
//! Every user-visible product identity string lives here so the binary/crate
//! can be renamed by editing a single module.

/// Product / engine name used in JSON payloads (`/health`, MCP server info).
pub const NAME: &str = "localcrawl";

/// Binary name as invoked from the shell.
pub const BINARY: &str = "localcrawl";

/// Semantic version of this build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Product token used in the User-Agent header and for robots.txt group matching.
pub const UA_TOKEN: &str = "LocalCrawl";

/// Prefix for all environment variables (`LOCALCRAWL_*`).
pub const ENV_PREFIX: &str = "LOCALCRAWL_";

/// Environment variable names.
pub const ENV_BROWSER: &str = "LOCALCRAWL_BROWSER";
pub const ENV_CHROME_PATH: &str = "LOCALCRAWL_CHROME_PATH";
pub const ENV_TOKEN: &str = "LOCALCRAWL_TOKEN";
pub const ENV_ALLOW_PRIVATE: &str = "LOCALCRAWL_ALLOW_PRIVATE";
pub const ENV_USER_AGENT: &str = "LOCALCRAWL_USER_AGENT";
pub const ENV_SCROLL: &str = "LOCALCRAWL_SCROLL";
pub const ENV_TRACE: &str = "LOCALCRAWL_TRACE";
pub const ENV_JOB_TTL_SECS: &str = "LOCALCRAWL_JOB_TTL_SECS";

/// Default MCP server key written by `init`.
pub const DEFAULT_SERVER_NAME: &str = "localcrawl";

/// Suffix appended to config files backed up by `init`.
pub const BACKUP_SUFFIX: &str = ".localcrawl-bak";

/// Prefix for temporary Chrome profile directories.
pub const CHROME_PROFILE_PREFIX: &str = "localcrawl-chrome";

/// MCP tool name prefix.
pub const TOOL_PREFIX: &str = "localcrawl";

/// Default browser-compatible User-Agent identifying the tool.
pub fn default_user_agent() -> String {
    format!(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36 {UA_TOKEN}/{VERSION}"
    )
}

/// Returns true when an environment value is "truthy" (`1`, `true`, `yes`, `on`).
pub fn is_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Reads a boolean environment flag.
pub fn env_flag(name: &str) -> bool {
    std::env::var(name).map(|v| is_truthy(&v)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_contains_token_and_version() {
        let ua = default_user_agent();
        assert!(ua.starts_with("Mozilla/5.0"));
        assert!(ua.ends_with(&format!("{UA_TOKEN}/{VERSION}")));
    }

    #[test]
    fn truthy_values() {
        for v in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(is_truthy(v), "{v}");
        }
        for v in ["0", "false", "", "no", "off", "2"] {
            assert!(!is_truthy(v), "{v}");
        }
    }

    #[test]
    fn env_names_share_prefix() {
        for name in [
            ENV_BROWSER,
            ENV_CHROME_PATH,
            ENV_TOKEN,
            ENV_ALLOW_PRIVATE,
            ENV_USER_AGENT,
            ENV_SCROLL,
            ENV_TRACE,
            ENV_JOB_TTL_SECS,
        ] {
            assert!(name.starts_with(ENV_PREFIX));
        }
    }
}
