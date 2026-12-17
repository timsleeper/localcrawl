//! Native MCP server tests over an in-memory duplex transport.

mod common;

use common::{site_router, spawn_server, test_engine};
use localcrawl::jobs::JobStore;
use localcrawl::mcp::{McpServer, run};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

struct Client {
    to_server: DuplexStream,
    from_server: Lines<BufReader<DuplexStream>>,
    next_id: u64,
}

impl Client {
    fn start() -> Client {
        let (client_w, server_r) = tokio::io::duplex(1 << 20);
        let (server_w, client_r) = tokio::io::duplex(1 << 20);
        let server = McpServer::new(test_engine(), JobStore::new(Duration::from_secs(3600)));
        tokio::spawn(run(server, BufReader::new(server_r), server_w));
        Client {
            to_server: client_w,
            from_server: BufReader::new(client_r).lines(),
            next_id: 1,
        }
    }

    async fn send_raw(&mut self, line: &str) {
        self.to_server.write_all(line.as_bytes()).await.unwrap();
        self.to_server.write_all(b"\n").await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(30), self.from_server.next_line())
            .await
            .expect("response timeout")
            .unwrap()
            .expect("server closed");
        serde_json::from_str(&line).expect("stdout must carry JSON only")
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_raw(&msg.to_string()).await;
        let resp = self.recv().await;
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], id);
        resp
    }

    /// Calls a tool; returns (isError, text).
    async fn call(&mut self, name: &str, args: Value) -> (bool, String) {
        let resp = self
            .request("tools/call", json!({ "name": name, "arguments": args }))
            .await;
        let result = &resp["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_string();
        assert_eq!(result["content"][0]["type"], "text");
        (result["isError"].as_bool().unwrap(), text)
    }

    async fn call_json(&mut self, name: &str, args: Value) -> Value {
        let (is_error, text) = self.call(name, args).await;
        assert!(!is_error, "{name}: {text}");
        serde_json::from_str(&text).unwrap()
    }
}

#[tokio::test]
async fn lifecycle_and_tool_listing() {
    let mut c = Client::start();
    let init = c
        .request(
            "initialize",
            json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "localcrawl");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    // Notifications get no response: the next line answers the ping.
    c.send_raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .await;
    let ping = c.request("ping", json!({})).await;
    assert_eq!(ping["result"], json!({}));

    let list = c.request("tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "localcrawl_scrape",
            "localcrawl_map",
            "localcrawl_crawl",
            "localcrawl_check_crawl_status",
            "localcrawl_cancel_crawl",
            "localcrawl_batch_scrape",
            "localcrawl_check_batch_status"
        ]
    );
    for t in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(t["inputSchema"]["type"], "object");
        assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
    }

    let newer = c
        .request("initialize", json!({ "protocolVersion": "2099-01-01" }))
        .await;
    assert_eq!(newer["result"]["protocolVersion"], "2025-06-18");
}

#[tokio::test]
async fn protocol_errors() {
    let mut c = Client::start();
    c.send_raw("{not json").await;
    let r = c.recv().await;
    assert_eq!(r["error"]["code"], -32700);
    assert_eq!(r["id"], Value::Null);
    let r = c.request("bogus/method", json!({})).await;
    assert_eq!(r["error"]["code"], -32601);
    let r = c
        .request("tools/call", json!({ "name": "nope", "arguments": {} }))
        .await;
    assert_eq!(r["error"]["code"], -32602);
    c.send_raw("[]").await;
    assert_eq!(c.recv().await["error"]["code"], -32600);
}

