//! End-to-end tests of the `localcrawl` binary (argument handling, output
//! modes, exit codes and MCP stdio hygiene). Environment overrides apply to
//! the child process only.

mod common;

use common::{TempDir, lastmod_site_router, site_router, spawn_server};
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_localcrawl");

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn run(args: &[&str]) -> Output {
    run_env(args, &[]).await
}

async fn run_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env_remove("LOCALCRAWL_BROWSER")
        .env_remove("LOCALCRAWL_TOKEN")
        .env_remove("LOCALCRAWL_USER_AGENT")
        .stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().await.expect("spawn localcrawl");
    Output {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

#[tokio::test]
async fn version_help_and_argument_errors() {
    let o = run(&["--version"]).await;
    assert_eq!(o.code, 0);
    assert_eq!(
        o.stdout.trim(),
        format!("localcrawl {}", env!("CARGO_PKG_VERSION"))
    );
    let o = run(&["-V"]).await;
    assert_eq!(o.code, 0);
    let o = run(&["--help"]).await;
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("scrape") && o.stdout.contains("init"));

    let o = run(&[]).await;
    assert_eq!(o.code, 1);
    let o = run(&["--browser", "sometimes", "scrape", "example.com"]).await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("sometimes"), "{}", o.stderr);
    let o = run_env(
        &["scrape", "example.com"],
        &[("LOCALCRAWL_BROWSER", "bogus")],
    )
    .await;
    assert_eq!(o.code, 1);
    let o = run(&["scrape"]).await;
    assert_eq!(o.code, 1);
    let o = run(&[
        "--browser",
        "never",
        "scrape",
        "-H",
        "no-colon",
        "http://127.0.0.1:1/",
    ])
    .await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("invalid header"));
    let o = run(&["crawl", "http://127.0.0.1:1/", "--sitemap", "sometimes"]).await;
    assert_eq!(o.code, 1);
    let o = run(&["init", "--agent", "notepad", "--dry-run"]).await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("unknown agent"));
}

#[tokio::test]
async fn scrape_json_markdown_and_exit_codes() {
    let site = spawn_server(site_router()).await;
    let a = format!("http://127.0.0.1:{}/docs/a", site.port());
    let b = format!("http://127.0.0.1:{}/docs/binary", site.port());

    let o = run(&["--browser", "never", "scrape", &a, "-f", "markdown,links"]).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["success"], true);
    assert!(
        v["data"]["markdown"]
            .as_str()
            .unwrap()
            .starts_with("# Page A")
    );
    assert!(v["data"]["links"].is_array());

    let o = run(&["--browser", "off", "scrape", &a, &b]).await;
    assert_eq!(o.code, 1);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["success"], true);
    assert_eq!(arr[1]["success"], false);
    assert_eq!(arr[1]["url"], b);
    assert_eq!(arr[1]["code"], "UNSUPPORTED_CONTENT_TYPE");

    let o = run(&[
        "--browser",
        "never",
        "scrape",
        "--markdown",
        "-f",
        "markdown,bogus",
        &a,
    ])
    .await;
    assert_eq!(o.code, 0);
    assert!(o.stdout.starts_with("# Page A"));
    assert!(
        o.stderr
            .contains("warning: Ignored unsupported formats: bogus.")
    );

    let o = run(&["--browser", "never", "scrape", "--public-only", &a]).await;
    assert_eq!(o.code, 1);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["code"], "BLOCKED_TARGET");
}

