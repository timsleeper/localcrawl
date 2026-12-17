//! Structured error type shared by the CLI, HTTP API and MCP server.

use serde::Serialize;
use std::fmt;

/// Machine-readable error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    HostNotAllowed,
    BlockedTarget,
    RobotsBlocked,
    NotFound,
    JobNotFound,
    ScrapeTimeout,
    ResponseTooLarge,
    UnsupportedMediaType,
    UnsupportedContentType,
    DocumentParseFailed,
    ParseFailed,
    NoBrowser,
    FetchFailed,
    RenderFailed,
}

impl ErrorCode {
    /// The wire representation, e.g. `"BLOCKED_TARGET"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadRequest => "BAD_REQUEST",
            ErrorCode::Unauthorized => "UNAUTHORIZED",
            ErrorCode::HostNotAllowed => "HOST_NOT_ALLOWED",
            ErrorCode::BlockedTarget => "BLOCKED_TARGET",
            ErrorCode::RobotsBlocked => "ROBOTS_BLOCKED",
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::JobNotFound => "JOB_NOT_FOUND",
            ErrorCode::ScrapeTimeout => "SCRAPE_TIMEOUT",
            ErrorCode::ResponseTooLarge => "RESPONSE_TOO_LARGE",
            ErrorCode::UnsupportedMediaType => "UNSUPPORTED_MEDIA_TYPE",
            ErrorCode::UnsupportedContentType => "UNSUPPORTED_CONTENT_TYPE",
            ErrorCode::DocumentParseFailed => "DOCUMENT_PARSE_FAILED",
            ErrorCode::ParseFailed => "PARSE_FAILED",
            ErrorCode::NoBrowser => "NO_BROWSER",
            ErrorCode::FetchFailed => "FETCH_FAILED",
            ErrorCode::RenderFailed => "RENDER_FAILED",
        }
    }

    /// HTTP status used by the REST API for this code.
    pub fn http_status(self) -> u16 {
        match self {
            ErrorCode::BadRequest => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::HostNotAllowed | ErrorCode::BlockedTarget | ErrorCode::RobotsBlocked => 403,
            ErrorCode::NotFound | ErrorCode::JobNotFound => 404,
            ErrorCode::ScrapeTimeout => 408,
            ErrorCode::ResponseTooLarge => 413,
            ErrorCode::UnsupportedMediaType | ErrorCode::UnsupportedContentType => 415,
            ErrorCode::DocumentParseFailed => 422,
            ErrorCode::ParseFailed => 500,
            ErrorCode::NoBrowser => 501,
            ErrorCode::FetchFailed | ErrorCode::RenderFailed => 502,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with a stable code and a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    /// For `ROBOTS_BLOCKED`: the URL robots.txt disallows. After a redirect,
    /// it differs from the URL requested.
    pub blocked_url: Option<String>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            blocked_url: None,
        }
    }

    /// robots.txt disallows `url`, so it was not requested.
    pub fn robots_blocked(url: &url::Url) -> Self {
        Error {
            blocked_url: Some(url.to_string()),
            ..Error::new(
                ErrorCode::RobotsBlocked,
                format!("robots.txt disallows {url}"),
            )
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::BadRequest, message)
    }

    pub fn blocked(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::BlockedTarget, message)
    }

    pub fn fetch(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::FetchFailed, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::ScrapeTimeout, message)
    }

    pub fn parse(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::ParseFailed, message)
    }

    pub fn document(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::DocumentParseFailed, message)
    }

    pub fn render(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::RenderFailed, message)
    }

    pub fn no_browser(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::NoBrowser, message)
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::ResponseTooLarge, message)
    }

    /// The JSON error envelope `{ "success": false, "code": ..., "error": ... }`.
    pub fn envelope(&self) -> serde_json::Value {
        serde_json::json!({
            "success": false,
            "code": self.code.as_str(),
            "error": self.message,
        })
    }

    /// Envelope that also names the URL (used by the CLI and job error lists).
    pub fn envelope_with_url(&self, url: &str) -> serde_json::Value {
        serde_json::json!({
            "success": false,
            "url": url,
            "code": self.code.as_str(),
            "error": self.message,
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_serialize_screaming_snake_case() {
        let v = serde_json::to_value(ErrorCode::UnsupportedContentType).unwrap();
        assert_eq!(v, "UNSUPPORTED_CONTENT_TYPE");
        assert_eq!(ErrorCode::JobNotFound.as_str(), "JOB_NOT_FOUND");
    }

    #[test]
    fn status_mapping_matches_table() {
        assert_eq!(ErrorCode::BadRequest.http_status(), 400);
        assert_eq!(ErrorCode::Unauthorized.http_status(), 401);
        assert_eq!(ErrorCode::HostNotAllowed.http_status(), 403);
        assert_eq!(ErrorCode::BlockedTarget.http_status(), 403);
        assert_eq!(ErrorCode::NotFound.http_status(), 404);
        assert_eq!(ErrorCode::JobNotFound.http_status(), 404);
        assert_eq!(ErrorCode::ScrapeTimeout.http_status(), 408);
        assert_eq!(ErrorCode::ResponseTooLarge.http_status(), 413);
        assert_eq!(ErrorCode::UnsupportedMediaType.http_status(), 415);
        assert_eq!(ErrorCode::UnsupportedContentType.http_status(), 415);
        assert_eq!(ErrorCode::DocumentParseFailed.http_status(), 422);
        assert_eq!(ErrorCode::ParseFailed.http_status(), 500);
        assert_eq!(ErrorCode::NoBrowser.http_status(), 501);
        assert_eq!(ErrorCode::FetchFailed.http_status(), 502);
        assert_eq!(ErrorCode::RenderFailed.http_status(), 502);
    }

    #[test]
    fn envelope_shape() {
        let e = Error::blocked("nope");
        let v = e.envelope();
        assert_eq!(v["success"], false);
        assert_eq!(v["code"], "BLOCKED_TARGET");
        assert_eq!(v["error"], "nope");
    }
}
