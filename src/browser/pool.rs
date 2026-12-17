//! Lazily launched, sandboxed headless browser with a tab-concurrency pool.

use super::cdp::{CdpClient, CdpEvent};
use super::discover::find_browser;
use super::socks::SocksProxy;
use crate::brand;
use crate::error::{Error, ErrorCode, Result};
use crate::policy::{GuardError, NetworkPolicy, resolve_guarded, system_resolver};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use url::Url;

/// Default number of concurrently open tabs.
pub const DEFAULT_MAX_TABS: usize = 6;
const VIEWPORT_WIDTH: u32 = 1366;
const VIEWPORT_HEIGHT: u32 = 900;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
const SETTLE_BUDGET: Duration = Duration::from_secs(10);
const SECOND_SETTLE_BUDGET: Duration = Duration::from_millis(2_500);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_WAIT_FOR: Duration = Duration::from_secs(30);
const MAX_SCREENSHOT_HEIGHT: f64 = 16_384.0;
/// How long to wait for the main document's response event after navigation.
const RESPONSE_OBSERVE_WAIT: Duration = Duration::from_millis(1_000);

pub const NO_BROWSER_MESSAGE: &str = "No Chrome/Chromium-family browser was found. Install Google Chrome, Chromium, Microsoft Edge or Brave, or set LOCALCRAWL_CHROME_PATH to the browser executable.";

const SANDBOX_HINT: &str = "Chrome could not start its OS sandbox (\"No usable sandbox\"). The sandbox stays enabled by design. In Docker, run the container with a seccomp profile that permits the clone, setns and unshare syscalls (for example Chrome's published seccomp profile); do not use --no-sandbox or seccomp=unconfined.";

/// Installed before any page script: counts short-lived fetch/XHR requests
/// and records the time of the latest DOM mutation.
const INSTRUMENT_JS: &str = r#"(() => {
  if (window.__lcState) return;
  const st = { inflight: new Map(), seq: 0, lastMutation: Date.now() };
  Object.defineProperty(window, '__lcState', { value: st, enumerable: false });
  const begin = () => { const id = ++st.seq; st.inflight.set(id, Date.now()); return id; };
  const end = (id) => { st.inflight.delete(id); };
  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = function (...args) {
      const id = begin();
      try {
        const p = origFetch.apply(this, args);
        Promise.resolve(p).then(() => end(id), () => end(id));
        return p;
      } catch (e) { end(id); throw e; }
    };
  }
  const origSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.send = function (...args) {
    const id = begin();
    try { this.addEventListener('loadend', () => end(id)); } catch (e) {}
    try { return origSend.apply(this, args); } catch (e) { end(id); throw e; }
  };
  try {
    new MutationObserver(() => { st.lastMutation = Date.now(); })
      .observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  } catch (e) {}
})();"#;

const POLL_JS: &str = r#"(() => {
  const st = window.__lcState; const now = Date.now(); let inflight = 0;
  if (st) { for (const t of st.inflight.values()) { if (now - t < 1500) inflight++; } }
  const b = document.body;
  return { ready: document.readyState, inflight,
    sinceMutation: st ? now - st.lastMutation : 100000,
    textLen: b ? (b.innerText || '').length : 0 };
})()"#;

const SCROLL_JS: &str = r#"(async () => {
  const de = document.documentElement; const vh = window.innerHeight || 900;
  if (!de || de.scrollHeight <= vh * 2) return false;
  for (let i = 0; i < 8; i++) {
    window.scrollBy(0, vh);
    await new Promise(r => setTimeout(r, 80));
    if (window.scrollY + vh >= de.scrollHeight) break;
  }
  window.scrollTo(0, 0);
  return true;
})()"#;

/// Serializes the DOM with open shadow roots inlined, or returns null when
/// the page has no shadow roots.
const SHADOW_JS: &str = r#"(() => {
  let has = false;
  for (const el of document.querySelectorAll('*')) { if (el.shadowRoot) { has = true; break; } }
  if (!has) return null;
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'svg']);
  const VOID = new Set(['area','base','br','col','embed','hr','img','input','link','meta','source','track','wbr']);
  const esc = s => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const escA = s => s.replace(/&/g, '&amp;').replace(/"/g, '&quot;');
  const out = [];
  const stack = [[document.documentElement, false]];
  while (stack.length) {
    const [node, closing] = stack.pop();
    if (closing) { out.push('</' + node + '>'); continue; }
    if (node.nodeType === 3) { out.push(esc(node.data)); continue; }
    if (node.nodeType !== 1) continue;
    const tag = node.tagName.toLowerCase();
    if (SKIP.has(tag)) continue;
    let open = '<' + tag;
    for (const a of node.attributes) open += ' ' + a.name + '="' + escA(a.value) + '"';
    out.push(open + '>');
    if (VOID.has(tag)) continue;
    stack.push([tag, true]);
    let kids;
    if (tag === 'slot' && node.assignedNodes) {
      const assigned = node.assignedNodes({ flatten: true });
      kids = assigned.length ? assigned : Array.from(node.childNodes);
    } else if (node.shadowRoot) {
      kids = Array.from(node.shadowRoot.childNodes);
    } else {
      kids = Array.from(node.childNodes);
    }
    for (let i = kids.length - 1; i >= 0; i--) stack.push([kids[i], false]);
  }
  return '<!DOCTYPE html>' + out.join('');
})()"#;