#[tokio::test]
async fn crawl_and_map_commands() {
    let site = spawn_server(site_router()).await;
    let seed = format!("http://127.0.0.1:{}/docs/", site.port());
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &seed,
        "--limit",
        "2",
        "--sitemap",
        "skip",
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["success"], true);
    assert_eq!(v["status"], "completed");
    assert_eq!(v["total"], 2);
    assert_eq!(v["completed"], 2);
    assert_eq!(v["creditsUsed"], 0);
    assert!(v["elapsedSeconds"].is_number());
    assert!(v["robotsBlocked"].is_array());

    let dir = TempDir::new("cli-out");
    let out = dir.path().join("nested").join("out");
    let out_s = out.to_string_lossy().to_string();
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &seed,
        "--sitemap",
        "skip",
        "--max-depth",
        "0",
        "-o",
        &out_s,
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let lines: Vec<&str> = o.stdout.lines().collect();
    assert_eq!(lines.len(), 1);
    let cols: Vec<&str> = lines[0].split('\t').collect();
    assert_eq!(cols.len(), 3);
    assert_eq!(cols[0], localcrawl::crawl::export::file_name(cols[1]));
    assert!(cols[0].starts_with("127.0.0.1_"), "{}", cols[0]);
    assert_eq!(cols[2], "Docs Home");
    assert!(out.join(cols[0]).is_file());
    assert!(o.stderr.contains("1 pages in"), "{}", o.stderr);
    assert!(o.stderr.contains("saved to"));

    // Failed pages are named on stderr; stdout stays a pure TSV index.
    let binary = format!("http://127.0.0.1:{}/docs/binary", site.port());
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &binary,
        "--sitemap",
        "skip",
        "-o",
        &out_s,
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(o.stdout, "");
    assert!(
        o.stderr.contains(&format!("error: {binary}: ")),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("(UNSUPPORTED_CONTENT_TYPE)"),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("1 errors"), "{}", o.stderr);

    let o = run(&["--browser", "never", "map", &seed, "--sitemap", "only"]).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["links"].as_array().unwrap().len(), 2);
    assert!(v["links"][0].is_string());

    let o = run(&["--browser", "never", "crawl", &seed, "--include", "("]).await;
    assert_eq!(o.code, 1);
}

#[tokio::test]
async fn serve_refuses_public_bind_without_token() {
    let o = run(&["serve", "--host", "0.0.0.0", "--port", "0"]).await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("token"), "{}", o.stderr);
    let o = run(&["serve", "--host", "not-an-ip"]).await;
    assert_eq!(o.code, 1);
}

#[tokio::test]
async fn init_dry_run_writes_nothing() {
    let home = TempDir::new("cli-home");
    std::fs::create_dir_all(home.path().join(".cursor")).unwrap();
    let h = home.path().to_string_lossy().to_string();
    let appdata = home.path().join("AppData").join("Roaming");
    let ad = appdata.to_string_lossy().to_string();
    let env = [
        ("HOME", h.as_str()),
        ("USERPROFILE", h.as_str()),
        ("APPDATA", ad.as_str()),
        ("XDG_CONFIG_HOME", h.as_str()),
    ];
    let o = run_env(&["init", "--dry-run"], &env).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(o.stdout.contains("Cursor: would add"), "{}", o.stdout);
    assert!(!home.path().join(".cursor").join("mcp.json").exists());
    let o = run_env(
        &["init", "--dry-run", "--agent", "codex", "--public-only"],
        &env,
    )
    .await;
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("Codex: would add"));
    assert!(!home.path().join(".codex").exists());
}

#[tokio::test]
async fn mcp_stdio_carries_only_json() {
    let mut child = Command::new(BIN)
        .args(["--browser", "never", "mcp"])
        .env_remove("LOCALCRAWL_BROWSER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
        .await
        .unwrap();
    drop(stdin);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("mcp exits on EOF")
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("stdout line must be JSON"))
        .collect();
    assert_eq!(lines.len(), 2);
    let ids: Vec<i64> = lines.iter().map(|l| l["id"].as_i64().unwrap()).collect();
    assert!(ids.contains(&1) && ids.contains(&2));
}

