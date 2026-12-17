//! `localcrawl init`: registers `localcrawl mcp` as a stdio MCP server in the
//! config files of supported AI coding tools.
//!
//! Every function works on injected paths ([`InitEnv`]); only
//! [`InitEnv::from_process_env`] looks at the real process environment, and it
//! only reads environment variables.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as JsonValue};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

/// Suffix appended to the full config file name to form the backup path.
const BACKUP_SUFFIX: &str = crate::brand::BACKUP_SUFFIX;
/// Key under which JSON-based tools keep their MCP servers.
const JSON_SERVERS_KEY: &str = "mcpServers";
/// Table under which Codex keeps its MCP servers.
const TOML_SERVERS_KEY: &str = "mcp_servers";

const ERR_INVALID_JSON: &str = "existing file is not valid JSON";
const ERR_NOT_JSON_OBJECT: &str = "existing file is not a JSON object";
const ERR_MALFORMED_TOML: &str = "malformed TOML";
const UTF8_BOM: char = '\u{feff}';

/// A supported AI coding tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentId {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Windsurf,
    Gemini,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigFormat {
    Json,
    Toml,
}

impl AgentId {
    /// All supported tools, in reporting order.
    pub fn all() -> &'static [AgentId] {
        &[
            AgentId::ClaudeCode,
            AgentId::ClaudeDesktop,
            AgentId::Cursor,
            AgentId::Windsurf,
            AgentId::Gemini,
            AgentId::Codex,
        ]
    }

    /// The `--agent` identifier.
    pub fn id(self) -> &'static str {
        match self {
            AgentId::ClaudeCode => "claude-code",
            AgentId::ClaudeDesktop => "claude-desktop",
            AgentId::Cursor => "cursor",
            AgentId::Windsurf => "windsurf",
            AgentId::Gemini => "gemini",
            AgentId::Codex => "codex",
        }
    }

    /// Human-readable tool name.
    pub fn display_name(self) -> &'static str {
        match self {
            AgentId::ClaudeCode => "Claude Code",
            AgentId::ClaudeDesktop => "Claude Desktop",
            AgentId::Cursor => "Cursor",
            AgentId::Windsurf => "Windsurf",
            AgentId::Gemini => "Gemini CLI",
            AgentId::Codex => "Codex",
        }
    }

    /// Parses an `--agent` identifier (case-insensitive, surrounding whitespace ignored).
    pub fn from_id(s: &str) -> Option<AgentId> {
        let s = s.trim();
        AgentId::all()
            .iter()
            .copied()
            .find(|agent| agent.id().eq_ignore_ascii_case(s))
    }

    fn format(self) -> ConfigFormat {
        match self {
            AgentId::Codex => ConfigFormat::Toml,
            _ => ConfigFormat::Json,
        }
    }
}

/// Operating system whose path conventions are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Windows,
    Linux,
}

/// Injected environment: where the user's home and config roots live.
#[derive(Debug, Clone)]
pub struct InitEnv {
    pub os: Os,
    pub home: PathBuf,
    pub appdata: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
}

impl InitEnv {
    /// Reads HOME (Unix) / USERPROFILE (Windows, falling back to HOME), APPDATA (Windows),
    /// XDG_CONFIG_HOME (Linux) from the process env; os from `cfg!(target_os)`.
    /// Err if no home dir can be determined.
    pub fn from_process_env() -> Result<InitEnv, String> {
        let os = if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        };
        Self::from_lookup(os, |key| std::env::var_os(key))
    }

    /// Environment resolution with an injectable variable lookup (testable without
    /// touching the real process environment).
    fn from_lookup(os: Os, lookup: impl Fn(&str) -> Option<OsString>) -> Result<InitEnv, String> {
        let absolute = |key: &str| {
            lookup(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = match os {
            Os::Windows => absolute("USERPROFILE").or_else(|| absolute("HOME")),
            Os::MacOs | Os::Linux => absolute("HOME"),
        }
        .ok_or_else(|| {
            "could not determine the home directory (HOME/USERPROFILE is unset or not absolute)"
                .to_string()
        })?;
        let appdata = match os {
            Os::Windows => absolute("APPDATA"),
            Os::MacOs | Os::Linux => None,
        };
        let xdg_config_home = match os {
            Os::Linux => absolute("XDG_CONFIG_HOME"),
            Os::MacOs | Os::Windows => None,
        };
        Ok(InitEnv {
            os,
            home,
            appdata,
            xdg_config_home,
        })
    }
}

/// What `run_init` should do.
#[derive(Debug, Clone)]
pub struct InitOptions {
    /// Empty => auto-detect (only tools whose detection marker dir exists).
    pub agents: Vec<AgentId>,
    pub dry_run: bool,
    /// Args `["mcp","--public-only"]` instead of `["mcp"]`.
    pub public_only: bool,
    /// Key under `mcpServers` / `[mcp_servers.<name>]`.
    pub server_name: String,
    /// Absolute path of the current executable.
    pub command: PathBuf,
}

/// Outcome for one tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitStatus {
    Added,
    Updated,
    AlreadySet,
    Skipped(String),
}

/// Per-tool result of `run_init`.
#[derive(Debug, Clone)]
pub struct InitReport {
    pub agent: AgentId,
    pub path: PathBuf,
    pub status: InitStatus,
    pub backup: Option<PathBuf>,
    pub dry_run: bool,
}

impl fmt::Display for InitReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.agent.display_name();
        let path = self.path.display();
        match (&self.status, self.dry_run) {
            (InitStatus::Added, false) => write!(f, "{name}: added ({path})")?,
            (InitStatus::Added, true) => write!(f, "{name}: would add ({path})")?,
            (InitStatus::Updated, false) => write!(f, "{name}: updated ({path})")?,
            (InitStatus::Updated, true) => write!(f, "{name}: would update ({path})")?,
            (InitStatus::AlreadySet, _) => write!(f, "{name}: already set up ({path})")?,
            (InitStatus::Skipped(reason), _) => write!(f, "{name}: skipped ({reason}) ({path})")?,
        }
        if let Some(backup) = &self.backup {
            write!(f, ", backup saved to {}", backup.display())?;
        }
        Ok(())
    }
}

/// Config file that `init` edits for `agent`.
pub fn config_path(agent: AgentId, env: &InitEnv) -> PathBuf {
    let home = &env.home;
    match agent {
        AgentId::ClaudeCode => home.join(".claude.json"),
        AgentId::ClaudeDesktop => claude_desktop_dir(env).join("claude_desktop_config.json"),
        AgentId::Cursor => home.join(".cursor").join("mcp.json"),
        AgentId::Windsurf => home
            .join(".codeium")
            .join("windsurf")
            .join("mcp_config.json"),
        AgentId::Gemini => home.join(".gemini").join("settings.json"),
        AgentId::Codex => home.join(".codex").join("config.toml"),
    }
}

/// Directory whose existence means the tool is installed.
pub fn detection_marker(agent: AgentId, env: &InitEnv) -> PathBuf {
    let home = &env.home;
    match agent {
        AgentId::ClaudeCode => home.join(".claude"),
        AgentId::ClaudeDesktop => claude_desktop_dir(env),
        AgentId::Cursor => home.join(".cursor"),
        AgentId::Windsurf => home.join(".codeium").join("windsurf"),
        AgentId::Gemini => home.join(".gemini"),
        AgentId::Codex => home.join(".codex"),
    }
}

