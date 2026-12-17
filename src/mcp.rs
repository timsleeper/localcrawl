//! Native Model Context Protocol server over stdio: newline-delimited
//! JSON-RPC 2.0. stdout carries protocol messages only; diagnostics go to
//! stderr.

use crate::api::{
    Object, parse_batch_request, parse_crawl_request, parse_map_request, required_string,
};
use crate::brand;
use crate::crawl::map;
use crate::engine::Engine;
use crate::error::Error;
use crate::jobs::{JobKind, JobStore, start_batch, start_crawl};
use crate::model::ScrapeOptions;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

pub const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// Grace period for in-flight tool calls after stdin closes.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum accepted message size (one line).
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

pub const TOOL_SCRAPE: &str = "localcrawl_scrape";
pub const TOOL_MAP: &str = "localcrawl_map";
pub const TOOL_CRAWL: &str = "localcrawl_crawl";
pub const TOOL_CHECK_CRAWL: &str = "localcrawl_check_crawl_status";
pub const TOOL_CANCEL_CRAWL: &str = "localcrawl_cancel_crawl";
pub const TOOL_BATCH: &str = "localcrawl_batch_scrape";
pub const TOOL_CHECK_BATCH: &str = "localcrawl_check_batch_status";

fn string_array() -> Value {
    json!({ "type": "array", "items": { "type": "string" } })
}

fn formats_schema() -> Value {
    json!({
        "type": "array",
        "items": { "type": "string", "enum": ["markdown", "html", "rawHtml", "links", "screenshot"] },
        "description": "Output formats (default [\"markdown\"])."
    })
}

/// Tool definitions for `tools/list`.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": TOOL_SCRAPE,
            "description": "Scrape one web page or document (HTML, PDF, Office, EPUB) locally and return LLM-ready Markdown plus metadata. Uses headless Chrome automatically for JavaScript-heavy pages when available.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL to scrape (bare domains get https://)." },
                    "formats": formats_schema(),
                    "onlyMainContent": { "type": "boolean", "description": "Strip navigation, headers, footers and boilerplate (default true)." },
                    "includeTags": { "type": "array", "items": { "type": "string" }, "description": "CSS selectors to keep exclusively." },
                    "excludeTags": { "type": "array", "items": { "type": "string" }, "description": "CSS selectors to remove." },
                    "waitFor": { "type": "number", "description": "Extra milliseconds to wait after load (max 30000; uses the browser)." },
                    "timeout": { "type": "number", "description": "Timeout in milliseconds (default 30000)." },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Extra HTTP request headers." }
                },
                "required": ["url"]
            }
        },
        {
            "name": TOOL_MAP,
            "description": "Discover URLs on a site from its sitemaps and start page without scraping every page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "search": { "type": "string", "description": "Case-insensitive substring filter." },
                    "limit": { "type": "number", "description": "Maximum URLs (default 5000)." },
                    "includeSubdomains": { "type": "boolean", "description": "Include subdomains (default true)." },
                    "sitemap": { "type": "string", "enum": ["include", "skip", "only"] }
                },
                "required": ["url"]
            }
        },
        {
            "name": TOOL_CRAWL,
            "description": "Start an asynchronous crawl of a site. Returns a job id immediately; poll it with localcrawl_check_crawl_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "limit": { "type": "number", "description": "Maximum pages (default 100)." },
                    "maxDiscoveryDepth": { "type": "number" },
                    "includePaths": string_array(),
                    "excludePaths": string_array(),
                    "crawlEntireDomain": { "type": "boolean" },
                    "allowSubdomains": { "type": "boolean" },
                    "allowExternalLinks": { "type": "boolean" },
                    "sitemap": { "type": "string", "enum": ["include", "skip", "only"] },
                    "ignoreRobotsTxt": { "type": "boolean" },
                    "onlyMainContent": { "type": "boolean" },
                    "formats": formats_schema()
                },
                "required": ["url"]
            }
        },
        {
            "name": TOOL_CHECK_CRAWL,
            "description": "Get the status, counts, errors and scraped pages of a crawl job.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": TOOL_CANCEL_CRAWL,
            "description": "Cancel a running crawl job.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": TOOL_BATCH,
            "description": "Start an asynchronous batch scrape of many URLs. Returns a job id; poll it with localcrawl_check_batch_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "urls": string_array(),
                    "maxConcurrency": { "type": "number", "description": "Parallel scrapes (default 16, max 128)." },
                    "formats": formats_schema(),
                    "onlyMainContent": { "type": "boolean" },
                    "timeout": { "type": "number" }
                },
                "required": ["urls"]
            }
        },
        {
            "name": TOOL_CHECK_BATCH,
            "description": "Get the status, counts, errors and scraped pages of a batch scrape job.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        }
    ])
}