const CONTENT_JS: &str = r#"(() => document.documentElement ? '<!DOCTYPE html>' + document.documentElement.outerHTML : '')()"#;

/// Browser pool configuration.
#[derive(Debug, Clone)]
pub struct BrowserConfig {
    pub policy: NetworkPolicy,
    pub user_agent: String,
    /// Explicit executable (e.g. from `LOCALCRAWL_CHROME_PATH`).
    pub chrome_path: Option<PathBuf>,
    /// Scroll tall pages to trigger lazy loading (`LOCALCRAWL_SCROLL`).
    pub scroll: bool,
    /// Print settlement & timing traces to stderr (`LOCALCRAWL_TRACE`).
    pub trace: bool,
    pub max_tabs: usize,
    /// Search standard install paths and `PATH` (when false, only
    /// `chrome_path` is used).
    pub discover: bool,
}

impl BrowserConfig {
    pub fn new(policy: NetworkPolicy, user_agent: &str) -> Self {
        BrowserConfig {
            policy,
            user_agent: user_agent.to_string(),
            chrome_path: None,
            scroll: false,
            trace: false,
            max_tabs: DEFAULT_MAX_TABS,
            discover: true,
        }
    }
}

/// One render request.
#[derive(Debug, Clone)]
pub struct RenderRequest {
    pub url: Url,
    pub timeout: Duration,
    pub wait_for: Duration,
    pub headers: Vec<(String, String)>,
    pub screenshot: bool,
}

/// Output of a browser render.
#[derive(Debug, Clone, Default)]
pub struct RenderedPage {
    pub html: String,
    pub final_url: Option<Url>,
    pub status: Option<u16>,
    /// MIME essence of the main document response, when observed.
    pub mime: Option<String>,
    pub content_type: Option<String>,
    /// `data:image/png;base64,...`
    pub screenshot: Option<String>,
    /// Script, XHR and fetch requests that failed to load (not counting
    /// requests the page itself cancelled).
    pub failed_resources: usize,
}

impl RenderedPage {
    /// Whether the main document was something other than HTML (e.g. a PDF).
    pub fn is_non_html(&self) -> bool {
        self.mime
            .as_deref()
            .is_some_and(|m| m != "text/html" && m != "application/xhtml+xml")
    }
}