fn claude_desktop_dir(env: &InitEnv) -> PathBuf {
    match env.os {
        Os::MacOs => env
            .home
            .join("Library")
            .join("Application Support")
            .join("Claude"),
        Os::Windows => env
            .appdata
            .clone()
            .unwrap_or_else(|| env.home.join("AppData").join("Roaming"))
            .join("Claude"),
        Os::Linux => env
            .xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("Claude"),
    }
}

fn backup_path(config: &Path) -> PathBuf {
    let mut name = config.as_os_str().to_os_string();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// Registers the MCP server for the selected (or auto-detected) tools.
///
/// With `opts.agents` empty, only tools whose detection marker directory exists are
/// processed; tools that are not installed are not reported. Never panics on I/O
/// problems: they become [`InitStatus::Skipped`].
pub fn run_init(env: &InitEnv, opts: &InitOptions) -> Vec<InitReport> {
    let agents: Vec<AgentId> = if opts.agents.is_empty() {
        AgentId::all()
            .iter()
            .copied()
            .filter(|agent| detection_marker(*agent, env).is_dir())
            .collect()
    } else {
        let mut unique = Vec::with_capacity(opts.agents.len());
        for agent in &opts.agents {
            if !unique.contains(agent) {
                unique.push(*agent);
            }
        }
        unique
    };
    let args: &[&str] = if opts.public_only {
        &["mcp", "--public-only"]
    } else {
        &["mcp"]
    };
    agents
        .into_iter()
        .map(|agent| {
            let path = config_path(agent, env);
            let (status, backup) = match configure(agent, &path, opts, args) {
                Ok(outcome) => outcome,
                Err(reason) => (InitStatus::Skipped(reason), None),
            };
            InitReport {
                agent,
                path,
                status,
                backup,
                dry_run: opts.dry_run,
            }
        })
        .collect()
}

fn configure(
    agent: AgentId,
    path: &Path,
    opts: &InitOptions,
    args: &[&str],
) -> Result<(InitStatus, Option<PathBuf>), String> {
    let command = opts
        .command
        .to_str()
        .ok_or_else(|| "executable path is not valid UTF-8".to_string())?;
    let existing = read_existing(path)?;
    let (content, status) = match agent.format() {
        ConfigFormat::Json => merge_json(existing.as_deref(), &opts.server_name, command, args)?,
        ConfigFormat::Toml => merge_toml(existing.as_deref(), &opts.server_name, command, args)?,
    };
    if opts.dry_run || status == InitStatus::AlreadySet {
        return Ok((status, None));
    }
    let backup = if existing.is_some() {
        let backup = backup_path(path);
        fs::copy(path, &backup)
            .map_err(|e| format!("could not create backup {}: {e}", backup.display()))?;
        Some(backup)
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create directory {}: {e}", parent.display()))?;
        }
        None
    };
    if let Err(e) = fs::write(path, content) {
        return Err(match &backup {
            Some(b) => format!("could not write file: {e}; backup kept at {}", b.display()),
            None => format!("could not write file: {e}"),
        });
    }
    Ok((status, backup))
}

fn read_existing(path: &Path) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "existing file is not valid UTF-8".to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read file: {e}")),
    }
}

fn check_server_name(server_name: &str) -> Result<(), String> {
    if server_name.is_empty() {
        Err("server name must not be empty".to_string())
    } else {
        Ok(())
    }
}

fn strip_bom(raw: &str) -> &str {
    raw.strip_prefix(UTF8_BOM).unwrap_or(raw)
}

/// Re-applies the original file's BOM and (predominant) CRLF line endings to LF-only output.
fn restore_file_conventions(original: &str, output: String) -> String {
    let crlf = original.matches("\r\n").count();
    let bare_lf = original.matches('\n').count() - crlf;
    let mut output = if crlf > bare_lf {
        output.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        output
    };
    if original.starts_with(UTF8_BOM) {
        output.insert(0, UTF8_BOM);
    }
    output
}

/// Merges the server entry into a JSON config (`mcpServers.<server_name>`).
///
/// `existing` None => file absent. When the status is `AlreadySet`, the returned
/// content equals the input. `Err(reason)` => skip, leave the file untouched.
pub fn merge_json(
    existing: Option<&str>,
    server_name: &str,
    command: &str,
    args: &[&str],
) -> Result<(String, InitStatus), String> {
    check_server_name(server_name)?;
    let raw = existing.unwrap_or("");
    let body = strip_bom(raw);
    let mut root: JsonValue = if body.trim().is_empty() {
        JsonValue::Object(Map::new())
    } else {
        serde_json::from_str(body).map_err(|_| ERR_INVALID_JSON.to_string())?
    };
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| ERR_NOT_JSON_OBJECT.to_string())?;
    let servers = root_obj
        .entry(JSON_SERVERS_KEY)
        .or_insert_with(|| JsonValue::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| format!("\"{JSON_SERVERS_KEY}\" is not a JSON object"))?;
    let want_command = JsonValue::String(command.to_string());
    let want_args: Vec<JsonValue> = args
        .iter()
        .map(|arg| JsonValue::String((*arg).to_string()))
        .collect();
    let status = match servers.get_mut(server_name) {
        None => {
            let mut entry = Map::new();
            entry.insert("command".to_string(), want_command);
            entry.insert("args".to_string(), JsonValue::Array(want_args));
            servers.insert(server_name.to_string(), JsonValue::Object(entry));
            InitStatus::Added
        }
        Some(JsonValue::Object(entry)) => {
            let same_command = entry.get("command") == Some(&want_command);
            let same_args = entry.get("args").and_then(JsonValue::as_array) == Some(&want_args);
            if same_command && same_args {
                return Ok((raw.to_string(), InitStatus::AlreadySet));
            }
            // Map::insert keeps the position of existing keys and leaves other keys alone.
            entry.insert("command".to_string(), want_command);
            entry.insert("args".to_string(), JsonValue::Array(want_args));
            InitStatus::Updated
        }
        Some(_) => {
            return Err(format!(
                "existing \"{JSON_SERVERS_KEY}\" entry \"{server_name}\" is not a JSON object"
            ));
        }
    };
    let mut output = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("could not serialize JSON: {e}"))?;
    output.push('\n');
    Ok((restore_file_conventions(raw, output), status))
}