/// Server state shared by request handlers.
#[derive(Clone)]
pub struct McpServer {
    engine: Engine,
    jobs: Arc<JobStore>,
}

fn success(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_text(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({ "content": [{ "type": "text", "text": text }], "isError": false })
}

fn tool_error(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

fn error_text(e: &Error) -> String {
    format!("{}: {}", e.code, e.message)
}

impl McpServer {
    pub fn new(engine: Engine, jobs: Arc<JobStore>) -> Self {
        McpServer { engine, jobs }
    }

    /// Handles one decoded message; `None` for notifications.
    pub async fn handle(&self, msg: Value) -> Option<Value> {
        let Some(obj) = msg.as_object() else {
            return Some(failure(&Value::Null, INVALID_REQUEST, "invalid request"));
        };
        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(Value::as_str);
        let Some(method) = method else {
            // A response from the client (we send no requests) or garbage.
            return id.map(|id| failure(&id, INVALID_REQUEST, "missing method"));
        };
        let Some(id) = id else {
            // Notifications (e.g. notifications/initialized) need no reply.
            return None;
        };
        let params = obj.get("params").cloned().unwrap_or(json!({}));
        Some(match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(LATEST_PROTOCOL_VERSION);
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                    requested
                } else {
                    LATEST_PROTOCOL_VERSION
                };
                success(
                    &id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": { "name": brand::NAME, "version": brand::VERSION },
                        "instructions": "Local web scraping: use localcrawl_scrape for single pages, localcrawl_map to list a site's URLs, and localcrawl_crawl / localcrawl_batch_scrape for asynchronous multi-page jobs (poll their status tools)."
                    }),
                )
            }
            "ping" => success(&id, json!({})),
            "tools/list" => success(&id, json!({ "tools": tool_definitions() })),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(failure(&id, INVALID_PARAMS, "missing tool name"));
                };
                let empty = Object::new();
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => &empty,
                    Some(Value::Object(o)) => o,
                    Some(_) => {
                        return Some(failure(&id, INVALID_PARAMS, "arguments must be an object"));
                    }
                };
                match self.call_tool(name, args).await {
                    Some(result) => success(&id, result),
                    None => failure(&id, INVALID_PARAMS, &format!("unknown tool: {name}")),
                }
            }
            _ => failure(
                &id,
                METHOD_NOT_FOUND,
                &format!("method not found: {method}"),
            ),
        })
    }

    /// Runs a tool; `None` if the tool does not exist.
    pub async fn call_tool(&self, name: &str, args: &Object) -> Option<Value> {
        let result: Result<Value, String> = match name {
            TOOL_SCRAPE => async {
                let url = required_string(args, "url")?;
                let opts = ScrapeOptions::from_json(args)?;
                let doc = self.engine.scrape(&url, &opts).await?;
                serde_json::to_value(&doc).map_err(|e| Error::parse(e.to_string()))
            }
            .await
            .map_err(|e| error_text(&e)),
            TOOL_MAP => async {
                let (url, opts) = parse_map_request(args)?;
                let found = map(&self.engine, &url, &opts).await?;
                let links: Vec<String> = found.links.into_iter().map(|l| l.url).collect();
                Ok::<Value, Error>(json!({ "links": links }))
            }
            .await
            .map_err(|e| error_text(&e)),
            TOOL_CRAWL => parse_crawl_request(args)
                .and_then(|(url, opts)| start_crawl(&self.engine, &self.jobs, &url, opts))
                .map(|id| json!({ "id": id, "status": "scraping" }))
                .map_err(|e| error_text(&e)),
            TOOL_BATCH => parse_batch_request(args)
                .map(|(urls, opts, c)| {
                    let id = start_batch(&self.engine, &self.jobs, urls, opts, c);
                    json!({ "id": id, "status": "scraping" })
                })
                .map_err(|e| error_text(&e)),
            TOOL_CHECK_CRAWL | TOOL_CHECK_BATCH | TOOL_CANCEL_CRAWL => {
                let kind = if name == TOOL_CHECK_BATCH {
                    JobKind::Batch
                } else {
                    JobKind::Crawl
                };
                match required_string(args, "id") {
                    Err(e) => Err(error_text(&e)),
                    Ok(id) if name == TOOL_CANCEL_CRAWL => self
                        .jobs
                        .cancel(&id, kind)
                        .map(|s| json!({ "status": s.as_str() }))
                        .ok_or_else(|| {
                            format!("JOB_NOT_FOUND: no crawl job '{id}' (unknown or expired)")
                        }),
                    Ok(id) => self.jobs.status(&id, kind).ok_or_else(|| {
                        format!("JOB_NOT_FOUND: no job '{id}' of this kind (unknown or expired)")
                    }),
                }
            }
            _ => return None,
        };
        Some(match result {
            Ok(v) => tool_text(&v),
            Err(msg) => tool_error(&msg),
        })
    }
}