struct Instance {
    cdp: CdpClient,
    child: Mutex<Option<Child>>,
    proxy: SocksProxy,
    profile_dir: PathBuf,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn remove_profile(dir: &Path) {
    for _ in 0..10 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

impl Instance {
    async fn close(&self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.cdp.call(None, "Browser.close", json!({})),
        )
        .await;
        let child = lock(&self.child).take();
        if let Some(mut c) = child
            && tokio::time::timeout(Duration::from_secs(3), c.wait())
                .await
                .is_err()
        {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        self.proxy.stop();
        let dir = self.profile_dir.clone();
        let _ = tokio::task::spawn_blocking(move || remove_profile(&dir)).await;
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(mut c) = lock(&self.child).take() {
            let _ = c.start_kill();
        }
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

/// The lazily launched browser shared by all renders of a process.
///
/// Every render runs in its own spawned task that owns the tab. When the
/// caller is cancelled (aborted job, disconnected client, timeout) the task
/// is told to stop and still closes its tab. After [`BrowserPool::shutdown`]
/// no render can launch the browser again.
pub struct BrowserPool {
    inner: Arc<PoolInner>,
}

struct PoolInner {
    config: BrowserConfig,
    executable: OnceLock<Option<PathBuf>>,
    instance: tokio::sync::Mutex<Option<Arc<Instance>>>,
    tabs: Arc<Semaphore>,
    closed: AtomicBool,
}

impl BrowserPool {
    pub fn new(config: BrowserConfig) -> Self {
        let tabs = Arc::new(Semaphore::new(config.max_tabs.max(1)));
        BrowserPool {
            inner: Arc::new(PoolInner {
                config,
                executable: OnceLock::new(),
                instance: tokio::sync::Mutex::new(None),
                tabs,
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// The discovered browser executable (cached).
    pub fn executable(&self) -> Option<&Path> {
        self.inner.executable()
    }

    pub fn is_available(&self) -> bool {
        self.executable().is_some()
    }

    /// Renders a page. Errors: `NO_BROWSER`, `BLOCKED_TARGET`,
    /// `SCRAPE_TIMEOUT`, `RENDER_FAILED`.
    pub async fn render(&self, req: &RenderRequest) -> Result<RenderedPage> {
        let inner = self.inner.clone();
        let req = req.clone();
        let deadline = Instant::now() + req.timeout;
        // Dropped together with this future: the task then stops waiting or
        // rendering, closes its tab and exits.
        let (_cancel_on_drop, cancelled) = oneshot::channel::<()>();
        let task = tokio::spawn(async move { inner.render(&req, deadline, cancelled).await });
        match tokio::time::timeout_at(deadline + Duration::from_millis(500), task).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => Err(Error::render(format!("browser render task failed: {e}"))),
            Err(_) => Err(Error::timeout("timed out waiting for the browser")),
        }
    }

    /// Closes the browser (3 s grace period) and deletes its profile.
    /// Pending and later renders fail; the browser is never relaunched.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.tabs.close();
        let inst = self.inner.instance.lock().await.take();
        if let Some(inst) = inst {
            inst.close().await;
        }
    }

    /// Test hook: number of open page targets, if the browser is running.
    #[doc(hidden)]
    pub async fn open_page_count(&self) -> Option<usize> {
        let inst = self.inner.instance.lock().await.clone()?;
        let targets = inst
            .cdp
            .call(None, "Target.getTargets", json!({}))
            .await
            .ok()?;
        let infos = targets.get("targetInfos")?.as_array()?;
        Some(
            infos
                .iter()
                .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
                .count(),
        )
    }

    /// Test hook: whether a browser process is currently held by the pool.
    #[doc(hidden)]
    pub async fn is_running(&self) -> bool {
        self.inner.instance.lock().await.is_some()
    }
}

impl PoolInner {
    fn executable(&self) -> Option<&Path> {
        self.executable
            .get_or_init(|| {
                if self.config.discover {
                    find_browser(self.config.chrome_path.as_deref())
                } else {
                    self.config.chrome_path.clone().filter(|p| p.is_file())
                }
            })
            .as_deref()
    }

    fn trace(&self, msg: &str) {
        if self.config.trace {
            eprintln!("[localcrawl] browser: {msg}");
        }
    }

    async fn instance(&self, exe: &Path) -> Result<Arc<Instance>> {
        let mut guard = self.instance.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::render("browser pool is shut down"));
        }
        if let Some(inst) = guard.as_ref() {
            if inst.cdp.is_alive() {
                return Ok(inst.clone());
            }
            let dead = guard.take();
            if let Some(d) = dead {
                d.close().await;
            }
        }
        let started = Instant::now();
        let inst = Arc::new(launch(&self.config, exe).await?);
        self.trace(&format!(
            "launched {} in {} ms",
            exe.display(),
            started.elapsed().as_millis()
        ));
        *guard = Some(inst.clone());
        Ok(inst)
    }

    async fn render(
        &self,
        req: &RenderRequest,
        deadline: Instant,
        mut cancelled: oneshot::Receiver<()>,
    ) -> Result<RenderedPage> {
        let exe = self
            .executable()
            .ok_or_else(|| Error::no_browser(NO_BROWSER_MESSAGE))?
            .to_path_buf();
        self.config.policy.check_url(&req.url)?;
        let cancel_error = || Error::render("browser render was cancelled");
        let _permit = tokio::select! {
            p = tokio::time::timeout_at(deadline, self.tabs.clone().acquire_owned()) => p
                .map_err(|_| Error::timeout("timed out waiting for a free browser tab"))?
                .map_err(|_| Error::render("browser pool is shut down"))?,
            _ = &mut cancelled => return Err(cancel_error()),
        };
        // Launch is bounded by its own timeout and is not cut short, so a
        // half-started browser is never abandoned.
        let inst = self.instance(&exe).await?;
        if matches!(
            cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ) {
            return Err(cancel_error());
        }
        if Instant::now() >= deadline {
            return Err(Error::timeout("timed out launching the browser"));
        }
        let started = Instant::now();
        let tab = tokio::time::timeout_at(deadline, Tab::open(&inst))
            .await
            .map_err(|_| Error::timeout("timed out opening a browser tab"))??;
        let result = tokio::select! {
            r = tokio::time::timeout_at(deadline, tab.run(&inst.cdp, &self.config, req, deadline)) => Some(r),
            _ = &mut cancelled => None,
        };
        tab.close(&inst).await;
        let Some(result) = result else {
            return Err(cancel_error());
        };
        self.trace(&format!(
            "rendered {} in {} ms",
            req.url,
            started.elapsed().as_millis()
        ));
        match result {
            Ok(r) => r,
            Err(_) => Err(Error::timeout(format!(
                "browser render exceeded the {} ms timeout",
                req.timeout.as_millis()
            ))),
        }
    }
}

async fn launch(cfg: &BrowserConfig, exe: &Path) -> Result<Instance> {
    let profile_dir = std::env::temp_dir().join(format!(
        "{}-{}-{}",
        brand::CHROME_PROFILE_PREFIX,
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&profile_dir)
        .map_err(|e| Error::render(format!("cannot create browser profile directory: {e}")))?;
    let proxy = SocksProxy::start(cfg.policy, system_resolver(), cfg.trace)
        .await
        .map_err(|e| Error::render(format!("cannot start SOCKS5 guard proxy: {e}")))?;
    let args: Vec<String> = vec![
        "--headless=new".into(),
        "--remote-debugging-port=0".into(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={VIEWPORT_WIDTH},{VIEWPORT_HEIGHT}"),
        "--disable-gpu".into(),
        "--mute-audio".into(),
        "--hide-scrollbars".into(),
        "--no-default-browser-check".into(),
        "--no-first-run".into(),
        "--disable-notifications".into(),
        "--disable-save-password-bubble".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--disable-sync".into(),
        "--disable-default-apps".into(),
        "--disable-extensions".into(),
        "--disable-breakpad".into(),
        "--disable-domain-reliability".into(),
        format!("--proxy-server=socks5://{}", proxy.addr()),
        "--proxy-bypass-list=<-loopback>".into(),
        "--disable-quic".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1".into(),
        format!("--user-agent={}", cfg.user_agent),
        "about:blank".into(),
    ];
    let mut child = Command::new(exe)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&profile_dir);
            Error::render(format!("failed to launch {}: {e}", exe.display()))
        })?;

    let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<String>();
    if let Some(stderr) = child.stderr.take() {
        let lines = stderr_lines.clone();
        let trace = cfg.trace;
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if trace {
                    eprintln!("[localcrawl] chrome: {line}");
                }
                if let Some(idx) = line.find("ws://") {
                    let _ = ws_tx.send(line[idx..].trim().to_string());
                }
                let mut l = lock(&lines);
                if l.len() < 200 {
                    l.push(line);
                }
            }
        });
    }

    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    let ws_url = loop {
        if let Ok(url) = ws_rx.try_recv() {
            break url;
        }
        if let Some(url) = read_active_port(&profile_dir) {
            break url;
        }
        if let Ok(Some(status)) = child.try_wait() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let log = lock(&stderr_lines).join("\n");
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(launch_error(&format!("browser exited ({status})"), &log));
        }
        if Instant::now() > deadline {
            let _ = child.kill().await;
            let log = lock(&stderr_lines).join("\n");
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(launch_error(
                "timed out waiting for the DevTools endpoint",
                &log,
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    let cdp = match CdpClient::connect(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            let _ = child.kill().await;
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(Error::render(e));
        }
    };
    Ok(Instance {
        cdp,
        child: Mutex::new(Some(child)),
        proxy,
        profile_dir,
    })
}

fn read_active_port(profile: &Path) -> Option<String> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    if path.is_empty() {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

fn launch_error(what: &str, log: &str) -> Error {
    if log.contains("No usable sandbox") {
        return Error::render(SANDBOX_HINT);
    }
    let tail: Vec<&str> = log.lines().rev().take(5).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    if tail.is_empty() {
        Error::render(format!("browser launch failed: {what}"))
    } else {
        Error::render(format!(
            "browser launch failed: {what}: {}",
            tail.join(" | ")
        ))
    }
}

/// Network activity observed through CDP for one tab.
#[derive(Default)]
struct NetState {
    inflight: HashMap<String, Instant>,
    last_event: Option<Instant>,
    events: u64,
    doc_status: Option<u16>,
    doc_mime: Option<String>,
    doc_content_type: Option<String>,
    doc_url: Option<String>,
    failed_resources: usize,
    /// URL of each request still in flight, by request id.
    request_urls: HashMap<String, String>,
    /// The first [`MAX_FAILED_DETAILS`] counted failures, for traces.
    failed: Vec<FailedRequest>,
}

/// How many failed requests [`NetState`] remembers in detail.
const MAX_FAILED_DETAILS: usize = 32;

/// A script or data request that failed to load.
#[derive(Debug, Clone)]
struct FailedRequest {
    kind: String,
    url: String,
    error: String,
    /// `blockedReason` or `corsErrorStatus.corsError`, when Chrome gave one.
    reason: Option<String>,
}

impl FailedRequest {
    fn from_event(params: &Value, url: Option<String>) -> FailedRequest {
        let text = |ptr: &str| {
            params
                .pointer(ptr)
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        FailedRequest {
            kind: text("/type").unwrap_or_default(),
            url: url.unwrap_or_default(),
            error: text("/errorText").unwrap_or_default(),
            reason: text("/blockedReason").or_else(|| text("/corsErrorStatus/corsError")),
        }
    }

    /// One trace line; the URL loses its query and fragment, which can carry
    /// session tokens.
    fn describe(&self) -> String {
        let url = Url::parse(&self.url)
            .map(|mut u| {
                u.set_query(None);
                u.set_fragment(None);
                u.to_string()
            })
            .unwrap_or_else(|_| "(unknown URL)".to_string());
        let reason = self
            .reason
            .as_deref()
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        format!("{} {url}: {}{reason}", self.kind, self.error)
    }
}

impl NetState {
    fn young_inflight(&self, now: Instant) -> usize {
        self.inflight
            .values()
            .filter(|&&t| now.duration_since(t) < Duration::from_millis(1_500))
            .count()
    }
}

fn header_ci<'a>(headers: &'a Value, name: &str) -> Option<&'a str> {
    headers.as_object()?.iter().find_map(|(k, v)| {
        if k.eq_ignore_ascii_case(name) {
            v.as_str()
        } else {
            None
        }
    })
}

/// Whether a `Network.loadingFailed` event lost content the page needed:
/// a script or data request that was not cancelled by the page itself.
fn counts_as_failed_resource(params: &Value) -> bool {
    let kind = params.get("type").and_then(Value::as_str);
    let canceled = params
        .get("canceled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let error = params
        .get("errorText")
        .and_then(Value::as_str)
        .unwrap_or("");
    matches!(kind, Some("Script" | "XHR" | "Fetch")) && !canceled && error != "net::ERR_ABORTED"
}

fn apply_event(state: &mut NetState, main_frame: &str, ev: &CdpEvent) {
    let now = Instant::now();
    let p = &ev.params;
    let request_id = p
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_main_doc = p.get("type").and_then(Value::as_str) == Some("Document")
        && p.get("frameId").and_then(Value::as_str) == Some(main_frame);
    match ev.method.as_str() {
        "Network.requestWillBeSent" => {
            let url = p.pointer("/request/url").and_then(Value::as_str);
            if is_main_doc && let Some(u) = url {
                state.doc_url = Some(u.to_string());
            }
            if let Some(u) = url {
                state.request_urls.insert(request_id.clone(), u.to_string());
            }
            state.inflight.insert(request_id, now);
        }
        "Network.responseReceived" => {
            if is_main_doc {
                let resp = &p["response"];
                state.doc_status = resp.get("status").and_then(Value::as_f64).map(|s| s as u16);
                state.doc_mime = resp
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(|m| m.to_ascii_lowercase());
                state.doc_content_type = header_ci(&resp["headers"], "content-type")
                    .map(str::to_string)
                    .or_else(|| state.doc_mime.clone());
                if let Some(u) = resp.get("url").and_then(Value::as_str) {
                    state.doc_url = Some(u.to_string());
                }
            }
        }
        "Network.loadingFinished" => {
            state.inflight.remove(&request_id);
            state.request_urls.remove(&request_id);
        }
        "Network.loadingFailed" => {
            state.inflight.remove(&request_id);
            let url = state.request_urls.remove(&request_id);
            if counts_as_failed_resource(p) {
                state.failed_resources += 1;
                if state.failed.len() < MAX_FAILED_DETAILS {
                    state.failed.push(FailedRequest::from_event(p, url));
                }
            }
        }
        _ => return,
    }
    state.last_event = Some(now);
    state.events += 1;
}

struct Tab {
    session: String,
    target_id: String,
    context_id: String,
    net: Arc<Mutex<NetState>>,
    watcher: JoinHandle<()>,
}

#[derive(Debug, Default)]
struct PollState {
    ready: String,
    inflight: u64,
    since_mutation: u64,
    text_len: u64,
}

impl Tab {
    async fn open(inst: &Instance) -> Result<Tab> {
        let cdp = &inst.cdp;
        let ctx = cdp
            .call(
                None,
                "Target.createBrowserContext",
                json!({
                    "disposeOnDetach": true,
                    "proxyServer": format!("socks5://{}", inst.proxy.addr()),
                    "proxyBypassList": "<-loopback>",
                }),
            )
            .await
            .map_err(Error::render)?;
        let context_id = ctx["browserContextId"].as_str().unwrap_or("").to_string();
        let target = cdp
            .call(
                None,
                "Target.createTarget",
                json!({ "url": "about:blank", "browserContextId": context_id }),
            )
            .await
            .map_err(Error::render)?;
        let target_id = target["targetId"].as_str().unwrap_or("").to_string();
        let attached = cdp
            .call(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await
            .map_err(Error::render)?;
        let session = attached["sessionId"].as_str().unwrap_or("").to_string();
        if session.is_empty() || target_id.is_empty() {
            return Err(Error::render("browser did not create a page target"));
        }
        let mut events = cdp.subscribe(&session);
        let net = Arc::new(Mutex::new(NetState::default()));
        let watcher = {
            let net = net.clone();
            let main_frame = target_id.clone();
            tokio::spawn(async move {
                while let Some(ev) = events.recv().await {
                    apply_event(&mut lock(&net), &main_frame, &ev);
                }
            })
        };
        Ok(Tab {
            session,
            target_id,
            context_id,
            net,
            watcher,
        })
    }

    async fn close(self, inst: &Instance) {
        let cdp = &inst.cdp;
        let close = async {
            let _ = cdp
                .call(
                    None,
                    "Target.closeTarget",
                    json!({ "targetId": self.target_id }),
                )
                .await;
            if !self.context_id.is_empty() {
                let _ = cdp
                    .call(
                        None,
                        "Target.disposeBrowserContext",
                        json!({ "browserContextId": self.context_id }),
                    )
                    .await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), close).await;
        cdp.unsubscribe(&self.session);
        self.watcher.abort();
    }

    async fn call(&self, cdp: &CdpClient, method: &str, params: Value) -> Result<Value> {
        cdp.call(Some(&self.session), method, params)
            .await
            .map_err(Error::render)
    }

    async fn eval(&self, cdp: &CdpClient, expr: &str, await_promise: bool) -> Result<Value> {
        let r = self
            .call(
                cdp,
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true, "awaitPromise": await_promise }),
            )
            .await?;
        if let Some(ex) = r.get("exceptionDetails") {
            let text = ex
                .pointer("/exception/description")
                .or_else(|| ex.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("script error");
            return Err(Error::render(format!("page script failed: {text}")));
        }
        Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    async fn poll(&self, cdp: &CdpClient) -> Option<PollState> {
        let v = self.eval(cdp, POLL_JS, false).await.ok()?;
        Some(PollState {
            ready: v["ready"].as_str().unwrap_or("").to_string(),
            inflight: v["inflight"].as_u64().unwrap_or(0),
            since_mutation: v["sinceMutation"].as_f64().unwrap_or(0.0) as u64,
            text_len: v["textLen"].as_u64().unwrap_or(0),
        })
    }

    /// Adaptive settlement: all conditions must hold for two consecutive ticks.
    async fn settle(&self, cdp: &CdpClient, budget: Duration, deadline: Instant, trace: bool) {
        let start = Instant::now();
        let end = (start + budget).min(deadline);
        let mut stable = 0;
        let mut prev_len: Option<u64> = None;
        while Instant::now() < end {
            tokio::time::sleep(POLL_INTERVAL).await;
            let Some(s) = self.poll(cdp).await else {
                stable = 0;
                prev_len = None;
                continue;
            };
            let now = Instant::now();
            let (young, quiet) = {
                let net = lock(&self.net);
                let quiet = net
                    .last_event
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(350));
                (net.young_inflight(now), quiet)
            };
            let ok = s.ready == "complete"
                && s.inflight == 0
                && young == 0
                && quiet
                && s.since_mutation >= 300
                && prev_len == Some(s.text_len)
                && (s.text_len >= 50 || start.elapsed() >= Duration::from_secs(3));
            prev_len = Some(s.text_len);
            if ok {
                stable += 1;
                if stable >= 2 {
                    if trace {
                        eprintln!(
                            "[localcrawl] browser: settled in {} ms (text {} chars)",
                            start.elapsed().as_millis(),
                            s.text_len
                        );
                    }
                    return;
                }
            } else {
                stable = 0;
            }
        }
        if trace {
            eprintln!(
                "[localcrawl] browser: settlement budget exhausted after {} ms",
                start.elapsed().as_millis()
            );
        }
    }

    async fn run(
        &self,
        cdp: &CdpClient,
        cfg: &BrowserConfig,
        req: &RenderRequest,
        deadline: Instant,
    ) -> Result<RenderedPage> {
        self.call(cdp, "Page.enable", json!({})).await?;
        self.call(cdp, "Network.enable", json!({})).await?;
        let mut user_agent = cfg.user_agent.clone();
        let mut extra = serde_json::Map::new();
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("user-agent") {
                user_agent = v.clone();
            } else {
                extra.insert(k.clone(), Value::String(v.clone()));
            }
        }
        self.call(
            cdp,
            "Network.setUserAgentOverride",
            json!({ "userAgent": user_agent }),
        )
        .await?;
        if !extra.is_empty() {
            self.call(
                cdp,
                "Network.setExtraHTTPHeaders",
                json!({ "headers": Value::Object(extra) }),
            )
            .await?;
        }
        self.call(
            cdp,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": INSTRUMENT_JS }),
        )
        .await?;

        let nav = self
            .call(cdp, "Page.navigate", json!({ "url": req.url.as_str() }))
            .await?;
        let nav_error = nav
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let snapshot = |net: &NetState| {
            (
                net.doc_status,
                net.doc_mime.clone(),
                net.doc_content_type.clone(),
                net.doc_url.clone(),
            )
        };
        // Network events are applied by a separate watcher task: give it a
        // moment to record the main document's response before deciding
        // whether this is HTML (failed navigations may never get one).
        let observe_until = Instant::now() + RESPONSE_OBSERVE_WAIT;
        while lock(&self.net).doc_status.is_none() && Instant::now() < observe_until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (status, mime, content_type, doc_url) = snapshot(&lock(&self.net));
        let non_html = mime
            .as_deref()
            .is_some_and(|m| m != "text/html" && m != "application/xhtml+xml");
        if non_html {
            // e.g. a PDF: the caller falls back to the plain fetch pipeline.
            return Ok(RenderedPage {
                final_url: doc_url.as_deref().and_then(|u| Url::parse(u).ok()),
                status,
                mime,
                content_type,
                ..RenderedPage::default()
            });
        }
        if let Some(err) = nav_error {
            return Err(navigation_error(cfg.policy, doc_url.as_deref(), &req.url, &err).await);
        }

        self.settle(cdp, SETTLE_BUDGET, deadline, cfg.trace).await;

        if cfg.scroll {
            let marker = "window.__lcState ? window.__lcState.lastMutation : 0";
            let before_mut = self.eval(cdp, marker, false).await.unwrap_or(Value::Null);
            let before_events = lock(&self.net).events;
            let scrolled = self
                .eval(cdp, SCROLL_JS, true)
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if scrolled {
                let after_mut = self.eval(cdp, marker, false).await.unwrap_or(Value::Null);
                let after_events = lock(&self.net).events;
                if after_mut != before_mut || after_events != before_events {
                    self.settle(cdp, SECOND_SETTLE_BUDGET, deadline, cfg.trace)
                        .await;
                }
            }
        }

        if !req.wait_for.is_zero() {
            tokio::time::sleep(req.wait_for.min(MAX_WAIT_FOR)).await;
        }

        // Post-navigation policy check on the final document URL.
        let href = self
            .eval(cdp, "location.href", false)
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        let doc_url = lock(&self.net).doc_url.clone();
        let final_url = match Url::parse(&href) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => u,
            _ => {
                return Err(navigation_error(
                    cfg.policy,
                    doc_url.as_deref(),
                    &req.url,
                    "the page navigated to a non-HTTP document",
                )
                .await);
            }
        };
        cfg.policy.check_url(&final_url)?;

        let html = match self.eval(cdp, SHADOW_JS, false).await? {
            Value::String(s) => s,
            _ => self
                .eval(cdp, CONTENT_JS, false)
                .await?
                .as_str()
                .unwrap_or("")
                .to_string(),
        };

        let screenshot = if req.screenshot {
            Some(self.screenshot(cdp).await?)
        } else {
            None
        };
        let (status, mime, content_type, _) = snapshot(&lock(&self.net));
        let (failed_resources, failed) = {
            let net = lock(&self.net);
            (net.failed_resources, net.failed.clone())
        };
        if cfg.trace {
            for f in &failed {
                eprintln!("[localcrawl] browser: failed request: {}", f.describe());
            }
        }
        Ok(RenderedPage {
            html,
            final_url: Some(final_url),
            status,
            mime,
            content_type,
            screenshot,
            failed_resources,
        })
    }

    async fn screenshot(&self, cdp: &CdpClient) -> Result<String> {
        let metrics = self.call(cdp, "Page.getLayoutMetrics", json!({})).await?;
        let size = metrics
            .get("cssContentSize")
            .or_else(|| metrics.get("contentSize"))
            .cloned()
            .unwrap_or(Value::Null);
        let width = size["width"]
            .as_f64()
            .unwrap_or(f64::from(VIEWPORT_WIDTH))
            .max(1.0);
        let height = size["height"]
            .as_f64()
            .unwrap_or(f64::from(VIEWPORT_HEIGHT))
            .clamp(1.0, MAX_SCREENSHOT_HEIGHT);
        let shot = self
            .call(
                cdp,
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "captureBeyondViewport": true,
                    "clip": { "x": 0, "y": 0, "width": width, "height": height, "scale": 1 }
                }),
            )
            .await?;
        let data = shot["data"]
            .as_str()
            .ok_or_else(|| Error::render("screenshot returned no data"))?;
        Ok(format!("data:image/png;base64,{data}"))
    }
}