/// Merges the server entry into a Codex TOML config (`[mcp_servers.<server_name>]`).
///
/// An existing entry is updated in place (other keys, tables and comments are kept
/// verbatim); otherwise a standard `[mcp_servers.<server_name>]` table is appended at
/// the end of the file. `existing` None => file absent. When the status is
/// `AlreadySet`, the returned content equals the input. `Err(reason)` => skip.
pub fn merge_toml(
    existing: Option<&str>,
    server_name: &str,
    command: &str,
    args: &[&str],
) -> Result<(String, InitStatus), String> {
    check_server_name(server_name)?;
    let raw = existing.unwrap_or("");
    let mut doc: DocumentMut = strip_bom(raw)
        .parse()
        .map_err(|_| ERR_MALFORMED_TOML.to_string())?;
    let before = doc.to_string();
    let trailing = doc
        .trailing()
        .as_str()
        .ok_or_else(|| "internal error: unreadable TOML trailer".to_string())?
        .to_string();

    let command_value = toml_string(command);
    let mut args_value = Array::new();
    for arg in args {
        args_value.push(toml_string(arg));
    }
    let args_value = TomlValue::Array(args_value);

    let root = doc.as_table_mut();
    if !root.contains_key(TOML_SERVERS_KEY) {
        let mut servers = Table::new();
        servers.set_implicit(true);
        root.insert(TOML_SERVERS_KEY, Item::Table(servers));
    }
    let not_a_table = || format!("\"{TOML_SERVERS_KEY}\" is not a table");
    let servers = root.get_mut(TOML_SERVERS_KEY).ok_or_else(not_a_table)?;

    let mut appended_table = false;
    let status = match servers {
        Item::Table(servers) => match servers.get_mut(server_name) {
            None => {
                let mut entry = Table::new();
                entry.insert("command", Item::Value(command_value));
                entry.insert("args", Item::Value(args_value));
                // Sort after every parsed table so the header lands at the end of the file.
                entry.set_position(Some(isize::MAX));
                entry
                    .decor_mut()
                    .set_prefix(append_prefix(&before, &trailing));
                servers.insert(server_name, Item::Table(entry));
                appended_table = true;
                InitStatus::Added
            }
            Some(Item::Table(entry)) => {
                if toml_entry_matches(entry.get("command"), entry.get("args"), command, args) {
                    return Ok((raw.to_string(), InitStatus::AlreadySet));
                }
                set_table_value(entry, "command", command_value);
                set_table_value(entry, "args", args_value);
                entry.set_implicit(false);
                InitStatus::Updated
            }
            Some(Item::Value(TomlValue::InlineTable(entry))) => {
                update_inline_entry(entry, command, args, command_value, args_value)
            }
            Some(_) => return Err(entry_not_a_table(server_name)),
        },
        Item::Value(TomlValue::InlineTable(servers)) => match servers.get_mut(server_name) {
            None => {
                let mut entry = InlineTable::new();
                entry.insert("command", command_value);
                entry.insert("args", args_value);
                let mut entry = TomlValue::InlineTable(entry);
                // Move the padding before `}` from the old last value to the new one.
                if let Some((_, last)) = servers.iter_mut().last()
                    && let Some(padding) = last.decor().suffix().cloned()
                {
                    last.decor_mut().set_suffix("");
                    entry.decor_mut().set_suffix(padding);
                }
                servers.insert(server_name, entry);
                InitStatus::Added
            }
            Some(TomlValue::InlineTable(entry)) => {
                update_inline_entry(entry, command, args, command_value, args_value)
            }
            Some(_) => return Err(entry_not_a_table(server_name)),
        },
        _ => return Err(not_a_table()),
    };
    if status == InitStatus::AlreadySet {
        return Ok((raw.to_string(), status));
    }
    if appended_table {
        // The trailer (comments after the last item) now precedes the new header.
        doc.set_trailing("");
    }
    let output = doc.to_string();
    verify_toml(&output, server_name, command, args)?;
    Ok((restore_file_conventions(raw, output), status))
}

fn entry_not_a_table(server_name: &str) -> String {
    format!("existing \"{TOML_SERVERS_KEY}.{server_name}\" entry is not a table")
}

/// Decor placed before an appended table header: keeps the old trailer (comments at
/// EOF) and separates the new table from previous content with one blank line.
fn append_prefix(before: &str, trailing: &str) -> String {
    if before.trim().is_empty() {
        return String::new();
    }
    let separator = if before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{trailing}{separator}")
}

fn update_inline_entry(
    entry: &mut InlineTable,
    command: &str,
    args: &[&str],
    command_value: TomlValue,
    args_value: TomlValue,
) -> InitStatus {
    if toml_entry_matches(entry.get("command"), entry.get("args"), command, args) {
        return InitStatus::AlreadySet;
    }
    set_inline_value(entry, "command", command_value);
    set_inline_value(entry, "args", args_value);
    InitStatus::Updated
}

/// Compares decoded values (not their textual representation).
fn toml_entry_matches(
    command_item: Option<impl TomlValueLike>,
    args_item: Option<impl TomlValueLike>,
    command: &str,
    args: &[&str],
) -> bool {
    let same_command = command_item.is_some_and(|c| c.str_value() == Some(command));
    let same_args = args_item.is_some_and(|a| {
        a.array_value().is_some_and(|array| {
            array.len() == args.len()
                && array
                    .iter()
                    .zip(args)
                    .all(|(have, want)| have.as_str() == Some(*want))
        })
    });
    same_command && same_args
}

/// Read access shared by table items and inline-table values.
trait TomlValueLike {
    fn str_value(&self) -> Option<&str>;
    fn array_value(&self) -> Option<&Array>;
}

impl TomlValueLike for &Item {
    fn str_value(&self) -> Option<&str> {
        self.as_str()
    }
    fn array_value(&self) -> Option<&Array> {
        self.as_array()
    }
}

impl TomlValueLike for &TomlValue {
    fn str_value(&self) -> Option<&str> {
        self.as_str()
    }
    fn array_value(&self) -> Option<&Array> {
        self.as_array()
    }
}