#[tokio::test]
async fn scrape_and_map_tools() {
    let site = spawn_server(site_router()).await;
    let mut c = Client::start();
    let url = format!("http://127.0.0.1:{}/docs/a", site.port());
    let doc = c
        .call_json(
            "localcrawl_scrape",
            json!({ "url": url, "formats": ["markdown", "links"] }),
        )
        .await;
    assert!(doc["markdown"].as_str().unwrap().starts_with("# Page A"));
    assert_eq!(doc["metadata"]["title"], "Page A");
    assert_eq!(doc["metadata"]["engine"], "local-fetch");
    assert!(doc["links"].as_array().is_some());

    let (is_error, text) = c.call("localcrawl_scrape", json!({})).await;
    assert!(is_error);
    assert!(text.starts_with("BAD_REQUEST"), "{text}");
    let (is_error, text) = c
        .call(
            "localcrawl_scrape",
            json!({ "url": format!("http://127.0.0.1:{}/docs/binary", site.port()) }),
        )
        .await;
    assert!(is_error);
    assert!(text.starts_with("UNSUPPORTED_CONTENT_TYPE"), "{text}");
    let (is_error, text) = c
        .call("localcrawl_scrape", json!({ "url": "file:///etc/passwd" }))
        .await;
    assert!(is_error);
    assert!(text.starts_with("BLOCKED_TARGET"), "{text}");

    let mapped = c
        .call_json(
            "localcrawl_map",
            json!({ "url": format!("http://127.0.0.1:{}/docs/", site.port()), "search": "deep" }),
        )
        .await;
    assert_eq!(mapped["links"], json!([]));
    let mapped = c
        .call_json(
            "localcrawl_map",
            json!({ "url": format!("http://127.0.0.1:{}/docs/", site.port()), "sitemap": "only" }),
        )
        .await;
    assert_eq!(mapped["links"].as_array().unwrap().len(), 2);
}

async fn poll(c: &mut Client, tool: &str, id: &str) -> Value {
    for _ in 0..200 {
        let v = c.call_json(tool, json!({ "id": id })).await;
        if v["status"] != "scraping" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job did not finish");
}

#[tokio::test]
async fn crawl_and_batch_jobs() {
    let site = spawn_server(site_router()).await;
    let mut c = Client::start();
    let started = c
        .call_json(
            "localcrawl_crawl",
            json!({ "url": format!("http://127.0.0.1:{}/docs/", site.port()), "limit": 3, "sitemap": "skip" }),
        )
        .await;
    assert_eq!(started["status"], "scraping");
    let id = started["id"].as_str().unwrap().to_string();
    let done = poll(&mut c, "localcrawl_check_crawl_status", &id).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["completed"], 3);
    let cancelled = c
        .call_json("localcrawl_cancel_crawl", json!({ "id": id }))
        .await;
    assert_eq!(cancelled["status"], "completed");

    // A slow crawl can be cancelled.
    let slow = c
        .call_json(
            "localcrawl_crawl",
            json!({ "url": format!("http://127.0.0.1:{}/slow/", site.port()), "ignoreRobotsTxt": true, "sitemap": "skip" }),
        )
        .await;
    let slow_id = slow["id"].as_str().unwrap().to_string();
    let cancelled = c
        .call_json("localcrawl_cancel_crawl", json!({ "id": slow_id }))
        .await;
    assert_eq!(cancelled, json!({ "status": "cancelled" }));

    let batch = c
        .call_json(
            "localcrawl_batch_scrape",
            json!({ "urls": [
                format!("http://127.0.0.1:{}/docs/a", site.port()),
                format!("http://127.0.0.1:{}/docs/b", site.port())
            ], "formats": ["markdown"] }),
        )
        .await;
    let batch_id = batch["id"].as_str().unwrap().to_string();
    let done = poll(&mut c, "localcrawl_check_batch_status", &batch_id).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["completed"], 2);

    // Kinds are separate and unknown ids are tool errors.
    let (is_error, text) = c
        .call("localcrawl_check_crawl_status", json!({ "id": batch_id }))
        .await;
    assert!(is_error && text.starts_with("JOB_NOT_FOUND"));
    let (is_error, _) = c
        .call("localcrawl_check_batch_status", json!({ "id": "missing" }))
        .await;
    assert!(is_error);
    let (is_error, text) = c
        .call("localcrawl_batch_scrape", json!({ "urls": [] }))
        .await;
    assert!(is_error && text.starts_with("BAD_REQUEST"));
}
