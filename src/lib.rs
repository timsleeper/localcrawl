//! `localcrawl`: a single-binary, local-first web scraping engine that turns
//! web pages and documents into LLM-ready Markdown.
//!
//! The library never writes to stdout; the binary owns stdout so that the MCP
//! stdio transport and CLI JSON output stay clean.
#![deny(clippy::print_stdout)]

pub mod api;
pub mod brand;
pub mod browser;
pub mod charset;
pub mod crawl;
pub mod docs;
pub mod engine;
pub mod error;
pub mod fetch;
pub mod heuristics;
pub mod html;
pub mod init;
pub mod jobs;
pub mod lifecycle;
pub mod mcp;
pub mod model;
pub mod policy;
pub mod server;
pub mod sniff;

pub use engine::{BrowserMode, Engine, EngineConfig};
pub use error::{Error, ErrorCode, Result};
pub use policy::NetworkPolicy;