/// `crawl` reports a limit that cut it short and a 429 that stopped it, in
/// the JSON, on stderr and in the exit code (issues #10 and #1).
#[tokio::test]
async fn crawl_reports_truncation_and_stops_on_429() {
    use axum::http::{StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};

    let site = spawn_server(site_router()).await;
    let seed = format!("http://127.0.0.1:{}/docs/", site.port());
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &seed,
        "--sitemap",
        "skip",
        "--limit",
        "2",
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["status"], "completed");
    assert_eq!(v["truncated"], true);
    assert!(v["notFetched"].as_u64().unwrap() >= 1, "{v}");
    assert!(v["stopped"].is_null());
    assert!(
        o.stderr.contains("warning: limit 2 reached"),
        "{}",
        o.stderr
    );

    async fn limited(uri: Uri) -> Response {
        match uri.path() {
            "/" => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html("Home", &["/a", "/b"]),
            )
                .into_response(),
            "/a" => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "30")],
                "slow down",
            )
                .into_response(),
            _ => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html("Other", &[]),
            )
                .into_response(),
        }
    }
    let site = spawn_server(axum::Router::new().fallback(limited)).await;
    let seed = format!("http://127.0.0.1:{}/", site.port());
    let base = [
        "--browser",
        "never",
        "crawl",
        &seed,
        "--sitemap",
        "skip",
        "--ignore-robots",
        "-c",
        "1",
    ];
    let o = run(&base).await;
    assert_eq!(o.code, 1, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["status"], "stopped");
    assert_eq!(v["stopped"]["statusCode"], 429);
    assert_eq!(v["stopped"]["retryAfter"], "30");
    assert_eq!(v["data"].as_array().unwrap().len(), 1);
    assert!(
        o.stderr.contains("crawl stopped:") && o.stderr.contains("Retry-After: 30"),
        "{}",
        o.stderr
    );

    // With --out, the same stop is reported on stderr and in the exit code.
    let dir = TempDir::new("cli-stop");
    let out_s = dir.path().to_string_lossy().to_string();
    let mut args = base.to_vec();
    args.extend(["-o", &out_s]);
    let o = run(&args).await;
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert_eq!(o.stdout.lines().count(), 1);
    assert!(o.stderr.contains("crawl stopped:"), "{}", o.stderr);
}

/// `--robots-agent` is validated and picks the robots.txt group (issue #5).
#[tokio::test]
async fn robots_agent_flag() {
    let o = run(&[
        "crawl",
        "http://127.0.0.1:9/",
        "--robots-agent",
        "my bot/1.0",
    ])
    .await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("RFC 9309"), "{}", o.stderr);

    // The mock site's only group is `*`, which blocks /docs/secret: a token
    // that names no group still gets it.
    let site = spawn_server(site_router()).await;
    let seed = format!("http://127.0.0.1:{}/docs/", site.port());
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &seed,
        "--sitemap",
        "skip",
        "--robots-agent",
        "SomeBot",
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["robotsBlocked"].as_array().unwrap().len(), 1, "{v}");
}

