# localcrawl

`localcrawl` is a single-binary, local-first web scraper written in Rust. It
turns web pages and documents into clean, LLM-ready Markdown and runs entirely
on your machine. There are no accounts, no cloud services and no downloaded
browsers.

- **CLI:** `scrape`, `crawl` and `map` commands that print JSON or Markdown.
- **Local HTTP API:** a JSON API on `127.0.0.1:3002` (`localcrawl serve`).
- **Native MCP server:** speaks MCP over stdio (`localcrawl mcp`), so AI coding
  tools can scrape directly. `localcrawl init` registers it with Claude Code,
  Claude Desktop, Cursor, Windsurf, Gemini CLI and Codex.
- **Documents:** PDF, DOCX/DOC, XLSX/XLS, PPTX/PPT, ODT/ODS/ODP, RTF and EPUB
  are converted to Markdown.
- **JavaScript pages:** uses an already-installed Chrome, Chromium, Edge or
  Brave in headless mode when a page needs it. The browser's OS sandbox stays
  enabled, and all of its traffic goes through an in-process SOCKS5 guard proxy.
- **SSRF protection:** every connection is checked against a network policy,
  including redirects, robots.txt, sitemaps and every request Chrome makes.

## Install

Prebuilt binaries are attached to each
[GitHub release](https://github.com/timsleeper/localcrawl/releases). Every
archive contains the `localcrawl` binary, this README, the license files and
`THIRD-PARTY-LICENSES.txt`.

| Platform | Archive |
| --- | --- |
| Linux x86_64 (static, any distribution) | `localcrawl-x86_64-unknown-linux-musl.tar.gz` |
| Linux ARM64 (static, any distribution) | `localcrawl-aarch64-unknown-linux-musl.tar.gz` |
| macOS, Apple silicon | `localcrawl-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `localcrawl-x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `localcrawl-x86_64-pc-windows-msvc.zip` |

On Linux or macOS, for example:

```bash
target=x86_64-unknown-linux-musl
curl -LO https://github.com/timsleeper/localcrawl/releases/latest/download/localcrawl-$target.tar.gz
tar -xzf localcrawl-$target.tar.gz
sudo mv localcrawl-$target/localcrawl /usr/local/bin/
localcrawl --version
```

On Windows, unzip the archive and put `localcrawl.exe` in a folder on your
`PATH`. It does not need the Visual C++ Redistributable.

Each release also has a `SHA256SUMS` file. To check a download, run
`sha256sum -c --ignore-missing SHA256SUMS`, or `shasum -a 256 -c --ignore-missing SHA256SUMS`
on macOS.

The macOS binaries are not signed or notarized. If you download one with a web
browser and macOS refuses to open it, remove the quarantine flag:
`xattr -d com.apple.quarantine localcrawl`.

## Building

You need a stable Rust toolchain (edition 2024).

```bash
cargo build --release
./target/release/localcrawl --version
```

The release profile uses thin LTO, `codegen-units = 1`, `opt-level = 3` and a
stripped binary.

## Quick start

```bash
# One page as JSON (bare domains get https://)
localcrawl scrape example.com

# Several pages at once, printing only the Markdown
localcrawl scrape https://example.com https://www.rust-lang.org --markdown

# Extra formats and request headers
localcrawl scrape example.com -f markdown,links,html -H "Accept-Language: de"

# Crawl a documentation site into Markdown files with YAML front matter
localcrawl crawl https://docs.example.com/guide/ --limit 50 -o ./guide-md

# List a site's URLs from its sitemaps and start page
localcrawl map https://example.com --search blog

# Local HTTP API and MCP server
localcrawl serve
localcrawl mcp

# Register the MCP server with the AI tools installed on this machine
localcrawl init --dry-run   # preview
localcrawl init
```

## CLI reference

```text
localcrawl [--browser auto|never|off|always] <COMMAND> [OPTIONS]
```

| Command | Purpose | Key options |
| --- | --- | --- |
| `scrape <URLS...>` | Scrape one or more URLs concurrently | `-f/--format`, `--full-page`, `--markdown`, `--exclude-tags <SELECTOR>`, `--plain-links`, `--max-redirects <N>`, `--timeout <MS>`, `--wait-for <MS>`, `-c/--concurrency`, `-H/--header`, `--respect-robots`, `--robots-agent <TOKEN>`, `--public-only`, `--user-agent` |
| `crawl <URL>` | Breadth-first crawl | `-l/--limit`, `--max-depth`, `--entire-domain`, `--allow-subdomains`, `--allow-external`, `--include/--exclude <REGEX>`, `--sitemap include\|skip\|only`, `--exclude-tags <SELECTOR>`, `--plain-links`, `--max-redirects <N>`, `-c/--concurrency`, `--delay <MS>`, `-o/--out <DIR>`, `--ndjson`, `--ignore-robots`, `--robots-agent <TOKEN>`, `--public-only`, `--user-agent` |
| `map <URL>` | Find a site's URLs | `--search`, `-l/--limit`, `--no-subdomains`, `--sitemap`, `--with-lastmod`, `--respect-robots`, `--robots-agent <TOKEN>`, `--public-only`, `--user-agent` |
| `serve` | HTTP v2 API | `--host`, `-p/--port`, `--token`, `--allowed-host`, `--allow-private`, `--user-agent` |
| `mcp` | MCP server over stdio | `--public-only`, `--user-agent` |
| `init` | Configure AI tools | `--agent <NAME>` (repeatable), `--dry-run`, `--public-only`, `--server-name` |

**Exit codes:** `0` means success. `1` means an argument error or a failed URL:
`scrape` exits `1` if any URL failed, and `crawl` exits `1` when the site blocks
it (see `stopped` below). A crawl whose pages fail, even all of them, exits `0`
and lists them in `errors`. Invalid `--browser` values, unknown `--agent` names
and invalid regexes also exit `1`.

**Text-only Markdown:** `scrape` and `crawl` (including `--out`) accept
`--exclude-tags <SELECTOR>`, repeatable, which removes matching elements
before conversion, as the API's `excludeTags` does: `--exclude-tags img` drops
images. `--plain-links` writes each link as its text, without the URL. A crawl
still follows the links it no longer prints.

**Redirects:** `scrape` and `crawl` follow up to 10 redirects; more is a
`BLOCKED_TARGET` error. `--max-redirects <N>` changes the limit. With
`--max-redirects 0`, neither HTTP redirects nor meta refreshes are followed:
the redirect response is returned as the page, with its status in
`metadata.statusCode` and its `Location`, resolved, in `metadata.location`.
Every hop is checked against the network policy before it is requested. When
a hop moves to another scheme, host or port, the `Authorization`, `Cookie` and
`Proxy-Authorization` headers given with `-H` are dropped. These limits apply
to plain HTTP fetches. When Chrome fetches a page, it follows redirects on its
own. With `--max-redirects 0`, `auto` mode doesn't retry a failed fetch in
the browser, and a page Chrome reached through a redirect carries a
`warning`.

### Output formats

- **`scrape`:** with one URL, prints `{"success": true, "data": {...}}` or
  `{"success": false, "url", "code", "error"}`. With several URLs, prints a JSON
  array in input order. With `--markdown`, prints each page's Markdown followed
  by a blank line, and sends warnings and errors to stderr.
- **`crawl`:** prints `{"success", "status", "total", "completed", "creditsUsed",
  "elapsedSeconds", "truncated", "notFetched", "stopped", "errors",
  "robotsBlocked", "data"}`.
  - `--limit` counts the pages in `data`. Pages that fail to scrape go to
    `errors` and don't count. So does a page that answers with status 400 or
    above: its error code is `HTTP_<status>`, such as `HTTP_404`, and its
    links are not followed. A redirect returned as the page under
    `--max-redirects 0` stays in `data`.
  - When the limit is reached while URLs are still queued, `truncated` is
    `true`, `notFetched` is the number of queued URLs left, and a warning goes
    to stderr. Pages that were never fetched may link to more URLs, so the site
    can hold more than that.
  - The crawl stops when the site blocks it. That happens when a page answers
    `429 Too Many Requests`, when AWS WAF answers with a challenge or a CAPTCHA
    (an `x-amzn-waf-action` header, sent with status 202 or 405), or when three
    pages in a row answer `403 Forbidden`, counted in the order they finish.
    The crawl then starts no new request, and requests already in flight
    finish. `status` is `stopped`, `stopped` is
    `{"url", "statusCode", "reason", "retryAfter"}`, and the command exits `1`.
    `reason` is `rateLimited`, `wafChallenge` or `forbidden`; `retryAfter` is
    the response's `Retry-After` header, when sent. The response that stopped
    the crawl is neither a page nor an error; the 403s before it are errors.
    A challenge that `auto` mode gets past in Chrome doesn't stop the crawl.
    Otherwise `stopped` is `null`.
  - Only the crawled site can stop the crawl: the seed's host, and its
    subdomains with `--allow-subdomains`. Pages reached with `--allow-external`
    can't. A 429, WAF challenge or 403 from another
    site, or one that finishes after the crawl has stopped, is an error with
    the code `HTTP_<status>`.
  - A page listed in a sitemap with a `<lastmod>` carries it in
    `metadata.sitemapLastmod`, as the sitemap wrote it.
  - With `--ndjson`, it prints one compact JSON object per line as the crawl
    runs, instead of one document at the end. Each line has a `type`:
    - `page`: the fields of one `data` entry (`markdown`, `metadata`, ...).
    - `error`: `url`, `code` and `error`, as in `errors`.
    - `robotsBlocked`: `url`.
    - `stopped`: `url`, `statusCode`, `reason` and `retryAfter`, as in
      `stopped`.
    - `summary`, always last: the fields above except `errors`,
      `robotsBlocked` and `data`. If the crawl cannot start, it is
      `{"type": "summary", "success": false, "url", "code", "error"}`.

    If the reader closes stdout, the crawl stops and the command exits `141`.
    `--ndjson` cannot be combined with `--out`.
  - With `--out DIR`, it instead writes one `<slug>-<hash>.md` file per page.
    The name depends only on the page URL, so the same page gets the same file
    on every run. `<hash>` is 8 hex digits of the URL's FNV-1a hash and keeps
    URLs with the same slug apart.
  - Each file starts with front matter: `url`, `title`, `description` (when the
    page has one), `statusCode` and `sitemapLastmod` (when the sitemap gives
    one). Text fields are sanitized, double-quoted
    JSON strings, so a page title cannot inject YAML.
  - It then prints one `<file>\t<url>\t<title>` line per page to stdout and a
    summary line to stderr.
  - Failed pages and page warnings go to stderr as they happen, as
    `error: <url>: <message> (<CODE>)` and `warning: <url>: <message>`.
  - A link that redirects to a page the crawl already returned is not returned
    again and doesn't count toward `--limit`.
- **`map`:** prints `{"success": true, "links": ["https://...", ...]}`.
  - With `--respect-robots`, URLs that robots.txt disallows are left out of
    `links` and listed in `robotsBlocked`, and a disallowed start page is not
    fetched.
  - With `--with-lastmod`, each link is a `{"url", "lastmod"}` object instead.
    `lastmod` is the sitemap's `<lastmod>` for that URL, as written, and is
    left out when no sitemap gives one.
  - Sitemaps contribute only the `<loc>` entries of the sitemap namespace.
    Extension entries, such as `<image:loc>` in image sitemaps, are not
    treated as page URLs.

### Environment variables

| Variable | Effect | Default |
| --- | --- | --- |
| `LOCALCRAWL_BROWSER` | Browser mode (`auto`, `never`/`off`, `always`) | `auto` |
| `LOCALCRAWL_CHROME_PATH` | Explicit Chrome/Chromium/Edge/Brave executable | auto-discovered |
| `LOCALCRAWL_TOKEN` | Bearer token required by `serve` | none |
| `LOCALCRAWL_ALLOW_PRIVATE` | `1`/`true` lets `serve` reach private/loopback targets | `false` |
| `LOCALCRAWL_USER_AGENT` | Overrides the HTTP and browser User-Agent | `Mozilla/5.0 (...) Chrome/141.0.0.0 Safari/537.36 LocalCrawl/<version>` |
| `LOCALCRAWL_SCROLL` | `1`/`true`: scroll tall rendered pages to trigger lazy loading | off |
| `LOCALCRAWL_TRACE` | `1`/`true`: browser settlement, timing and failed-request traces on stderr | off |
| `LOCALCRAWL_JOB_TTL_SECS` | Lifetime of crawl and batch jobs in `serve` | `3600` |

## HTTP API (`localcrawl serve`)

| Method and path | Purpose |
| --- | --- |
| `GET /health` | `{"status": "ok", "engine": "localcrawl", "version": "..."}` |
| `POST /v2/scrape` | Scrape one URL synchronously |
| `POST /v2/map` | Discover URLs. Links are returned as `[{"url": "...", "lastmod": "..."}]`; `lastmod` appears when a sitemap gives one |
| `POST /v2/crawl` | Start a crawl job, returning `{"success", "id", "url"}` |
| `GET` / `DELETE /v2/crawl/{id}` | Poll or cancel a crawl job |
| `POST /v2/batch/scrape` | Start a batch scrape job |
| `GET` / `DELETE /v2/batch/scrape/{id}` | Poll or cancel a batch job |

```bash
curl -s localhost:3002/v2/scrape -H 'Content-Type: application/json' \
  -d '{"url": "https://example.com", "formats": ["markdown", "links"]}'
```

### Request fields

- **Scrape:** `url` is required. Optional fields are `formats`,
  `onlyMainContent`, `includeTags`, `excludeTags`, `timeout` (ms), `headers` and
  `waitFor` (ms, capped at 30000).
  - `formats` entries can be strings (`markdown`, `html`, `rawHtml`/`raw_html`,
    `links`, `screenshot`, `screenshot@fullPage`) or `{"type": "..."}` objects.
  - Unknown formats are ignored and reported in `data.warning`. If no
    recognized format remains, markdown is returned.
  - Unknown request fields are ignored.
- **Crawl:** `url`, `limit`, `maxDiscoveryDepth` (alias `maxDepth`),
  `includePaths`, `excludePaths`, `crawlEntireDomain`, `allowSubdomains`,
  `allowExternalLinks`, `sitemap`, `ignoreRobotsTxt`, `maxConcurrency`, `delay`
  and `scrapeOptions`. `delay` is in **milliseconds**, the same unit as the CLI
  `--delay`.
- **Batch:** `urls` (at least one), `maxConcurrency` (default 16, clamped to
  1–128), and the scrape fields above.
- **Job status:** `{"success", "status": "scraping|completed|stopped|failed|cancelled",
  "total", "completed", "creditsUsed", "expiresInSeconds", "errors", "data"}`.
  Crawl jobs also include `robotsBlocked`, `truncated`, `notFetched` and
  `stopped`, with the same meaning as in the CLI's `crawl` output; `stopped`
  status means the site blocked the crawl. Batch `data` is in completion order;
  each page carries `metadata.sourceURL`.

### Security gate

The gate runs on every request, including unknown routes:

1. **Host allowlist:** the `Host` header must be `localhost`, `127.0.0.1`,
   `::1`, the bound IP, or a value passed with `--allowed-host`. This defeats
   DNS rebinding. Anything else gets `403 HOST_NOT_ALLOWED`.
2. **Bearer token:** when `--token` or `LOCALCRAWL_TOKEN` is set, every request
   needs `Authorization: Bearer <token>`, compared in constant time. The server
   refuses to start on a non-loopback address without a token.
3. **Anti-CSRF:** requests carrying an `Origin` header, a `Sec-Fetch-Site` other
   than `same-origin`/`none`, or the `OPTIONS` method are rejected with `403`.
   No CORS headers are ever sent.
4. **JSON only:** `POST` bodies must have `Content-Type: application/json…`,
   otherwise `415 UNSUPPORTED_MEDIA_TYPE`.
5. **Path and size limits:** paths with `.`/`..` segments (including
   percent-encoded ones) get `400 BAD_REQUEST`. Bodies over 2 MiB get
   `413 RESPONSE_TOO_LARGE`.

### Errors

Every error uses the envelope `{"success": false, "code": "...", "error": "..."}`.

| Status | Code |
| --- | --- |
| 400 | `BAD_REQUEST` |
| 401 | `UNAUTHORIZED` |
| 403 | `HOST_NOT_ALLOWED`, `BLOCKED_TARGET`, `ROBOTS_BLOCKED` |
| 404 | `NOT_FOUND` (includes a `routes` list), `JOB_NOT_FOUND` |
| 408 | `SCRAPE_TIMEOUT` |
| 413 | `RESPONSE_TOO_LARGE` |
| 415 | `UNSUPPORTED_MEDIA_TYPE` (non-JSON POST), `UNSUPPORTED_CONTENT_TYPE` (binary target) |
| 422 | `DOCUMENT_PARSE_FAILED` |
| 500 | `PARSE_FAILED` |
| 501 | `NO_BROWSER` |
| 502 | `FETCH_FAILED`, `RENDER_FAILED` |

### Implementation decisions

- **Cross-site and preflight requests:** rejected with `403` and the code
  `HOST_NOT_ALLOWED`. They belong to the same anti-browser-attack layer as the
  Host check.
- **Wrong method on a known path:** for example `GET /v2/scrape` returns
  `404 NOT_FOUND`, together with the route list.
- **Non-2xx pages:** scrape and batch scrape still return them, with the status
  in `metadata.statusCode`. `metadata.retryAfter` and `metadata.wafAction` carry
  the response's `Retry-After` and `x-amzn-waf-action` headers when it sends
  them. In a crawl, a page with status 400 or above is an error instead, and a
  site that blocks the crawl stops it, as described for the CLI's `crawl`
  output.
- **`Origin` header:** the server rejects any request that carries an `Origin`
  header or a cross-site `Sec-Fetch-Site`, JSON POSTs included. Command-line
  tools and HTTP client libraries don't send these headers.
- **Robots across origins:** under `allowSubdomains` or `allowExternalLinks`,
  each other origin's own `robots.txt` is fetched once and enforced before its
  pages are scraped. URLs it blocks are listed in `robotsBlocked` and don't
  count toward `limit`. Only the seed origin's `Crawl-delay` is applied.
- **`scrape` and `map`:** they ignore `robots.txt` unless given
  `--respect-robots`. With it, `scrape` checks each URL before requesting it,
  and redirect targets as described below; a disallowed URL fails with
  `ROBOTS_BLOCKED`, which counts as a failed URL for the exit code. `map` drops those URLs from
  `links` and lists them in `robotsBlocked`. `--robots-agent` works as for
  `crawl`.
- **Robots across redirects:** in a plain HTTP fetch, each redirect hop, HTTP
  or meta refresh, is checked against the `robots.txt` of the origin it leads
  to before it is requested. A disallowed hop ends that page's fetch; the
  disallowed URL is listed in `robotsBlocked` and doesn't count toward
  `limit`. When Chrome fetches a page, only the page's own URL is checked:
  Chrome follows redirects and loads scripts and images on its own. That
  happens with `--browser always`, with screenshots or `waitFor`, and in
  `auto` mode when a plain fetch fails or a page needs JavaScript.
- **Which `robots.txt` group applies:** RFC 9309 picks the group by the
  product token the crawler identifies with. localcrawl takes that token from
  `--robots-agent` when given. Otherwise it reads it from the User-Agent: the
  name in a `(compatible; NAME/1.0)` comment, else `LocalCrawl` when the
  User-Agent contains that product token, as the default one does. A
  User-Agent that names neither gets only the `*` group. `serve` and `mcp`
  derive the token from their User-Agent the same way.
- **Unreachable `robots.txt`:** a 5xx response or a network error means
  "disallow everything", following RFC 9309 §2.3.1.4. A 4xx response, a policy
  refusal or an oversized file means "no restrictions". Use `--ignore-robots`
  or `ignoreRobotsTxt` to bypass it.

## MCP server (`localcrawl mcp`)

The MCP server speaks newline-delimited JSON-RPC 2.0. It supports
`initialize`, `notifications/initialized`, `ping`, `tools/list` and
`tools/call`, and negotiates protocol versions `2025-06-18`, `2025-03-26` and
`2024-11-05`. stdout carries only protocol messages; diagnostics go to stderr.
The server exits with status 0 when stdin reaches EOF or on SIGINT/SIGTERM,
after closing the browser.

| Tool | Purpose |
| --- | --- |
| `localcrawl_scrape` | Scrape a URL and return the page JSON: Markdown, metadata and warnings |
| `localcrawl_map` | `{"links": [...]}` |
| `localcrawl_crawl` | Start a crawl and return `{"id", "status": "scraping"}` |
| `localcrawl_check_crawl_status` / `localcrawl_cancel_crawl` | Poll or cancel a crawl |
| `localcrawl_batch_scrape` / `localcrawl_check_batch_status` | Start or poll a batch scrape |

Tool failures are returned as tool results with `isError: true` and a message
such as `BLOCKED_TARGET: …`; they never break the transport.

To register the server manually:

```json
{ "mcpServers": { "localcrawl": { "command": "/path/to/localcrawl", "args": ["mcp"] } } }
```

### `localcrawl init`

`init` detects these tools by their configuration directory and adds or
updates their MCP entry:

- `claude-code`: `~/.claude.json`
- `claude-desktop`: `claude_desktop_config.json` in the platform's config directory
- `cursor`: `~/.cursor/mcp.json`
- `windsurf`: `~/.codeium/windsurf/mcp_config.json`
- `gemini`: `~/.gemini/settings.json`
- `codex`: `~/.codex/config.toml`

How it edits files:

- **JSON configs** keep every existing key, their order and any other servers.
  Malformed files are skipped and left untouched.
- **Codex TOML** gets only its `[mcp_servers.<name>]` table replaced or
  appended; other tables and comments stay as they are.
- **Backups:** an existing file is backed up to `<file>.localcrawl-bak` before
  any change.
- **`--dry-run`** writes nothing, and a second run reports `already set up`.

## Headless browser

- **Discovery:** checks `LOCALCRAWL_CHROME_PATH` first, then the standard
  install locations of Chrome, Chromium, Brave and Edge on each platform, then
  `PATH`. Nothing is ever downloaded.
- **Windows browsers on Linux and WSL:** a `LOCALCRAWL_CHROME_PATH` ending in
  `.exe` is refused at startup unless the browser mode is `never`. A Windows
  Chrome started from WSL cannot use the Linux profile directory, and stopping
  it from WSL leaves the Windows process running. Install a Linux Chrome or
  Chromium inside WSL instead.
- **Lazy launch:** the browser starts on the first render and is then reused.
  At most 6 tabs are open at once.
- **Isolation:** each process gets a throwaway profile at
  `<temp>/localcrawl-chrome-<pid>-<uuid>`, which is deleted on shutdown.
  `--headless=new` with a 1366×900 viewport. Certificate errors are never
  bypassed.
- **The OS sandbox is never disabled.** If Chrome reports `No usable sandbox`
  (common in Docker), run the container with a seccomp profile that permits
  `clone`, `setns` and `unshare`, such as Chrome's published profile. Do not use
  `--no-sandbox` or `seccomp=unconfined`.
- **Guard proxy:** all browser traffic goes through an in-process SOCKS5 proxy
  on `127.0.0.1:<ephemeral>`. This covers navigations, redirects,
  sub-resources, `fetch` calls and WebSockets.
  - Chrome is started with `--proxy-bypass-list=<-loopback>`, `--disable-quic`,
    WebRTC UDP disabled, and `--host-resolver-rules` that leave no DNS lookups
    to Chrome.
  - The proxy resolves names itself, filters the resulting addresses through
    the network policy, and dials only approved addresses, which defeats DNS
    rebinding.
- **Settlement:** after navigation, rendering waits until the document is
  complete, fetch/XHR traffic and network events are quiet, the DOM has stopped
  changing and the text length is stable, for two ticks in a row (10 s budget).
  Optional lazy-load scrolling (`LOCALCRAWL_SCROLL`), the `waitFor` delay,
  open-shadow-root flattening and full-page screenshots are applied on top.

### When the browser is used in `auto` mode

- **Always:** when `screenshot` or `waitFor` is requested.
- **As a retry:**
  - when the plain fetch fails with a transport error or timeout;
  - when the server answers `403` or `503`;
  - when the page looks like a bot-verification interstitial.
- **For JavaScript shells:** pages that have `<script>` tags, little visible
  text, and an SPA mount point, an "enable JavaScript" message or content
  embedded in script payloads.
- **For navigation-only SSR shells:** pages where more than 60% of the visible
  text is link labels.

The rendered result is accepted only if it passes a quality check:

- after a bot challenge, it must no longer look like a challenge and must have
  more visible text than `max(plain, 200)` characters;
- for a JavaScript shell, it must keep at least 80% of the plain result's
  visible text.

When rendering fails, is rejected or isn't possible, the plain result is
returned with an explanatory `warning`.

With `--browser never` (or `LOCALCRAWL_BROWSER=never`), the JavaScript-shell
and bot-challenge checks still run. A page that `auto` mode would render gets
the plain result with a `warning` that it may be incomplete. A 2xx page with
no text at all gets a `warning` too, even without scripts.

A render can also be accepted but come out empty. If it has no visible text at
all and some of the page's scripts or data requests failed to load, the result
carries a warning that the content is probably missing. A common cause is a CDN
host that couldn't be resolved or was blocked by the network policy. Only fully
empty renders are flagged. Failed optional scripts (analytics, chat widgets)
are common and usually change nothing, so a render with some text gets no
warning, even when a failed script did cost it part of its content (an
embedded map, say). With `LOCALCRAWL_TRACE` set, every failed script or data
request is listed on stderr (URL without its query string).

Every DNS lookup, for plain fetches and for the browser's proxy, is tried up to
three times: a failed, empty or slow (over 5 s) answer is retried after 200 ms
and again after 600 ms. This smooths over networks whose first DNS server is
unreachable or answers inconsistently.

## Network policy

| Mode | Default policy |
| --- | --- |
| `scrape`, `crawl`, `map`, `mcp` | `AllowPrivate` (`--public-only` switches to `PublicOnly`) |
| `serve` | `PublicOnly` (`--allow-private` / `LOCALCRAWL_ALLOW_PRIVATE=1` switches to `AllowPrivate`) |

- **Blocked in both modes:**
  - schemes other than `http`/`https`, and URLs containing credentials;
  - `169.254.0.0/16`, `100.100.100.200`, `fe80::/10`;
  - IPv4-mapped, IPv4-compatible and NAT64 IPv6 forms of blocked addresses;
  - `metadata.google.internal`.
- **Also blocked under `PublicOnly`:**
  - loopback, RFC 1918, CGNAT, documentation, benchmarking, multicast and
    reserved ranges;
  - ULA and site-local IPv6;
  - the names `localhost`, `*.localhost`, `*.local`, `*.internal` and `metadata`.

Refusal messages name only the category, such as "resolves to a private
address", and never the resolved IP.

## Documents

| Format | Notes |
| --- | --- |
| PDF | Text per page; title from document info; `numPages`. Image-only pages produce a warning that local OCR is not enabled |
| DOCX / ODT | Headings, lists, bold/italic, links, tables |
| XLSX / XLS / ODS | One `##` section and GFM table per sheet (10,000 rows per sheet) |
| PPTX / ODP / PPT | One `## Slide N: Title` section per slide |
| DOC / RTF | Text with paragraphs; RTF code pages and Unicode escapes |
| EPUB | Chapters in spine order, converted with the HTML pipeline |

How documents are detected:

- **PDF:** `%PDF-` magic bytes, even after leading whitespace or a BOM. This
  takes priority over a wrong `Content-Type`.
- **Office and eBook formats:** an Office/OpenDocument/RTF/EPUB MIME type, RTF
  magic, or ZIP/OLE magic combined with a matching file extension.
- **Plain `.zip` archives** are never treated as documents.

## Development

Every one of these must pass, and CI runs them all
(`.github/workflows/ci.yml`):

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check licenses
cargo build --release
```

- **Tests run offline** against loopback mock servers.
- **Real-browser smoke tests** need an installed Chromium-family browser and
  are ignored by default. Run them with:

  ```bash
  cargo test --test browser_tests -- --ignored
  ```

### Releasing

1. Set `version` in `Cargo.toml`, run `cargo build` so `Cargo.lock` follows,
   then commit and push to `main`.
2. Tag the commit and push the tag:

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. `.github/workflows/release.yml` checks that the tag matches the
   `Cargo.toml` version and builds the five archives. It generates
   `THIRD-PARTY-LICENSES.txt` with `cargo about` from `about.toml`, then
   creates a **draft** release with the archives and `SHA256SUMS`.
4. Review the draft on GitHub and publish it.

Tags with a hyphen, such as `v0.2.0-rc.1`, become pre-releases. Pull requests
that change the build or packaging run the same builds without publishing.

### Dependency licenses

All dependencies use permissive licenses. `deny.toml` allows only MIT,
Apache-2.0, BSD, ISC, Zlib, BSL-1.0, CC0, Unicode, CDLA-Permissive-2.0 and
OpenSSL, so copyleft licenses (GPL, AGPL, LGPL, MPL, EUPL, SSPL, CPAL, OSL)
fail the build.

Because of this rule, the CSS selector engine, robots.txt parser, SOCKS5 proxy,
CDP client and MCP server are implemented in this crate instead of pulled in as
dependencies. For example, the common Rust CSS selector crates are MPL-licensed.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