/// Maps a failed navigation to `BLOCKED_TARGET` when the document URL (after
/// redirects) violates the policy, and to `RENDER_FAILED` otherwise.
async fn navigation_error(
    policy: NetworkPolicy,
    doc_url: Option<&str>,
    requested: &Url,
    what: &str,
) -> Error {
    let target = doc_url
        .and_then(|u| Url::parse(u).ok())
        .unwrap_or_else(|| requested.clone());
    if let Err(v) = policy.check_url(&target) {
        return v.into();
    }
    if let Some(host) = target.host_str() {
        let port = target.port_or_known_default().unwrap_or(443);
        if let Err(GuardError::Blocked(v)) =
            resolve_guarded(system_resolver().as_ref(), policy, host, port).await
        {
            return v.into();
        }
    }
    if what.contains("ERR_TIMED_OUT") {
        return Error::timeout(format!("browser navigation timed out ({what})"));
    }
    Error::new(
        ErrorCode::RenderFailed,
        format!("browser navigation failed: {what}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_scripts_and_data_requests_are_counted() {
        let failed = |kind: &str, error: &str, canceled: bool| {
            counts_as_failed_resource(
                &json!({ "type": kind, "errorText": error, "canceled": canceled }),
            )
        };
        assert!(failed("Script", "net::ERR_PROXY_CONNECTION_FAILED", false));
        assert!(failed(
            "XHR",
            "net::ERR_SOCKS_CONNECTION_HOST_UNREACHABLE",
            false
        ));
        assert!(failed("Fetch", "net::ERR_NAME_NOT_RESOLVED", false));
        // Cancelled by the page, or resources a page can do without.
        assert!(!failed("Script", "net::ERR_ABORTED", false));
        assert!(!failed("Fetch", "", true));
        assert!(!failed("Image", "net::ERR_PROXY_CONNECTION_FAILED", false));
        assert!(!failed(
            "Stylesheet",
            "net::ERR_PROXY_CONNECTION_FAILED",
            false
        ));
    }

    #[test]
    fn failed_requests_are_recorded_with_their_urls() {
        let event = |method: &str, params: Value| CdpEvent {
            method: method.to_string(),
            params,
        };
        let mut state = NetState::default();
        apply_event(
            &mut state,
            "main",
            &event(
                "Network.requestWillBeSent",
                json!({
                    "requestId": "7",
                    "type": "Script",
                    "request": { "url": "https://cdn.example/app.js?token=secret#x" }
                }),
            ),
        );
        apply_event(
            &mut state,
            "main",
            &event(
                "Network.loadingFailed",
                json!({
                    "requestId": "7",
                    "type": "Script",
                    "errorText": "net::ERR_SOCKS_CONNECTION_FAILED",
                    "corsErrorStatus": { "corsError": "MissingAllowOriginHeader" }
                }),
            ),
        );
        assert_eq!(state.failed_resources, 1);
        assert!(state.request_urls.is_empty());
        assert_eq!(
            state.failed[0].describe(),
            "Script https://cdn.example/app.js: net::ERR_SOCKS_CONNECTION_FAILED (MissingAllowOriginHeader)"
        );
    }
}