/// `map --with-lastmod` returns `{url, lastmod}` objects (issue #3).
#[tokio::test]
async fn map_with_lastmod() {
    let site = spawn_server(lastmod_site_router()).await;
    let seed = format!("http://127.0.0.1:{}/", site.port());
    let o = run(&["--browser", "never", "map", &seed, "--sitemap", "only"]).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(
        v["links"].as_array().unwrap().iter().all(Value::is_string),
        "{v}"
    );

    let o = run(&[
        "--browser",
        "never",
        "map",
        &seed,
        "--sitemap",
        "only",
        "--with-lastmod",
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    let links = v["links"].as_array().unwrap();
    assert_eq!(links.len(), 3, "{v}");
    let a = links
        .iter()
        .find(|l| l["url"].as_str().unwrap().ends_with("/a"))
        .unwrap();
    assert_eq!(a["lastmod"], "2026-01-01T10:00:00+00:00");
    let b = links
        .iter()
        .find(|l| l["url"].as_str().unwrap().ends_with("/b"))
        .unwrap();
    assert!(b["lastmod"].is_null(), "{b}");
}

/// `crawl --ndjson` prints each event as one JSON line while the crawl runs,
/// then a summary line (issue #2).
#[tokio::test]
async fn crawl_ndjson_streams_events() {
    use axum::http::{Uri, header};
    use axum::response::{IntoResponse, Response};
    use tokio::io::{AsyncBufReadExt, BufReader};

    async fn handler(uri: Uri) -> Response {
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /blocked\n".into_response(),
            "/slow" => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "late".into_response()
            }
            p => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html(
                    &format!("Page {p}"),
                    if p == "/" {
                        &["/blocked", "/slow"]
                    } else {
                        &[]
                    },
                ),
            )
                .into_response(),
        }
    }
    let site = spawn_server(axum::Router::new().fallback(handler)).await;
    let seed = format!("http://127.0.0.1:{}/", site.port());
    let mut child = Command::new(BIN)
        .args([
            "--browser",
            "never",
            "crawl",
            &seed,
            "--sitemap",
            "skip",
            "-c",
            "1",
            "--timeout",
            "2000",
            "--ndjson",
        ])
        .env_remove("LOCALCRAWL_BROWSER")
        .env_remove("LOCALCRAWL_USER_AGENT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    // The seed's line arrives while /slow is still being fetched.
    let first = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .expect("a line before the crawl ends")
        .unwrap()
        .unwrap();
    assert!(child.try_wait().unwrap().is_none(), "crawl already over");
    let first: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first["type"], "page");
    assert_eq!(first["metadata"]["statusCode"], 200);
    assert_eq!(first["metadata"]["title"], "Page /");
    assert!(first["markdown"].is_string());

    let mut rest = Vec::new();
    while let Some(l) = lines.next_line().await.unwrap() {
        rest.push(serde_json::from_str::<Value>(&l).unwrap_or_else(|e| panic!("{e}: {l}")));
    }
    assert_eq!(child.wait().await.unwrap().code(), Some(0));
    let types: Vec<&str> = rest.iter().map(|v| v["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["robotsBlocked", "error", "summary"], "{rest:?}");
    assert!(rest[0]["url"].as_str().unwrap().ends_with("/blocked"));
    assert!(rest[1]["url"].as_str().unwrap().ends_with("/slow"));
    assert!(rest[1]["code"].is_string() && rest[1]["error"].is_string());
    let summary = &rest[2];
    assert_eq!(summary["success"], true);
    assert_eq!(summary["status"], "completed");
    assert_eq!(summary["total"], 1);
    assert!(
        summary.get("data").is_none() && summary.get("errors").is_none(),
        "{summary}"
    );

    // --ndjson and --out don't mix.
    let o = run(&["crawl", &seed, "--ndjson", "-o", "/tmp/x"]).await;
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(o.stderr.contains("cannot be used with"), "{}", o.stderr);
}

/// When the `--ndjson` reader goes away, the crawl stops instead of fetching
/// pages nobody will read.
#[tokio::test]
async fn crawl_ndjson_stops_when_the_reader_leaves() {
    use axum::extract::State;
    use axum::http::{Uri, header};
    use axum::response::{IntoResponse, Response};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, BufReader};

    async fn handler(State(hits): State<Arc<AtomicUsize>>, uri: Uri) -> Response {
        if uri.path() == "/robots.txt" {
            return "User-agent: *\nAllow: /\n".into_response();
        }
        hits.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let links: Vec<String> = (0..30).map(|i| format!("/p/{i}")).collect();
        let links: Vec<&str> = links.iter().map(String::as_str).collect();
        (
            [(header::CONTENT_TYPE, "text/html")],
            common::page_html("Page", if uri.path() == "/" { &links } else { &[] }),
        )
            .into_response()
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let site = spawn_server(
        axum::Router::new()
            .fallback(handler)
            .with_state(hits.clone()),
    )
    .await;
    let seed = format!("http://127.0.0.1:{}/", site.port());
    let mut child = Command::new(BIN)
        .args([
            "--browser",
            "never",
            "crawl",
            &seed,
            "--sitemap",
            "skip",
            "-c",
            "1",
            "--ndjson",
        ])
        .env_remove("LOCALCRAWL_BROWSER")
        .env_remove("LOCALCRAWL_USER_AGENT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    lines.next_line().await.unwrap().expect("first line");
    drop(lines);

    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("crawl stops once stdout is closed")
        .unwrap();
    assert_eq!(out.status.code(), Some(141));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(hits.load(Ordering::SeqCst) < 31, "fetched every page");
}

/// `--exclude-tags` and `--plain-links` on scrape and crawl (issue #8).
#[tokio::test]
async fn exclude_tags_and_plain_links() {
    use axum::http::{Uri, header};
    use axum::response::{IntoResponse, Response};

    async fn handler(uri: Uri) -> Response {
        let body = match uri.path() {
            "/robots.txt" => return "User-agent: *\nAllow: /\n".into_response(),
            "/" => {
                r#"<html><head><title>Home</title></head><body><main><h1>Home</h1><p><img alt="icon" src="/icon.svg"><a href="/terms">read (full) terms</a> and more text here.</p><div class="ads">Buy now</div></main></body></html>"#
            }
            _ => {
                "<html><head><title>Terms</title></head><body><main><h1>Terms</h1><p>The terms.</p></main></body></html>"
            }
        };
        ([(header::CONTENT_TYPE, "text/html")], body).into_response()
    }
    let site = spawn_server(axum::Router::new().fallback(handler)).await;
    let seed = format!("http://127.0.0.1:{}/", site.port());

    let o = run(&[
        "--browser",
        "never",
        "scrape",
        &seed,
        "--markdown",
        "--exclude-tags",
        "img",
        "--exclude-tags",
        ".ads",
        "--plain-links",
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(
        o.stdout.contains("read (full) terms and more text here."),
        "{}",
        o.stdout
    );
    assert!(!o.stdout.contains("]("), "{}", o.stdout);
    assert!(!o.stdout.contains("Buy now"), "{}", o.stdout);

    // Crawl still follows the links it no longer prints.
    let dir = TempDir::new("cli-plain");
    let out_s = dir.path().to_string_lossy().to_string();
    let o = run(&[
        "--browser",
        "never",
        "crawl",
        &seed,
        "--sitemap",
        "skip",
        "--plain-links",
        "--exclude-tags",
        "img",
        "-o",
        &out_s,
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(o.stdout.lines().count(), 2, "{}", o.stdout);
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let body = text.splitn(3, "---").nth(2).unwrap();
        assert!(!body.contains("](") && !body.contains("icon.svg"), "{text}");
    }
}

/// A Windows Chrome path on Linux (WSL) fails at once with a clear message
/// instead of launching chrome.exe and timing out (issue #9).
#[cfg(not(windows))]
#[tokio::test]
async fn windows_chrome_path_fails_fast_off_windows() {
    let site = spawn_server(site_router()).await;
    let url = format!("http://127.0.0.1:{}/docs/", site.port());
    // A path that does not exist: if the check ever regressed, discovery
    // would skip it, and no real Windows Chrome could be launched (on WSL,
    // that opens a dialog on the Windows desktop and leaves chrome.exe
    // running).
    let exe = [(
        "LOCALCRAWL_CHROME_PATH",
        "/nonexistent/localcrawl-test/Chrome/Application/chrome.exe",
    )];
    let start = std::time::Instant::now();
    let o = run_env(&["--browser", "always", "scrape", &url], &exe).await;
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(o.stderr.contains("Windows program"), "{}", o.stderr);
    assert!(start.elapsed() < Duration::from_secs(5));

    // With rendering off, the setting is unused and does no harm.
    let o = run_env(&["--browser", "never", "scrape", &url], &exe).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
}

/// `--max-redirects 0` returns the redirect itself, with its Location, after
/// one request (issue #11).
#[tokio::test]
async fn max_redirects_zero_returns_the_redirect() {
    use axum::extract::State;
    use axum::http::{StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;
    async fn handler(State(log): State<Log>, uri: Uri) -> Response {
        log.lock().unwrap().push(uri.path().to_string());
        match uri.path() {
            // A bare redirect: no body, no Content-Type.
            "/a/" => (
                StatusCode::MOVED_PERMANENTLY,
                [(header::LOCATION, "/files/report.docx")],
            )
                .into_response(),
            _ => ([(header::CONTENT_TYPE, "text/plain")], "target").into_response(),
        }
    }
    let log = Log::default();
    let site = spawn_server(
        axum::Router::new()
            .fallback(handler)
            .with_state(log.clone()),
    )
    .await;
    let start = format!("http://127.0.0.1:{}/a/", site.port());
    // Default (auto) browser mode: a redirect page must not be re-rendered.
    let o = run(&["scrape", &start, "--max-redirects", "0"]).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["data"]["metadata"]["statusCode"], 301, "{v}");
    assert_eq!(
        v["data"]["metadata"]["location"],
        format!("http://127.0.0.1:{}/files/report.docx", site.port())
    );
    assert_eq!(*log.lock().unwrap(), ["/a/"]);

    let o = run(&["--browser", "never", "scrape", &start]).await;
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["data"]["metadata"]["statusCode"], 200, "{v}");
    assert!(v["data"]["metadata"].get("location").is_none(), "{v}");
}

/// `scrape --respect-robots` and `map --respect-robots` request nothing
/// robots.txt disallows and report it (issue #6).
#[tokio::test]
async fn respect_robots_on_scrape_and_map() {
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;
    async fn handler(State(log): State<Log>, headers: HeaderMap, uri: Uri) -> Response {
        log.lock().unwrap().push(uri.path().to_string());
        let host = headers
            .get(header::HOST)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let html = |body: String| ([(header::CONTENT_TYPE, "text/html")], body).into_response();
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /*.pdf$\nDisallow: /private/\n".into_response(),
            "/sitemap.xml" => format!(
                "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\"><url><loc>http://{host}/ok</loc></url><url><loc>http://{host}/doc.pdf</loc></url><url><loc>http://{host}/private/x</loc></url></urlset>"
            )
            .into_response(),
            "/a/" => (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/doc.pdf")]).into_response(),
            "/doc.pdf" => ([(header::CONTENT_TYPE, "application/pdf")], "%PDF-1.4").into_response(),
            "/" => html(common::page_html("Home", &["/ok", "/doc.pdf", "/private/y", "/a/"])),
            p => html(common::page_html(&format!("Page {p}"), &[])),
        }
    }
    let log = Log::default();
    let site = spawn_server(
        axum::Router::new()
            .fallback(handler)
            .with_state(log.clone()),
    )
    .await;
    let base = format!("http://127.0.0.1:{}", site.port());
    let take = |log: &Log| std::mem::take(&mut *log.lock().unwrap());

    // scrape: a disallowed URL is not requested, whatever the browser mode.
    for mode in ["never", "always"] {
        let o = run(&[
            "--browser",
            mode,
            "scrape",
            "--respect-robots",
            &format!("{base}/doc.pdf"),
        ])
        .await;
        assert_eq!(o.code, 1, "{}", o.stderr);
        let v: Value = serde_json::from_str(&o.stdout).unwrap();
        assert_eq!(v["code"], "ROBOTS_BLOCKED", "{mode}: {v}");
        assert_eq!(take(&log), ["/robots.txt"]);
    }
    // ... nor is a disallowed redirect target.
    let o = run(&[
        "--browser",
        "never",
        "scrape",
        "--respect-robots",
        &format!("{base}/a/"),
    ])
    .await;
    assert_eq!(o.code, 1, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["code"], "ROBOTS_BLOCKED");
    assert!(v["error"].as_str().unwrap().ends_with("/doc.pdf"), "{v}");
    assert_eq!(take(&log), ["/robots.txt", "/a/"]);
    let o = run(&[
        "--browser",
        "never",
        "scrape",
        "--respect-robots",
        &format!("{base}/ok"),
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    take(&log);
    // Without the flag, robots.txt is not consulted. (The fixture PDF is
    // not a real one, so the scrape itself fails after the request.)
    let o = run(&["--browser", "never", "scrape", &format!("{base}/doc.pdf")]).await;
    assert!(!o.stdout.contains("ROBOTS_BLOCKED"), "{}", o.stdout);
    assert_eq!(take(&log), ["/doc.pdf"]);

    // map: disallowed URLs move from links to robotsBlocked.
    let o = run(&[
        "--browser",
        "never",
        "map",
        "--respect-robots",
        &format!("{base}/"),
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    let list = |key: &str| -> Vec<String> {
        let mut l: Vec<String> = v[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u.as_str().unwrap().replace(&base, ""))
            .collect();
        l.sort();
        l
    };
    assert_eq!(list("links"), ["/", "/a", "/ok"], "{v}");
    assert_eq!(
        list("robotsBlocked"),
        ["/doc.pdf", "/private/x", "/private/y"],
        "{v}"
    );
    // A disallowed start page is not fetched either.
    take(&log);
    let o = run(&[
        "--browser",
        "never",
        "map",
        "--respect-robots",
        &format!("{base}/private/"),
    ])
    .await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(
        v["robotsBlocked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str().unwrap().ends_with("/private")),
        "{v}"
    );
    assert!(!take(&log).iter().any(|p| p.starts_with("/private/")));
    // Without the flag, map output is unchanged.
    let o = run(&["--browser", "never", "map", &format!("{base}/")]).await;
    let v: Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(v.get("robotsBlocked").is_none(), "{v}");
    assert!(
        v["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str().unwrap().ends_with("/doc.pdf"))
    );
}