/// Replaces (keeping the key and the old value's surrounding whitespace/comment) or inserts.
fn set_table_value(table: &mut Table, key: &str, mut value: TomlValue) {
    match table.get_mut(key) {
        Some(slot) => {
            if let Some(old) = slot.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *slot = Item::Value(value);
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

fn set_inline_value(table: &mut InlineTable, key: &str, mut value: TomlValue) {
    match table.get_mut(key) {
        Some(slot) => {
            *value.decor_mut() = slot.decor().clone();
            *slot = value;
        }
        None => {
            table.insert(key, value);
        }
    }
}

/// A TOML basic (double-quoted) string with escapes, e.g. `"C:\\bin\\localcrawl.exe"`.
fn toml_string(s: &str) -> TomlValue {
    let mut quoted = String::with_capacity(s.len() + 2);
    quoted.push('"');
    for c in s.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\u{8}' => quoted.push_str("\\b"),
            '\t' => quoted.push_str("\\t"),
            '\n' => quoted.push_str("\\n"),
            '\u{c}' => quoted.push_str("\\f"),
            '\r' => quoted.push_str("\\r"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    match quoted.parse::<TomlValue>() {
        Ok(value) if value.as_str() == Some(s) => value,
        _ => TomlValue::from(s),
    }
}

/// Re-parses generated TOML and checks that the entry reads back as intended.
fn verify_toml(
    output: &str,
    server_name: &str,
    command: &str,
    args: &[&str],
) -> Result<(), String> {
    let invalid = || "internal error: generated TOML failed validation".to_string();
    let doc: DocumentMut = output.parse().map_err(|_| invalid())?;
    let entry = doc
        .get(TOML_SERVERS_KEY)
        .and_then(Item::as_table_like)
        .and_then(|servers| servers.get(server_name))
        .and_then(Item::as_table_like)
        .ok_or_else(invalid)?;
    if toml_entry_matches(entry.get("command"), entry.get("args"), command, args) {
        Ok(())
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    const EXE: &str = "/opt/localcrawl/bin/localcrawl";
    const WIN_EXE: &str = r"C:\Users\Jane Doe\AppData\Local\localcrawl\localcrawl.exe";

    /// Unique temp directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "localcrawl-init-test-{tag}-{}-{n}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Fake environment rooted entirely inside the temp dir.
    fn test_env(root: &Path, os: Os) -> InitEnv {
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        InitEnv {
            os,
            home,
            appdata: None,
            xdg_config_home: None,
        }
    }

    fn opts(agents: &[AgentId]) -> InitOptions {
        InitOptions {
            agents: agents.to_vec(),
            dry_run: false,
            public_only: false,
            server_name: "localcrawl".to_string(),
            command: PathBuf::from(EXE),
        }
    }

    /// Runs init and asserts nothing outside the temp root was referenced.
    fn run(root: &Path, env: &InitEnv, opts: &InitOptions) -> Vec<InitReport> {
        let reports = run_init(env, opts);
        for report in &reports {
            assert!(report.path.starts_with(root), "{report}");
            if let Some(backup) = &report.backup {
                assert!(backup.starts_with(root), "{report}");
            }
        }
        reports
    }

    fn mkdir(path: &Path) {
        fs::create_dir_all(path).unwrap();
    }

    fn write(path: &Path, content: &str) {
        mkdir(path.parent().unwrap());
        fs::write(path, content).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Relative path => file contents (None for directories).
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.insert(rel, None);
                    walk(root, &path, out);
                } else {
                    out.insert(rel, Some(fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn json(s: &str) -> JsonValue {
        serde_json::from_str(s).unwrap()
    }

    fn keys(value: &JsonValue) -> Vec<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    fn toml_entry<'a>(doc: &'a DocumentMut, name: &str) -> &'a dyn toml_edit::TableLike {
        doc.get("mcp_servers")
            .and_then(Item::as_table_like)
            .and_then(|s| s.get(name))
            .and_then(Item::as_table_like)
            .unwrap()
    }

    fn toml_args(entry: &dyn toml_edit::TableLike) -> Vec<String> {
        entry
            .get("args")
            .and_then(Item::as_array)
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    // ---------------------------------------------------------------- ids & paths

    #[test]
    fn agent_ids_round_trip_case_insensitively() {
        assert_eq!(AgentId::all().len(), 6);
        for agent in AgentId::all() {
            assert_eq!(AgentId::from_id(agent.id()), Some(*agent));
            assert_eq!(AgentId::from_id(&agent.id().to_uppercase()), Some(*agent));
        }
        assert_eq!(
            AgentId::from_id("Claude-Desktop"),
            Some(AgentId::ClaudeDesktop)
        );
        assert_eq!(AgentId::from_id("vscode"), None);
        assert_eq!(AgentId::from_id(""), None);
        assert_eq!(AgentId::Gemini.display_name(), "Gemini CLI");
        assert_eq!(AgentId::ClaudeCode.id(), "claude-code");
    }

    #[test]
    fn config_paths_and_markers_per_os() {
        let home = PathBuf::from("home-root");
        let env = |os| InitEnv {
            os,
            home: home.clone(),
            appdata: None,
            xdg_config_home: None,
        };
        let linux = env(Os::Linux);
        assert_eq!(
            config_path(AgentId::ClaudeCode, &linux),
            home.join(".claude.json")
        );
        assert_eq!(
            detection_marker(AgentId::ClaudeCode, &linux),
            home.join(".claude")
        );
        assert_eq!(
            config_path(AgentId::Cursor, &linux),
            home.join(".cursor").join("mcp.json")
        );
        assert_eq!(
            config_path(AgentId::Windsurf, &linux),
            home.join(".codeium/windsurf/mcp_config.json")
        );
        assert_eq!(
            detection_marker(AgentId::Windsurf, &linux),
            home.join(".codeium/windsurf")
        );
        assert_eq!(
            config_path(AgentId::Gemini, &linux),
            home.join(".gemini/settings.json")
        );
        assert_eq!(
            config_path(AgentId::Codex, &linux),
            home.join(".codex/config.toml")
        );
        assert_eq!(
            detection_marker(AgentId::Codex, &linux),
            home.join(".codex")
        );

        // Claude Desktop per OS; the marker is the parent `Claude` directory.
        let desktop = |env: &InitEnv| {
            let path = config_path(AgentId::ClaudeDesktop, env);
            assert_eq!(
                path.parent().unwrap(),
                detection_marker(AgentId::ClaudeDesktop, env)
            );
            path
        };
        assert_eq!(
            desktop(&env(Os::MacOs)),
            home.join("Library/Application Support/Claude/claude_desktop_config.json")
        );
        assert_eq!(
            desktop(&env(Os::Windows)),
            home.join("AppData/Roaming/Claude/claude_desktop_config.json")
        );
        let mut win = env(Os::Windows);
        win.appdata = Some(PathBuf::from("appdata-root"));
        assert_eq!(
            desktop(&win),
            PathBuf::from("appdata-root/Claude/claude_desktop_config.json")
        );
        assert_eq!(
            desktop(&linux),
            home.join(".config/Claude/claude_desktop_config.json")
        );
        let mut xdg = env(Os::Linux);
        xdg.xdg_config_home = Some(PathBuf::from("xdg-root"));
        assert_eq!(
            desktop(&xdg),
            PathBuf::from("xdg-root/Claude/claude_desktop_config.json")
        );
    }

    #[test]
    fn env_resolution_uses_injected_lookup() {
        let tmp = TempDir::new("env");
        let abs = |name: &str| tmp.path().join(name);
        let vars: BTreeMap<&str, PathBuf> = [
            ("USERPROFILE", abs("profile")),
            ("HOME", abs("home")),
            ("APPDATA", abs("appdata")),
            ("XDG_CONFIG_HOME", abs("xdg")),
        ]
        .into_iter()
        .collect();
        let lookup = |k: &str| vars.get(k).map(|p| p.clone().into_os_string());

        let win = InitEnv::from_lookup(Os::Windows, lookup).unwrap();
        assert_eq!(win.home, abs("profile"));
        assert_eq!(win.appdata, Some(abs("appdata")));
        assert_eq!(win.xdg_config_home, None);

        let linux = InitEnv::from_lookup(Os::Linux, lookup).unwrap();
        assert_eq!(linux.home, abs("home"));
        assert_eq!(linux.appdata, None);
        assert_eq!(linux.xdg_config_home, Some(abs("xdg")));

        let mac = InitEnv::from_lookup(Os::MacOs, lookup).unwrap();
        assert_eq!(mac.home, abs("home"));
        assert_eq!((mac.appdata, mac.xdg_config_home), (None, None));

        // USERPROFILE missing or empty => HOME fallback on Windows.
        let fallback = InitEnv::from_lookup(Os::Windows, |k| match k {
            "USERPROFILE" => Some(OsString::new()),
            "HOME" => Some(abs("home").into_os_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(fallback.home, abs("home"));

        // Relative XDG_CONFIG_HOME is ignored; no home at all is an error.
        let relative_xdg = InitEnv::from_lookup(Os::Linux, |k| match k {
            "HOME" => Some(abs("home").into_os_string()),
            "XDG_CONFIG_HOME" => Some(OsString::from("relative/dir")),
            _ => None,
        })
        .unwrap();
        assert_eq!(relative_xdg.xdg_config_home, None);
        assert!(InitEnv::from_lookup(Os::Linux, |_| None).is_err());
        assert!(InitEnv::from_lookup(Os::Windows, |_| None).is_err());
    }

    // ---------------------------------------------------------------- JSON merge

    #[test]
    fn json_new_file_gets_pretty_entry() {
        let (out, status) = merge_json(None, "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        let expected = format!(
            "{{\n  \"mcpServers\": {{\n    \"localcrawl\": {{\n      \"command\": \"{EXE}\",\n      \"args\": [\n        \"mcp\"\n      ]\n    }}\n  }}\n}}\n"
        );
        assert_eq!(out, expected);
        // Whitespace-only content is treated as `{}`.
        let (out2, status2) = merge_json(Some(" \n\t\n"), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!((out2, status2), (expected, InitStatus::Added));
    }

    #[test]
    fn json_merge_preserves_keys_order_and_sibling_servers() {
        let input = r#"{
  "zeta": 1,
  "theme": "dark",
  "mcpServers": {
    "other": { "command": "node", "args": ["server.js"], "env": { "A": "1" } },
    "another": { "url": "http://localhost:9000/mcp" }
  },
  "alpha": [1, 2, { "nested": true }],
  "projects": { "/x": { "mcpServers": {} } }
}"#;
        let (out, status) = merge_json(Some(input), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        assert!(out.ends_with("}\n"));
        let before = json(input);
        let after = json(&out);
        assert_eq!(
            keys(&after),
            ["zeta", "theme", "mcpServers", "alpha", "projects"]
        );
        assert_eq!(
            keys(&after["mcpServers"]),
            ["other", "another", "localcrawl"]
        );
        for key in ["zeta", "theme", "alpha", "projects"] {
            assert_eq!(after[key], before[key], "{key}");
        }
        for server in ["other", "another"] {
            assert_eq!(after["mcpServers"][server], before["mcpServers"][server]);
        }
        assert_eq!(
            keys(&after["mcpServers"]["other"]),
            ["command", "args", "env"]
        );
        assert_eq!(
            after["mcpServers"]["localcrawl"],
            json(&format!(r#"{{"command":"{EXE}","args":["mcp"]}}"#))
        );
        // Output is 2-space pretty JSON.
        assert!(out.starts_with("{\n  \"zeta\": 1,\n  \"theme\": \"dark\",\n"));
    }

    #[test]
    fn json_adds_mcp_servers_at_end_when_missing() {
        let (out, status) =
            merge_json(Some(r#"{"b":true,"a":null}"#), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        assert_eq!(keys(&json(&out)), ["b", "a", "mcpServers"]);
    }

    #[test]
    fn json_refuses_broken_or_non_object_input() {
        for broken in ["{", "{\"a\": 1,}", "not json", "{\"a\": 1} trailing"] {
            assert_eq!(
                merge_json(Some(broken), "localcrawl", EXE, &["mcp"]),
                Err(ERR_INVALID_JSON.to_string()),
                "{broken}"
            );
        }
        for non_object in ["[]", "[1,2]", "42", "\"str\"", "null", "true"] {
            assert_eq!(
                merge_json(Some(non_object), "localcrawl", EXE, &["mcp"]),
                Err(ERR_NOT_JSON_OBJECT.to_string()),
                "{non_object}"
            );
        }
        let bad_servers = merge_json(Some(r#"{"mcpServers": []}"#), "localcrawl", EXE, &["mcp"]);
        assert!(bad_servers.unwrap_err().contains("mcpServers"));
        let bad_entry = merge_json(
            Some(r#"{"mcpServers": {"localcrawl": "oops"}}"#),
            "localcrawl",
            EXE,
            &["mcp"],
        );
        assert!(bad_entry.unwrap_err().contains("not a JSON object"));
        assert!(merge_json(None, "", EXE, &["mcp"]).is_err());
    }

    #[test]
    fn json_update_preserves_extra_entry_keys() {
        let input = r#"{
  "mcpServers": {
    "localcrawl": {
      "type": "stdio",
      "command": "/old/localcrawl",
      "env": { "RUST_LOG": "debug" },
      "args": ["mcp", "--old-flag"]
    }
  }
}
"#;
        let (out, status) = merge_json(Some(input), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
        let entry = &json(&out)["mcpServers"]["localcrawl"];
        assert_eq!(keys(entry), ["type", "command", "env", "args"]);
        assert_eq!(entry["command"], EXE);
        assert_eq!(entry["args"], json(r#"["mcp"]"#));
        assert_eq!(entry["type"], "stdio");
        assert_eq!(entry["env"], json(r#"{"RUST_LOG":"debug"}"#));
    }

    #[test]
    fn json_already_set_returns_input_unchanged() {
        let input = format!(
            "{{\"mcpServers\":{{\"localcrawl\":{{\"args\":[\"mcp\"],\"command\":\"{EXE}\",\"env\":{{}}}}}}}}"
        );
        let (out, status) = merge_json(Some(&input), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::AlreadySet);
        assert_eq!(out, input);
        // Different args => update.
        let (_, status) =
            merge_json(Some(&input), "localcrawl", EXE, &["mcp", "--public-only"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
    }

    #[test]
    fn json_windows_path_round_trips() {
        let (out, _) = merge_json(Some("{}"), "localcrawl", WIN_EXE, &["mcp"]).unwrap();
        assert!(out.contains(r#"C:\\Users\\Jane Doe\\AppData"#), "{out}");
        assert_eq!(json(&out)["mcpServers"]["localcrawl"]["command"], WIN_EXE);
        let (again, status) = merge_json(Some(&out), "localcrawl", WIN_EXE, &["mcp"]).unwrap();
        assert_eq!((again, status), (out, InitStatus::AlreadySet));
    }

    #[test]
    fn json_keeps_bom_and_crlf() {
        let input = "\u{feff}{\r\n  \"a\": 1\r\n}\r\n";
        let (out, status) = merge_json(Some(input), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        assert!(out.starts_with("\u{feff}{\r\n  \"a\": 1,\r\n"));
        assert!(!out.replace("\r\n", "").contains('\n'));
        assert_eq!(
            json(strip_bom(&out))["mcpServers"]["localcrawl"]["command"],
            EXE
        );
    }

    #[test]
    fn json_public_only_and_custom_name() {
        let (out, _) = merge_json(
            Some(r#"{"mcpServers":{"localcrawl":{"command":"x"}}}"#),
            "crawler",
            EXE,
            &["mcp", "--public-only"],
        )
        .unwrap();
        let servers = &json(&out)["mcpServers"];
        assert_eq!(keys(servers), ["localcrawl", "crawler"]);
        assert_eq!(
            servers["crawler"]["args"],
            json(r#"["mcp","--public-only"]"#)
        );
        assert_eq!(servers["localcrawl"]["command"], "x");
    }

    // ---------------------------------------------------------------- TOML merge

    #[test]
    fn toml_new_file_gets_standard_table() {
        let expected = format!("[mcp_servers.localcrawl]\ncommand = \"{EXE}\"\nargs = [\"mcp\"]\n");
        for existing in [None, Some(""), Some("\n\n  \n")] {
            let (out, status) = merge_toml(existing, "localcrawl", EXE, &["mcp"]).unwrap();
            assert_eq!(status, InitStatus::Added);
            assert_eq!(out, expected, "{existing:?}");
        }
    }

    #[test]
    fn toml_append_preserves_other_tables_and_comments_verbatim() {
        let original = r#"# Codex configuration
model = "o3"   # default model
approval_policy = "on-request"

[mcp_servers.other]
command = "npx"
args = ["-y", "other-server"]

# Profiles below
[profiles.fast]
model = "o4-mini"

[mcp_servers.other.env]
TOKEN = "abc" # secret
# end of file
"#;
        let (out, status) = merge_toml(Some(original), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        let expected_tail =
            format!("\n[mcp_servers.localcrawl]\ncommand = \"{EXE}\"\nargs = [\"mcp\"]\n");
        assert_eq!(out, format!("{original}{expected_tail}"));

        let doc: DocumentMut = out.parse().unwrap();
        let entry = toml_entry(&doc, "localcrawl");
        assert_eq!(entry.get("command").and_then(Item::as_str), Some(EXE));
        assert_eq!(toml_args(entry), ["mcp"]);
        let other = toml_entry(&doc, "other");
        assert_eq!(other.get("command").and_then(Item::as_str), Some("npx"));
        assert_eq!(toml_args(other), ["-y", "other-server"]);
    }

    #[test]
    fn toml_append_handles_trailers_without_newline_and_comment_only_files() {
        let tail = format!("[mcp_servers.localcrawl]\ncommand = \"{EXE}\"\nargs = [\"mcp\"]\n");
        let cases = [
            (
                "[a]\nx = 1\n# trailing comment",
                "[a]\nx = 1\n# trailing comment\n\n",
            ),
            ("[a]\nx = 1", "[a]\nx = 1\n\n"),
            ("[a]\nx = 1\n\n", "[a]\nx = 1\n\n"),
            ("# only a comment\n", "# only a comment\n\n"),
            ("# only a comment", "# only a comment\n\n"),
            ("top = true\n", "top = true\n\n"),
        ];
        for (input, head) in cases {
            let (out, status) = merge_toml(Some(input), "localcrawl", EXE, &["mcp"]).unwrap();
            assert_eq!(status, InitStatus::Added);
            assert_eq!(out, format!("{head}{tail}"), "{input:?}");
        }
    }

    #[test]
    fn toml_replaces_existing_table_in_place() {
        let original = r#"model = "o3"

[mcp_servers.first]
command = "first"

# localcrawl entry
[mcp_servers.localcrawl]
command = '/old/path/localcrawl' # managed by localcrawl init
args = ["mcp", "--public-only"]
startup_timeout_sec = 20

[mcp_servers.localcrawl.env]
RUST_LOG = "info"

[mcp_servers.last]
command = "last"
"#;
        let (out, status) = merge_toml(Some(original), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
        let expected = original
            .replace(
                "command = '/old/path/localcrawl' #",
                &format!("command = \"{EXE}\" #"),
            )
            .replace("args = [\"mcp\", \"--public-only\"]", "args = [\"mcp\"]");
        assert_eq!(out, expected);

        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_entry(&doc, "first")
                .get("command")
                .and_then(Item::as_str),
            Some("first")
        );
        assert_eq!(
            toml_entry(&doc, "last")
                .get("command")
                .and_then(Item::as_str),
            Some("last")
        );
        let entry = toml_entry(&doc, "localcrawl");
        assert_eq!(entry.get("command").and_then(Item::as_str), Some(EXE));
        assert_eq!(
            entry.get("startup_timeout_sec").and_then(Item::as_integer),
            Some(20)
        );
    }

    #[test]
    fn toml_already_set_compares_decoded_values() {
        // Literal-string form of the same Windows path still counts as already set.
        let input = format!("[mcp_servers.localcrawl]\ncommand = '{WIN_EXE}'\nargs = ['mcp']\n");
        let (out, status) = merge_toml(Some(&input), "localcrawl", WIN_EXE, &["mcp"]).unwrap();
        assert_eq!((out, status), (input.clone(), InitStatus::AlreadySet));
        let (_, status) = merge_toml(
            Some(&input),
            "localcrawl",
            WIN_EXE,
            &["mcp", "--public-only"],
        )
        .unwrap();
        assert_eq!(status, InitStatus::Updated);
    }

    #[test]
    fn toml_windows_path_is_escaped_and_round_trips() {
        let (out, _) = merge_toml(None, "localcrawl", WIN_EXE, &["mcp"]).unwrap();
        assert!(
            out.contains(
                r#"command = "C:\\Users\\Jane Doe\\AppData\\Local\\localcrawl\\localcrawl.exe""#
            ),
            "{out}"
        );
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_entry(&doc, "localcrawl")
                .get("command")
                .and_then(Item::as_str),
            Some(WIN_EXE)
        );
        let (again, status) = merge_toml(Some(&out), "localcrawl", WIN_EXE, &["mcp"]).unwrap();
        assert_eq!((again, status), (out, InitStatus::AlreadySet));

        // Quotes and control characters are escaped too.
        let odd = "/tmp/we\"ird\\dir\t/localcrawl";
        let (out, _) = merge_toml(None, "localcrawl", odd, &["mcp"]).unwrap();
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_entry(&doc, "localcrawl")
                .get("command")
                .and_then(Item::as_str),
            Some(odd)
        );
    }

    #[test]
    fn toml_refuses_malformed_or_conflicting_input() {
        for broken in ["[mcp_servers", "a = ", "a = 1\na = 2", "[x]\n[x]\n"] {
            assert_eq!(
                merge_toml(Some(broken), "localcrawl", EXE, &["mcp"]),
                Err(ERR_MALFORMED_TOML.to_string()),
                "{broken}"
            );
        }
        for conflict in [
            "mcp_servers = 5\n",
            "[[mcp_servers]]\nname = \"x\"\n",
            "[mcp_servers]\nlocalcrawl = \"oops\"\n",
            "[[mcp_servers.localcrawl]]\ncommand = \"x\"\n",
        ] {
            assert!(
                merge_toml(Some(conflict), "localcrawl", EXE, &["mcp"]).is_err(),
                "{conflict}"
            );
        }
    }

    #[test]
    fn toml_handles_dotted_and_inline_parents() {
        // Root-level dotted keys: a sub-table header may still be appended.
        let dotted = "mcp_servers.other.command = \"x\"\n\n[tui]\nnotifications = true\n";
        let (out, status) = merge_toml(Some(dotted), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        assert!(out.starts_with(dotted));
        assert!(out.contains("\n[mcp_servers.localcrawl]\n"));
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_entry(&doc, "other")
                .get("command")
                .and_then(Item::as_str),
            Some("x")
        );

        // Inline parent table: the entry goes inside it.
        let inline = "mcp_servers = { other = { command = \"x\" } }\n";
        let (out, status) = merge_toml(Some(inline), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Added);
        assert_eq!(
            out,
            format!(
                "mcp_servers = {{ other = {{ command = \"x\" }}, localcrawl = {{ command = \"{EXE}\", args = [\"mcp\"] }} }}\n"
            )
        );
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(toml_args(toml_entry(&doc, "localcrawl")), ["mcp"]);
        let (again, status) = merge_toml(Some(&out), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!((again, status), (out, InitStatus::AlreadySet));

        // Existing inline / dotted entries are updated in place.
        let inline_entry = "[mcp_servers]\nlocalcrawl = { command = \"old\", args = [\"mcp\"] }\n";
        let (out, status) = merge_toml(Some(inline_entry), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
        assert_eq!(
            out,
            format!("[mcp_servers]\nlocalcrawl = {{ command = \"{EXE}\", args = [\"mcp\"] }}\n")
        );
        let dotted_entry = "[mcp_servers]\nlocalcrawl.command = \"old\"\n";
        let (out, status) = merge_toml(Some(dotted_entry), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_entry(&doc, "localcrawl")
                .get("command")
                .and_then(Item::as_str),
            Some(EXE)
        );
        assert_eq!(toml_args(toml_entry(&doc, "localcrawl")), ["mcp"]);
    }

    #[test]
    fn toml_keeps_crlf_and_bom() {
        let original = "\u{feff}# top\r\n[a]\r\nx = 1 # c\r\n\r\n[mcp_servers.localcrawl]\r\ncommand = \"old\"\r\nargs = [\"mcp\"]\r\n\r\n[b]\r\ny = 2\r\n";
        let (out, status) = merge_toml(Some(original), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(status, InitStatus::Updated);
        assert_eq!(
            out,
            original.replace("command = \"old\"", &format!("command = \"{EXE}\""))
        );
        let appended = "[a]\r\nx = 1\r\n";
        let (out, _) = merge_toml(Some(appended), "localcrawl", EXE, &["mcp"]).unwrap();
        assert_eq!(
            out,
            format!(
                "[a]\r\nx = 1\r\n\r\n[mcp_servers.localcrawl]\r\ncommand = \"{EXE}\"\r\nargs = [\"mcp\"]\r\n"
            )
        );
        // A mostly-LF file with one stray CRLF stays LF.
        let mostly_lf = "[a]\r\nx = 1\ny = 2\n";
        let (out, _) = merge_toml(Some(mostly_lf), "localcrawl", EXE, &["mcp"]).unwrap();
        assert!(!out.contains('\r'), "{out:?}");
    }

    #[test]
    fn write_side_io_errors_are_skipped() {
        let tmp = TempDir::new("writeerr");
        let env = test_env(tmp.path(), Os::Linux);
        // A regular file where the parent directory should be created.
        write(&env.home.join(".cursor"), "not a directory");
        let before = snapshot(tmp.path());
        let reports = run(tmp.path(), &env, &opts(&[AgentId::Cursor]));
        assert_eq!(snapshot(tmp.path()), before);
        assert_eq!(reports.len(), 1);
        assert!(
            matches!(&reports[0].status, InitStatus::Skipped(_)),
            "{}",
            reports[0]
        );
        assert_eq!(reports[0].backup, None);
    }

    #[test]
    fn toml_public_only_and_custom_name() {
        let (out, _) = merge_toml(
            Some("[mcp_servers.localcrawl]\ncommand = \"x\"\n"),
            "my.crawler",
            EXE,
            &["mcp", "--public-only"],
        )
        .unwrap();
        assert!(out.contains("[mcp_servers.\"my.crawler\"]\n"), "{out}");
        assert!(
            out.contains("args = [\"mcp\", \"--public-only\"]\n"),
            "{out}"
        );
        let doc: DocumentMut = out.parse().unwrap();
        assert_eq!(
            toml_args(toml_entry(&doc, "my.crawler")),
            ["mcp", "--public-only"]
        );
        assert_eq!(
            toml_entry(&doc, "localcrawl")
                .get("command")
                .and_then(Item::as_str),
            Some("x")
        );
    }

    // ---------------------------------------------------------------- run_init

    #[test]
    fn auto_detect_touches_only_installed_tools() {
        let tmp = TempDir::new("autodetect");
        let env = test_env(tmp.path(), Os::Linux);
        mkdir(&env.home.join(".cursor"));
        mkdir(&env.home.join(".codex"));
        let reports = run(tmp.path(), &env, &opts(&[]));
        let agents: Vec<AgentId> = reports.iter().map(|r| r.agent).collect();
        assert_eq!(agents, [AgentId::Cursor, AgentId::Codex]);
        assert!(reports.iter().all(|r| r.status == InitStatus::Added));
        assert!(config_path(AgentId::Cursor, &env).is_file());
        assert!(config_path(AgentId::Codex, &env).is_file());
        for agent in [
            AgentId::ClaudeCode,
            AgentId::ClaudeDesktop,
            AgentId::Windsurf,
            AgentId::Gemini,
        ] {
            assert!(!config_path(agent, &env).exists(), "{agent:?}");
            assert!(!detection_marker(agent, &env).exists(), "{agent:?}");
        }
    }

    #[test]
    fn auto_detect_with_nothing_installed_does_nothing() {
        let tmp = TempDir::new("nothing");
        let env = test_env(tmp.path(), Os::Windows);
        let before = snapshot(tmp.path());
        assert!(run(tmp.path(), &env, &opts(&[])).is_empty());
        assert_eq!(snapshot(tmp.path()), before);
    }

    #[test]
    fn explicit_agent_creates_parent_dirs_without_backup() {
        let tmp = TempDir::new("explicit");
        for os in [Os::Linux, Os::Windows, Os::MacOs] {
            let mut env = test_env(&tmp.path().join(format!("{os:?}")), os);
            if os == Os::Windows {
                env.appdata = Some(tmp.path().join("Windows").join("appdata"));
            }
            let agents = [AgentId::Windsurf, AgentId::ClaudeDesktop, AgentId::Codex];
            let reports = run(tmp.path(), &env, &opts(&agents));
            assert_eq!(reports.len(), 3);
            for report in &reports {
                assert_eq!(report.status, InitStatus::Added, "{report}");
                assert_eq!(report.backup, None);
                assert!(report.path.is_file(), "{report}");
                assert!(!backup_path(&report.path).exists());
            }
        }
        let desktop = tmp
            .path()
            .join("Windows/appdata/Claude/claude_desktop_config.json");
        assert!(desktop.is_file());
    }

    #[test]
    fn backup_has_original_contents_when_modifying() {
        let tmp = TempDir::new("backup");
        let env = test_env(tmp.path(), Os::Linux);
        mkdir(&env.home.join(".claude"));
        let claude_json = env.home.join(".claude.json");
        let original = "{\"numStartups\": 3, \"mcpServers\": {\"x\": {\"command\": \"y\"}}}";
        write(&claude_json, original);
        let codex = env.home.join(".codex").join("config.toml");
        let codex_original = "# mine\n[profiles.a]\nmodel = \"o3\"\n";
        write(&codex, codex_original);

        let reports = run(tmp.path(), &env, &opts(&[]));
        assert_eq!(reports.len(), 2);
        let bak = env.home.join(".claude.json.localcrawl-bak");
        assert_eq!(reports[0].status, InitStatus::Added);
        assert_eq!(reports[0].backup.as_deref(), Some(bak.as_path()));
        assert_eq!(read(&bak), original);
        assert_eq!(
            keys(&json(&read(&claude_json))),
            ["numStartups", "mcpServers"]
        );
        let codex_bak = env.home.join(".codex").join("config.toml.localcrawl-bak");
        assert_eq!(reports[1].backup.as_deref(), Some(codex_bak.as_path()));
        assert_eq!(read(&codex_bak), codex_original);
        assert!(read(&codex).starts_with(codex_original));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = TempDir::new("dryrun");
        let env = test_env(tmp.path(), Os::Linux);
        mkdir(&env.home.join(".cursor"));
        write(
            &env.home.join(".cursor/mcp.json"),
            "{\"mcpServers\":{\"localcrawl\":{\"command\":\"/old\",\"args\":[\"mcp\"]}}}",
        );
        write(&env.home.join(".codex/config.toml"), "[a]\nb = 1\n");
        let before = snapshot(tmp.path());

        // Auto-detect plus explicit agents whose parent dirs are missing.
        let mut dry = opts(&[]);
        dry.dry_run = true;
        let auto = run(tmp.path(), &env, &dry);
        dry.agents = AgentId::all().to_vec();
        let explicit = run(tmp.path(), &env, &dry);
        assert_eq!(snapshot(tmp.path()), before);

        assert_eq!(auto.len(), 2);
        assert_eq!(explicit.len(), 6);
        for report in auto.iter().chain(&explicit) {
            assert!(report.dry_run);
            assert_eq!(report.backup, None);
            let expected = if report.agent == AgentId::Cursor {
                InitStatus::Updated
            } else {
                InitStatus::Added
            };
            assert_eq!(report.status, expected, "{report}");
        }
        assert!(
            explicit[2]
                .to_string()
                .starts_with("Cursor: would update (")
        );
        assert!(
            explicit[0]
                .to_string()
                .starts_with("Claude Code: would add (")
        );
    }

    #[test]
    fn second_run_reports_already_set_and_changes_nothing() {
        let tmp = TempDir::new("idempotent");
        let env = test_env(tmp.path(), Os::Linux);
        write(
            &env.home.join(".gemini/settings.json"),
            "{\"theme\": \"x\"}\n",
        );
        let options = opts(AgentId::all());
        let first = run(tmp.path(), &env, &options);
        assert!(first.iter().all(|r| r.status == InitStatus::Added));
        let after_first = snapshot(tmp.path());

        let second = run(tmp.path(), &env, &options);
        assert_eq!(second.len(), 6);
        for report in &second {
            assert_eq!(report.status, InitStatus::AlreadySet, "{report}");
            assert_eq!(report.backup, None);
            assert!(report.to_string().contains(": already set up ("));
        }
        assert_eq!(snapshot(tmp.path()), after_first);

        // Switching to --public-only is an update, and then idempotent again.
        let mut public = options.clone();
        public.public_only = true;
        let third = run(tmp.path(), &env, &public);
        assert!(third.iter().all(|r| r.status == InitStatus::Updated));
        let fourth = run(tmp.path(), &env, &public);
        assert!(fourth.iter().all(|r| r.status == InitStatus::AlreadySet));
        let cursor = json(&read(&config_path(AgentId::Cursor, &env)));
        assert_eq!(
            cursor["mcpServers"]["localcrawl"]["args"],
            json(r#"["mcp","--public-only"]"#)
        );
        let codex: DocumentMut = read(&config_path(AgentId::Codex, &env)).parse().unwrap();
        assert_eq!(
            toml_args(toml_entry(&codex, "localcrawl")),
            ["mcp", "--public-only"]
        );
    }

    #[test]
    fn broken_files_are_skipped_and_left_untouched() {
        let tmp = TempDir::new("broken");
        let env = test_env(tmp.path(), Os::Linux);
        let cursor = env.home.join(".cursor/mcp.json");
        write(&cursor, "{ \"mcpServers\": { oops ");
        let gemini = env.home.join(".gemini/settings.json");
        write(&gemini, "[1, 2, 3]\n");
        let codex = env.home.join(".codex/config.toml");
        write(&codex, "[mcp_servers.localcrawl\ncommand = \"x\"\n");
        let windsurf = env.home.join(".codeium/windsurf/mcp_config.json");
        mkdir(&env.home.join(".codeium/windsurf"));
        fs::write(&windsurf, [0xff, 0xfe, 0x00, 0x7b]).unwrap();
        // The config path is a directory: an I/O error, not a panic.
        mkdir(&env.home.join(".claude.json"));
        mkdir(&env.home.join(".claude"));
        let before = snapshot(tmp.path());

        let reports = run(tmp.path(), &env, &opts(&[]));
        assert_eq!(snapshot(tmp.path()), before);
        assert_eq!(reports.len(), 5);
        let reason =
            |agent: AgentId| match &reports.iter().find(|r| r.agent == agent).unwrap().status {
                InitStatus::Skipped(reason) => reason.clone(),
                other => panic!("{agent:?}: {other:?}"),
            };
        assert_eq!(reason(AgentId::Cursor), ERR_INVALID_JSON);
        assert_eq!(reason(AgentId::Gemini), ERR_NOT_JSON_OBJECT);
        assert_eq!(reason(AgentId::Codex), ERR_MALFORMED_TOML);
        assert!(reason(AgentId::Windsurf).contains("UTF-8"));
        assert!(reason(AgentId::ClaudeCode).starts_with("could not read file"));
        assert!(reports.iter().all(|r| r.backup.is_none()));
    }

    #[test]
    fn explicit_agents_are_deduplicated_and_custom_name_is_used() {
        let tmp = TempDir::new("dedupe");
        let env = test_env(tmp.path(), Os::MacOs);
        let mut options = opts(&[AgentId::Cursor, AgentId::Codex, AgentId::Cursor]);
        options.server_name = "web-scraper".to_string();
        options.public_only = true;
        let reports = run(tmp.path(), &env, &options);
        let agents: Vec<AgentId> = reports.iter().map(|r| r.agent).collect();
        assert_eq!(agents, [AgentId::Cursor, AgentId::Codex]);
        let cursor = json(&read(&config_path(AgentId::Cursor, &env)));
        assert_eq!(keys(&cursor["mcpServers"]), ["web-scraper"]);
        assert_eq!(
            cursor["mcpServers"]["web-scraper"]["args"],
            json(r#"["mcp","--public-only"]"#)
        );
        let codex = read(&config_path(AgentId::Codex, &env));
        assert!(codex.starts_with("[mcp_servers.web-scraper]\n"), "{codex}");
    }

    #[test]
    fn display_strings() {
        let path = PathBuf::from("cfg").join("mcp.json");
        let report = |agent, status, backup: Option<PathBuf>, dry_run| InitReport {
            agent,
            path: path.clone(),
            status,
            backup,
            dry_run,
        };
        let p = path.display().to_string();
        let bak = backup_path(&path);
        assert_eq!(bak.file_name().unwrap(), "mcp.json.localcrawl-bak");
        let b = bak.display().to_string();
        let cases = [
            (
                report(AgentId::ClaudeCode, InitStatus::Added, None, false),
                format!("Claude Code: added ({p})"),
            ),
            (
                report(AgentId::ClaudeCode, InitStatus::Added, None, true),
                format!("Claude Code: would add ({p})"),
            ),
            (
                report(
                    AgentId::Windsurf,
                    InitStatus::Updated,
                    Some(bak.clone()),
                    false,
                ),
                format!("Windsurf: updated ({p}), backup saved to {b}"),
            ),
            (
                report(AgentId::Windsurf, InitStatus::Updated, None, true),
                format!("Windsurf: would update ({p})"),
            ),
            (
                report(AgentId::Cursor, InitStatus::AlreadySet, None, false),
                format!("Cursor: already set up ({p})"),
            ),
            (
                report(AgentId::Gemini, InitStatus::AlreadySet, None, true),
                format!("Gemini CLI: already set up ({p})"),
            ),
            (
                report(
                    AgentId::Codex,
                    InitStatus::Skipped("malformed TOML".to_string()),
                    None,
                    false,
                ),
                format!("Codex: skipped (malformed TOML) ({p})"),
            ),
            (
                report(
                    AgentId::ClaudeDesktop,
                    InitStatus::Added,
                    Some(bak.clone()),
                    false,
                ),
                format!("Claude Desktop: added ({p}), backup saved to {b}"),
            ),
        ];
        for (report, expected) in cases {
            assert_eq!(report.to_string(), expected);
        }
    }

    #[test]
    fn backup_path_appends_suffix_to_full_name() {
        let path = PathBuf::from("home").join(".claude.json");
        assert_eq!(
            backup_path(&path),
            PathBuf::from("home").join(".claude.json.localcrawl-bak")
        );
    }
}