/// Serves MCP over a line-oriented reader/writer until EOF.
pub async fn run<R, W>(server: McpServer, reader: R, writer: W) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        let mut writer = writer;
        while let Some(msg) = rx.recv().await {
            let mut line = msg.to_string();
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut tasks = JoinSet::new();
    let mut lines = reader;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = (&mut lines)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            break;
        }
        if buf.len() > MAX_LINE_BYTES && !buf.ends_with(b"\n") {
            let _ = tx.send(failure(&Value::Null, INVALID_REQUEST, "message too large"));
            // Skip the rest of the oversized line.
            loop {
                buf.clear();
                let n = (&mut lines)
                    .take(MAX_LINE_BYTES as u64)
                    .read_until(b'\n', &mut buf)
                    .await?;
                if n == 0 || buf.ends_with(b"\n") {
                    break;
                }
            }
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(failure(
                    &Value::Null,
                    PARSE_ERROR,
                    &format!("parse error: {e}"),
                ));
                continue;
            }
        };
        if msg.is_array() {
            let _ = tx.send(failure(
                &Value::Null,
                INVALID_REQUEST,
                "JSON-RPC batches are not supported",
            ));
            continue;
        }
        let server = server.clone();
        let tx = tx.clone();
        tasks.spawn(async move {
            if let Some(resp) = server.handle(msg).await {
                let _ = tx.send(resp);
            }
        });
        // Reap finished handlers so the set does not grow unbounded.
        while tasks.try_join_next().is_some() {}
    }
    // stdin closed: let in-flight calls finish briefly, then stop.
    let _ = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.abort_all();
    drop(tx);
    let _ = writer_task.await;
    Ok(())
}

/// `localcrawl mcp`: stdio transport, idle trimmer, signal handling and
/// browser shutdown.
pub async fn serve_stdio(engine: Engine) -> std::io::Result<()> {
    let jobs = JobStore::new(crate::jobs::DEFAULT_JOB_TTL);
    let server = McpServer::new(engine.clone(), jobs.clone());
    let trimmer = crate::lifecycle::spawn_idle_trimmer(engine.activity());
    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    let result = tokio::select! {
        r = run(server, stdin, stdout) => r,
        _ = crate::lifecycle::shutdown_signal() => Ok(()),
    };
    trimmer.abort();
    jobs.cancel_all();
    engine.shutdown().await;
    result
}
