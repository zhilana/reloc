//! Direct browser sign-in (Android WebView equivalent for desktop terminals),
//! browser Cookie / cURL extraction, cookie rotation merging, and SAPISIDHASH signing.
//!
//! Prefers the OS default HTTPS browser (`RELOC_BROWSER` overrides it):
//! - **Gecko family** (Zen Browser, Firefox, LibreWolf, Waterfox, Floorp, etc.): launches a
//!   genuine, un-automated isolated profile (`--no-remote --profile <tmp>`, NO WebDriver flag)
//!   and snapshots `<tmp>/cookies.sqlite*` only when modified.
//! - **Chromium family** (Brave, Chrome, Chromium, Edge, Vivaldi, Opera, etc.): launches an
//!   isolated app window (`--user-data-dir=<tmp> --remote-debugging-port=0`, loopback-only CDP,
//!   no `--remote-allow-origins=*`).
//! Temporary profiles are owner-only (`0700` on Unix) and deleted automatically on finish,
//! cancel, error, or window close. The user's real browser profile is never read or modified.

use super::{MusicError, Result, STORAGE, check_cancel, protect, unprotect};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

pub const MUSIC_ORIGIN: &str = "https://music.youtube.com";
pub const WEB_REMIX_CLIENT_ID: &str = "67";
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&prompt=select_account&continue=https%3A%2F%2Fmusic.youtube.com%2F";
const SAPISID_NAMES: [&str; 3] = ["SAPISID", "__Secure-3PAPISID", "__Secure-1PAPISID"];
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HTTP_BYTES: usize = 1024 * 1024;
const MAX_WS_BYTES: usize = 4 * 1024 * 1024;
const DEVTOOLS_BOOT_TIMEOUT: Duration = Duration::from_secs(15);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const SETTLE_DELAY: Duration = Duration::from_millis(1200);

const YTCFG_PROBE: &str = r#"(function () {
  try {
    if (!window.ytcfg || !window.ytcfg.get) return null;
    var get = function (key) {
      var value = window.ytcfg.get(key);
      return (value === undefined || value === null || value === '') ? null : String(value);
    };
    return {
      loggedIn: !!window.ytcfg.get('LOGGED_IN'),
      pageId: get('DELEGATED_SESSION_ID'),
      dataSyncId: get('DATASYNC_ID'),
      authUser: get('SESSION_INDEX'),
      visitorData: get('VISITOR_DATA'),
      clientVersion: get('INNERTUBE_CLIENT_VERSION')
    };
  } catch (e) {
    return null;
  }
})()"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSession {
    pub cookie: String,
    pub visitor_data: Option<String>,
    pub data_sync_id: Option<String>,
    pub page_id: Option<String>,
    pub auth_user: String,
    pub client_version: Option<String>,
}

impl WebSession {
    pub fn from_cookie(raw: &str) -> Result<Self> {
        let cookie = extract_cookie_input(raw).ok_or(MusicError::Other(
            "Invalid cookie input. Paste a Cookie header or Copy as cURL from music.youtube.com.",
        ))?;
        if sapisid_from(&cookie).is_none() {
            return Err(MusicError::Other(
                "Missing SAPISID / __Secure-3PAPISID cookie. Make sure you are signed in on music.youtube.com first.",
            ));
        }
        Ok(Self {
            cookie,
            visitor_data: None,
            data_sync_id: None,
            page_id: None,
            auth_user: "0".into(),
            client_version: None,
        })
    }

    pub fn to_json(&self) -> Result<Value> {
        Ok(json!({
            "version": 1,
            "cookie": protect(&self.cookie)?,
            "visitor_data": self.visitor_data,
            "data_sync_id": self.data_sync_id,
            "page_id": self.page_id,
            "auth_user": self.auth_user,
            "client_version": self.client_version,
        }))
    }

    pub fn from_json(value: &Value) -> Result<Self> {
        let cookie = unprotect(&value["cookie"])?;
        if !valid_header_value(&cookie) || sapisid_from(&cookie).is_none() {
            return Err(MusicError::Expired(
                "Saved browser session is invalid or incomplete. Press Enter to sign in again.",
            ));
        }
        let auth_user = clean_opt(value["auth_user"].as_str())
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or_else(|| "0".into());
        Ok(Self {
            cookie,
            visitor_data: clean_opt(value["visitor_data"].as_str()),
            data_sync_id: clean_opt(value["data_sync_id"].as_str()),
            page_id: clean_opt(value["page_id"].as_str()),
            auth_user,
            client_version: clean_opt(value["client_version"].as_str()),
        })
    }

    pub fn authorization(&self, timestamp: i64) -> Option<String> {
        let sapisid = sapisid_from(&self.cookie)?;
        Some(sapisid_hash(&sapisid, timestamp, MUSIC_ORIGIN))
    }

    /// Merge rotated `Set-Cookie` headers into the stored cookie jar.
    /// Returns `true` when the cookie string actually changed.
    pub fn apply_set_cookies<'a>(&mut self, headers: impl Iterator<Item = &'a str>) -> bool {
        let list: Vec<&str> = headers.collect();
        if list.is_empty() {
            return false;
        }
        if let Some(updated) = merge_set_cookies(&self.cookie, &list) {
            // Never drop the signing cookie unless replaced by a valid new one.
            if sapisid_from(&updated).is_some() {
                self.cookie = updated;
                return true;
            }
        }
        false
    }
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || !valid_header_value(trimmed) {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn valid_header_value(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// Mirror `reloc-android`'s `DataSyncId.normalizeDataSyncId`.
pub fn normalize_data_sync_id(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    if value.is_empty() || !valid_header_value(value) {
        return None;
    }
    if let Some((before, after)) = value.split_once("||") {
        let after = after.trim();
        if !after.is_empty() {
            return Some(after.to_owned());
        }
        let before = before.trim();
        return (!before.is_empty()).then(|| before.to_owned());
    }
    Some(value.to_owned())
}

/// Extract the highest-priority SAPISID signing secret from a `Cookie` header.
/// Order matches Google's origin-scoped hash spec and `reloc-android`:
/// `SAPISID`, then `__Secure-3PAPISID`, then `__Secure-1PAPISID`.
pub fn sapisid_from(cookie_header: &str) -> Option<String> {
    let pairs: Vec<(&str, &str)> = cookie_header
        .split(';')
        .filter_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            let name = name.trim();
            let value = value.trim();
            (!name.is_empty() && !value.is_empty()).then_some((name, value))
        })
        .collect();
    for target in SAPISID_NAMES {
        if let Some((_, value)) = pairs.iter().find(|(name, _)| *name == target) {
            return Some((*value).to_owned());
        }
    }
    None
}

/// Compute `SAPISIDHASH <timestamp>_<sha1_hex(timestamp + " " + sapisid + " " + origin)>`.
pub fn sapisid_hash(sapisid: &str, timestamp: i64, origin: &str) -> String {
    let input = format!("{timestamp} {sapisid} {origin}");
    let digest = sha1(input.as_bytes());
    let mut out = format!("SAPISIDHASH {timestamp}_");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Extract a sanitized `Cookie` header from raw `k=v; ...`, a `Cookie: ...` line,
/// or a browser DevTools `Copy as cURL` command.
pub fn extract_cookie_input(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.starts_with("curl ")
        || trimmed.starts_with("curl\t")
        || trimmed.starts_with("curl\n")
        || trimmed.starts_with("curl\r")
    {
        extract_cookie_from_curl(trimmed)?
    } else if let Some(rest) = strip_cookie_prefix(trimmed) {
        rest.trim().to_owned()
    } else {
        // Multi-line pasted HTTP request headers: look for the `cookie:` line first.
        trimmed
            .lines()
            .find_map(|line| strip_cookie_prefix(line.trim()).map(|s| s.trim().to_owned()))
            .unwrap_or_else(|| trimmed.to_owned())
    };
    normalize_cookie_header(&candidate)
}

fn strip_cookie_prefix(s: &str) -> Option<&str> {
    let (name, rest) = s.split_once(':')?;
    name.trim().eq_ignore_ascii_case("cookie").then_some(rest)
}

fn extract_cookie_from_curl(cmd: &str) -> Option<String> {
    let tokens = shell_split(cmd);
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if matches!(tok, "-b" | "--cookie") {
            if let Some(val) = tokens.get(i + 1) {
                if !val.trim().is_empty() {
                    return Some(val.trim().to_owned());
                }
            }
            i += 2;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--cookie=") {
            if !val.trim().is_empty() {
                return Some(val.trim().to_owned());
            }
        }
        if matches!(tok, "-H" | "--header") {
            if let Some(hdr) = tokens.get(i + 1) {
                if let Some(val) = strip_cookie_prefix(hdr.trim()) {
                    return Some(val.trim().to_owned());
                }
            }
            i += 2;
            continue;
        }
        if let Some(hdr) = tok.strip_prefix("--header=") {
            if let Some(val) = strip_cookie_prefix(hdr.trim()) {
                return Some(val.trim().to_owned());
            }
        }
        i += 1;
    }
    None
}

fn shell_split(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(next) = chars.next() {
                    if !matches!(next, '\n' | '\r') {
                        cur.push(next);
                    }
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '\\' => {
                    if let Some(next) = chars.next() {
                        if !matches!(next, '\n' | '\r') {
                            cur.push(next);
                        }
                    }
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn normalize_cookie_header(raw: &str) -> Option<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for part in raw.split(';') {
        let part = part.trim();
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b'=' | b'"'))
            || !value
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b) && b != b';')
        {
            continue;
        }
        if let Some(existing) = entries.iter_mut().find(|(k, _)| k == name) {
            existing.1 = value.to_owned();
        } else {
            entries.push((name.to_owned(), value.to_owned()));
        }
    }
    if entries.is_empty() {
        return None;
    }
    Some(
        entries
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Merge HTTP `Set-Cookie` headers into an existing `Cookie` header string.
/// Returns `Some(updated)` only when at least one cookie value changed or was added/removed.
pub fn merge_set_cookies(current: &str, set_cookies: &[&str]) -> Option<String> {
    let mut jar: Vec<(String, String)> = current
        .split(';')
        .filter_map(|part| {
            let (k, v) = part.split_once('=')?;
            let k = k.trim();
            let v = v.trim();
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect();
    let mut changed = false;
    for raw in set_cookies {
        let mut attrs = raw.split(';');
        let Some(first) = attrs.next() else {
            continue;
        };
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b'=' | b'"'))
            || !value
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b) && b != b';')
        {
            continue;
        }
        let expired = attrs.any(|attr| {
            attr.split_once('=').is_some_and(|(ak, av)| {
                ak.trim().eq_ignore_ascii_case("max-age")
                    && av.trim().parse::<i64>().is_ok_and(|n| n <= 0)
            })
        });
        if expired {
            let before = jar.len();
            jar.retain(|(k, _)| k != name);
            if jar.len() != before {
                changed = true;
            }
        } else if let Some(slot) = jar.iter_mut().find(|(k, _)| k == name) {
            if slot.1 != value {
                slot.1 = value.to_owned();
                changed = true;
            }
        } else {
            jar.push((name.to_owned(), value.to_owned()));
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    Some(
        jar.into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserEngine {
    Gecko,
    Chromium,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserInfo {
    pub name: String,
    pub path: PathBuf,
    pub engine: BrowserEngine,
}

#[derive(Debug, Clone, Copy)]
enum SqliteReader {
    Cli,
    Python3,
    Python,
    #[cfg(windows)]
    PyLauncher,
}

// ponytail: reads isolated Gecko temp profile's cookies.sqlite via sqlite3 CLI or python stdlib;
// swap this helper to rusqlite (bundled) or dynamic mozsqlite3 load if bare Windows without python/sqlite3 needs Gecko.
fn find_sqlite_reader() -> Option<(SqliteReader, PathBuf)> {
    #[cfg(windows)]
    let cli_name = "sqlite3.exe";
    #[cfg(not(windows))]
    let cli_name = "sqlite3";
    if let Some(p) = find_in_path(cli_name.as_ref()) {
        return Some((SqliteReader::Cli, p));
    }
    #[cfg(not(windows))]
    {
        if let Some(p) = find_in_path("python3".as_ref()) {
            return Some((SqliteReader::Python3, p));
        }
        if let Some(p) = find_in_path("python".as_ref()) {
            return Some((SqliteReader::Python, p));
        }
    }
    #[cfg(windows)]
    {
        if let Some(p) = find_in_path("python3.exe".as_ref()) {
            return Some((SqliteReader::Python3, p));
        }
        if let Some(p) = find_in_path("python.exe".as_ref()) {
            return Some((SqliteReader::Python, p));
        }
        if let Some(p) = find_in_path("py.exe".as_ref()) {
            return Some((SqliteReader::PyLauncher, p));
        }
    }
    None
}

fn classify_engine(bin: &Path, hint: &str) -> Option<BrowserEngine> {
    let stem = bin
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(stem.as_str(), "flatpak" | "snap" | "env" | "sh" | "bash") {
        return None;
    }
    let full = bin.to_string_lossy().to_ascii_lowercase();
    let hint = hint.to_ascii_lowercase();
    // Exclude bare `/usr/bin/zen` unless identified by a desktop entry or `zen-browser` path.
    let is_gecko_bin = matches!(
        stem.as_str(),
        "zen-bin"
            | "zen-browser"
            | "firefox"
            | "firefox-bin"
            | "firefox-esr"
            | "firefox-developer-edition"
            | "firefox-nightly"
            | "librewolf"
            | "librewolf-bin"
            | "waterfox"
            | "waterfox-bin"
            | "floorp"
            | "floorp-bin"
            | "mullvad-browser"
            | "mullvadbrowser"
            | "firedragon"
            | "mercury"
            | "cachy-browser"
            | "icecat"
            | "abrowser"
    ) || (stem == "zen"
        && (full.contains("zen-browser")
            || full.contains("zen browser")
            || hint.contains("zen.desktop")
            || hint.contains("zen browser")));
    if is_gecko_bin {
        return Some(BrowserEngine::Gecko);
    }
    let is_chromium_bin = matches!(
        stem.as_str(),
        "brave"
            | "brave-browser"
            | "brave-browser-stable"
            | "brave-browser-beta"
            | "brave-browser-nightly"
            | "chrome"
            | "google-chrome"
            | "google-chrome-stable"
            | "google-chrome-beta"
            | "google-chrome-unstable"
            | "chromium"
            | "chromium-browser"
            | "msedge"
            | "microsoft-edge"
            | "microsoft-edge-stable"
            | "vivaldi"
            | "vivaldi-stable"
            | "vivaldi-bin"
            | "opera"
            | "thorium"
            | "thorium-browser"
            | "helium"
            | "ungoogled-chromium"
            | "cromite"
            | "iridium"
    );
    if is_chromium_bin {
        return Some(BrowserEngine::Chromium);
    }
    None
}

fn friendly_name(bin: &Path, desktop_name: Option<&str>) -> String {
    if let Some(name) = desktop_name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    let stem = bin
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Browser")
        .to_ascii_lowercase();
    match stem.as_str() {
        s if s.starts_with("zen") => "Zen Browser",
        s if s.starts_with("firefox") => "Firefox",
        s if s.starts_with("librewolf") => "LibreWolf",
        s if s.starts_with("waterfox") => "Waterfox",
        s if s.starts_with("floorp") => "Floorp",
        s if s.starts_with("mullvad") => "Mullvad Browser",
        s if s.starts_with("firedragon") => "FireDragon",
        s if s.starts_with("cachy-browser") => "Cachy Browser",
        s if s.starts_with("brave") => "Brave",
        s if s.contains("chrome") => "Chrome",
        s if s.starts_with("chromium") => "Chromium",
        s if s.contains("edge") => "Edge",
        s if s.starts_with("vivaldi") => "Vivaldi",
        s if s.starts_with("opera") => "Opera",
        s if s.starts_with("thorium") => "Thorium",
        _ => "Browser",
    }
    .to_owned()
}

fn resolve_command_path(raw: &str) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    if path.components().count() > 1 {
        is_executable(&path).then_some(path)
    } else {
        find_in_path(path.as_os_str())
    }
}

fn make_browser(
    bin: PathBuf,
    hint: &str,
    name: Option<&str>,
    allow_gecko: bool,
) -> Option<BrowserInfo> {
    let engine = classify_engine(&bin, hint)?;
    if engine == BrowserEngine::Gecko && !allow_gecko {
        return None;
    }
    Some(BrowserInfo {
        name: friendly_name(&bin, name),
        path: bin,
        engine,
    })
}

/// Locate the preferred browser for isolated sign-in:
/// 1. `RELOC_BROWSER` override,
/// 2. the user's OS default HTTPS browser (Zen, Firefox, LibreWolf, Brave, Chrome, Edge, ...),
/// 3. installed Gecko then Chromium fallback.
pub fn find_browser() -> Option<BrowserInfo> {
    let allow_gecko = find_sqlite_reader().is_some();
    if let Some(custom) = env::var_os("RELOC_BROWSER") {
        let raw = custom.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let bin = resolve_command_path(trimmed)?;
            return make_browser(bin, trimmed, None, allow_gecko);
        }
    }
    if let Some(default) = find_os_default_browser(allow_gecko) {
        return Some(default);
    }
    if allow_gecko {
        if let Some(gecko) = find_gecko_fallback() {
            return Some(gecko);
        }
    }
    find_chromium_fallback()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_os_default_browser(allow_gecko: bool) -> Option<BrowserInfo> {
    if let Some(desktop_id) = default_https_desktop_id() {
        if let Some(content) = read_desktop_entry(&desktop_id) {
            let (name, exec) = parse_desktop_entry(&content);
            if let Some(cmd) = exec.as_deref().and_then(parse_desktop_exec) {
                if let Some(bin) = resolve_command_path(&cmd) {
                    let hint = format!("{desktop_id} {}", name.as_deref().unwrap_or(""));
                    if let Some(info) = make_browser(bin, &hint, name.as_deref(), allow_gecko) {
                        return Some(info);
                    }
                }
            }
        }
    }
    if let Ok(browser_env) = env::var("BROWSER") {
        for entry in browser_env.split(':') {
            let token = entry.split_whitespace().next().unwrap_or("");
            if let Some(bin) = resolve_command_path(token) {
                if let Some(info) = make_browser(bin, token, None, allow_gecko) {
                    return Some(info);
                }
            }
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_https_desktop_id() -> Option<String> {
    let mut files = Vec::new();
    let desktops: Vec<String> = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let home = env::var_os("HOME").map(PathBuf::from);
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));

    let push_dir = |out: &mut Vec<PathBuf>, dir: PathBuf| {
        for d in &desktops {
            out.push(dir.join(format!("{d}-mimeapps.list")));
        }
        out.push(dir.join("mimeapps.list"));
    };
    if let Some(cfg) = config_home {
        push_dir(&mut files, cfg);
    }
    push_dir(&mut files, PathBuf::from("/etc/xdg"));
    if let Some(data) = data_home {
        push_dir(&mut files, data.join("applications"));
    }
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for dir in data_dirs.split(':').filter(|s| !s.is_empty()) {
        push_dir(&mut files, PathBuf::from(dir).join("applications"));
    }
    for path in files {
        if let Ok(content) = fs::read_to_string(&path) {
            if let Some(id) = parse_mimeapps_default(&content) {
                return Some(id);
            }
        }
    }
    for (prog, args) in [
        (
            "xdg-mime",
            &["query", "default", "x-scheme-handler/https"][..],
        ),
        ("xdg-settings", &["get", "default-web-browser"][..]),
    ] {
        if let Some(bin) = find_in_path(prog.as_ref()) {
            if let Ok(out) = Command::new(bin)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    if id.ends_with(".desktop") && !id.contains('/') && !id.contains('\n') {
                        return Some(id);
                    }
                }
            }
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read_desktop_entry(desktop_id: &str) -> Option<String> {
    if !desktop_id.ends_with(".desktop") || desktop_id.contains('/') || desktop_id.contains("..") {
        return None;
    }
    let mut dirs = Vec::new();
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(data) = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
    {
        dirs.push(data.join("applications"));
    }
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for dir in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));
    for dir in dirs {
        if let Ok(text) = fs::read_to_string(dir.join(desktop_id)) {
            return Some(text);
        }
    }
    None
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn parse_mimeapps_default(content: &str) -> Option<String> {
    let mut in_defaults = false;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_defaults = line == "[Default Applications]";
            continue;
        }
        if !in_defaults {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if matches!(
                key.trim(),
                "x-scheme-handler/https" | "x-scheme-handler/http"
            ) {
                if let Some(first) = value
                    .split(';')
                    .map(str::trim)
                    .find(|s| s.ends_with(".desktop") && !s.contains('/'))
                {
                    return Some(first.to_owned());
                }
            }
        }
    }
    None
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn parse_desktop_entry(content: &str) -> (Option<String>, Option<String>) {
    let mut in_main = false;
    let mut name = None;
    let mut exec = None;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_main {
                break;
            }
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Name" if name.is_none() => name = Some(v.trim().to_owned()),
                "Exec" if exec.is_none() => exec = Some(v.trim().to_owned()),
                _ => (),
            }
        }
    }
    (name, exec)
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn parse_desktop_exec(exec: &str) -> Option<String> {
    let tokens = shell_split(exec);
    let mut iter = tokens.into_iter().peekable();
    if iter
        .peek()
        .is_some_and(|t| t == "env" || t.ends_with("/env"))
    {
        iter.next();
        while iter
            .peek()
            .is_some_and(|t| t.starts_with('-') || (t.contains('=') && !t.starts_with('/')))
        {
            iter.next();
        }
    }
    let first = iter.next()?;
    (!first.is_empty() && !first.starts_with('%')).then_some(first)
}

#[cfg(target_os = "macos")]
fn find_os_default_browser(_allow_gecko: bool) -> Option<BrowserInfo> {
    // ponytail: query LaunchServices default HTTPS handler if macOS support expands.
    None
}

#[cfg(windows)]
fn find_os_default_browser(allow_gecko: bool) -> Option<BrowserInfo> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let reg_query = |key: &str, args: &[&str]| -> Option<String> {
        let out = Command::new("reg.exe")
            .arg("query")
            .arg(key)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let choice = reg_query(
        r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        &["/v", "ProgId"],
    )?;
    let prog_id = choice.lines().find_map(|line| {
        let idx = line.find("REG_SZ")?;
        let val = line[idx + 6..].trim();
        (!val.is_empty()).then(|| val.to_owned())
    })?;
    let cmd_out = reg_query(&format!(r"HKCR\{prog_id}\shell\open\command"), &["/ve"])?;
    let cmd_line = cmd_out.lines().find_map(|line| {
        let idx = line.find("REG_SZ").or_else(|| line.find("REG_EXPAND_SZ"))?;
        let rest = line[idx..].split_once(char::is_whitespace)?.1.trim();
        (!rest.is_empty()).then(|| rest.to_owned())
    })?;
    let exe = if let Some(quoted) = cmd_line.strip_prefix('"') {
        quoted.split_once('"')?.0
    } else {
        cmd_line.split_whitespace().next()?
    };
    let path = PathBuf::from(exe);
    if !is_executable(&path) {
        return None;
    }
    make_browser(path, &prog_id, None, allow_gecko)
}

fn find_gecko_fallback() -> Option<BrowserInfo> {
    #[cfg(not(windows))]
    {
        // Never probe bare `zen` on PATH: on Arch Linux `/usr/bin/zen` is an unrelated tool.
        const NAMES: &[&str] = &[
            "zen-browser",
            "firefox",
            "firefox-esr",
            "librewolf",
            "waterfox",
            "floorp",
            "mullvad-browser",
            "cachy-browser",
            "firedragon",
        ];
        for name in NAMES {
            if let Some(bin) = find_in_path(name.as_ref()) {
                if let Some(info) = make_browser(bin, name, None, true) {
                    return Some(info);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            const MAC_PATHS: &[(&str, &str)] = &[
                (
                    "/Applications/Zen Browser.app/Contents/MacOS/zen",
                    "Zen Browser",
                ),
                (
                    "/Applications/Firefox.app/Contents/MacOS/firefox",
                    "Firefox",
                ),
                (
                    "/Applications/LibreWolf.app/Contents/MacOS/librewolf",
                    "LibreWolf",
                ),
                (
                    "/Applications/Waterfox.app/Contents/MacOS/waterfox",
                    "Waterfox",
                ),
                ("/Applications/Floorp.app/Contents/MacOS/floorp", "Floorp"),
            ];
            for (path, label) in MAC_PATHS {
                let p = PathBuf::from(path);
                if is_executable(&p) {
                    return Some(BrowserInfo {
                        name: (*label).to_owned(),
                        path: p,
                        engine: BrowserEngine::Gecko,
                    });
                }
            }
        }
        None
    }
    #[cfg(windows)]
    {
        const NAMES: &[&str] = &[
            "zen.exe",
            "firefox.exe",
            "librewolf.exe",
            "waterfox.exe",
            "floorp.exe",
        ];
        for name in NAMES {
            if let Some(bin) = find_in_path(name.as_ref()) {
                if let Some(info) = make_browser(bin, name, None, true) {
                    return Some(info);
                }
            }
        }
        const SUBPATHS: &[(&str, &str)] = &[
            (r"Zen Browser\zen.exe", "Zen Browser"),
            (r"Mozilla Firefox\firefox.exe", "Firefox"),
            (r"LibreWolf\librewolf.exe", "LibreWolf"),
            (r"Waterfox\waterfox.exe", "Waterfox"),
            (r"Ablaze Floorp\floorp.exe", "Floorp"),
        ];
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(root) = env::var_os(var) {
                let root = PathBuf::from(root);
                for (sub, label) in SUBPATHS {
                    let candidate = root.join(sub);
                    if is_executable(&candidate) {
                        return Some(BrowserInfo {
                            name: (*label).to_owned(),
                            path: candidate,
                            engine: BrowserEngine::Gecko,
                        });
                    }
                }
            }
        }
        None
    }
}

fn find_chromium_fallback() -> Option<BrowserInfo> {
    #[cfg(not(windows))]
    {
        const NAMES: &[&str] = &[
            "brave",
            "brave-browser",
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "microsoft-edge-stable",
            "vivaldi",
            "vivaldi-stable",
            "opera",
            "thorium-browser",
        ];
        for name in NAMES {
            if let Some(bin) = find_in_path(name.as_ref()) {
                if let Some(info) = make_browser(bin, name, None, false) {
                    return Some(info);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            const MAC_PATHS: &[(&str, &str)] = &[
                (
                    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
                    "Brave",
                ),
                (
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                    "Chrome",
                ),
                (
                    "/Applications/Chromium.app/Contents/MacOS/Chromium",
                    "Chromium",
                ),
                (
                    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                    "Edge",
                ),
                (
                    "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
                    "Vivaldi",
                ),
            ];
            for (path, label) in MAC_PATHS {
                let p = PathBuf::from(path);
                if is_executable(&p) {
                    return Some(BrowserInfo {
                        name: (*label).to_owned(),
                        path: p,
                        engine: BrowserEngine::Chromium,
                    });
                }
            }
        }
        None
    }
    #[cfg(windows)]
    {
        const NAMES: &[&str] = &[
            "msedge.exe",
            "chrome.exe",
            "brave.exe",
            "chromium.exe",
            "vivaldi.exe",
        ];
        for name in NAMES {
            if let Some(bin) = find_in_path(name.as_ref()) {
                if let Some(info) = make_browser(bin, name, None, false) {
                    return Some(info);
                }
            }
        }
        const SUBPATHS: &[(&str, &str)] = &[
            (
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
                "Brave",
            ),
            (r"Google\Chrome\Application\chrome.exe", "Chrome"),
            (r"Microsoft\Edge\Application\msedge.exe", "Edge"),
            (r"Chromium\Application\chrome.exe", "Chromium"),
            (r"Vivaldi\Application\vivaldi.exe", "Vivaldi"),
        ];
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(root) = env::var_os(var) {
                let root = PathBuf::from(root);
                for (sub, label) in SUBPATHS {
                    let candidate = root.join(sub);
                    if is_executable(&candidate) {
                        return Some(BrowserInfo {
                            name: (*label).to_owned(),
                            path: candidate,
                            engine: BrowserEngine::Chromium,
                        });
                    }
                }
            }
        }
        None
    }
}

fn find_in_path(name: &std::ffi::OsStr) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(windows))]
    #[cfg(not(unix))]
    {
        true
    }
    #[cfg(windows)]
    {
        true
    }
}

struct ChildGuard {
    child: Child,
    port: Option<u16>,
    browser_ws_path: Option<String>,
    _profile: TempDir,
}

impl ChildGuard {
    fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let (Some(port), Some(path)) = (self.port, self.browser_ws_path.as_deref()) {
            if let Ok(mut ws) = WsClient::connect(port, path) {
                let dummy = AtomicBool::new(false);
                let _ = ws.call(
                    "Browser.close",
                    json!({}),
                    &dummy,
                    Duration::from_millis(600),
                );
            }
            let grace = Instant::now() + Duration::from_millis(1200);
            while Instant::now() < grace {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        #[cfg(unix)]
        {
            if let Ok(pid) = i32::try_from(self.child.id()) {
                // SAFETY: pid belongs to our live child process not yet reaped by wait().
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
            let term_grace = Instant::now() + Duration::from_millis(500);
            while Instant::now() < term_grace {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(40));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Launch an isolated browser window directly to Google's YouTube Music login page,
/// wait until the user completes sign-in and `verify` confirms an active account,
/// then close the window and wipe the temporary profile.
fn new_isolated_profile() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("reloc-login-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().map_err(|_| STORAGE)
}

pub fn login_in_browser(
    mut on_status: impl FnMut(&str),
    cancel: &AtomicBool,
    mut verify: impl FnMut(&mut WebSession) -> Result<()>,
) -> Result<WebSession> {
    check_cancel(cancel)?;
    let browser = find_browser().ok_or(MusicError::Other(
        "No supported browser found (or install sqlite3/python3 for Firefox/Zen). Set RELOC_BROWSER or press C to paste cookie.",
    ))?;
    match browser.engine {
        BrowserEngine::Gecko => login_in_gecko(&browser, &mut on_status, cancel, &mut verify),
        BrowserEngine::Chromium => login_in_chromium(&browser, &mut on_status, cancel, &mut verify),
    }
}

fn login_in_gecko(
    browser: &BrowserInfo,
    on_status: &mut impl FnMut(&str),
    cancel: &AtomicBool,
    verify: &mut impl FnMut(&mut WebSession) -> Result<()>,
) -> Result<WebSession> {
    let reader = find_sqlite_reader().ok_or(MusicError::Other(
        "Install sqlite3 or python3 to read isolated Firefox/Zen login cookies, or press C to paste cookie.",
    ))?;
    let profile = new_isolated_profile()?;
    let profile_path = profile.path().to_path_buf();

    // Suppress only first-run welcome prompts inside our temporary profile.
    let user_js = concat!(
        "user_pref(\"browser.shell.checkDefaultBrowser\", false);\n",
        "user_pref(\"browser.aboutwelcome.enabled\", false);\n",
        "user_pref(\"browser.startup.homepage_override.mstone\", \"ignore\");\n",
        "user_pref(\"toolkit.telemetry.reportingpolicy.firstRun\", false);\n",
        "user_pref(\"datareporting.policy.dataSubmissionPolicyBypassNotification\", true);\n",
        "user_pref(\"zen.welcome-screen.seen\", true);\n",
    );
    let _ = fs::write(profile_path.join("user.js"), user_js);

    let mut cmd = Command::new(&browser.path);
    cmd.arg("--no-remote")
        .arg("--profile")
        .arg(&profile_path)
        .arg("--new-window")
        .arg(LOGIN_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl(PR_SET_PDEATHSIG, SIGTERM) is async-signal-safe and takes no pointers.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }

    on_status(&format!(
        "Opening {} for YouTube Music sign-in...",
        browser.name
    ));
    let child = cmd.spawn().map_err(|_| {
        MusicError::Other("Could not start browser for sign-in. Press C to paste cookie instead.")
    })?;
    let mut guard = ChildGuard {
        child,
        port: None,
        browser_ws_path: None,
        _profile: profile,
    };

    on_status(&format!(
        "Sign in to Google in {}. Auto-continues after login (Esc cancels).",
        browser.name
    ));
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    let mut last_sig: Option<(u64, u128, u64, u128)> = None;
    let mut settled = false;

    let try_capture = |on_status: &mut dyn FnMut(&str),
                       verify: &mut dyn FnMut(&mut WebSession) -> Result<()>,
                       settled: &mut bool,
                       allow_settle: bool|
     -> Result<Option<WebSession>> {
        let Some(mut cookie) = read_gecko_cookies(&profile_path, &reader) else {
            return Ok(None);
        };
        if sapisid_from(&cookie).is_none() {
            return Ok(None);
        }
        if allow_settle && !*settled {
            *settled = true;
            on_status("YouTube Music session detected — settling cookies...");
            sleep_cancelable(SETTLE_DELAY, cancel)?;
            if let Some(fresh) = read_gecko_cookies(&profile_path, &reader) {
                if sapisid_from(&fresh).is_some() {
                    cookie = fresh;
                }
            }
        }
        on_status("Verifying YouTube Music account...");
        let mut candidate = WebSession {
            cookie,
            visitor_data: None,
            data_sync_id: None,
            page_id: None,
            auth_user: "0".into(),
            client_version: None,
        };
        if verify(&mut candidate).is_ok() {
            return Ok(Some(candidate));
        }
        Ok(None)
    };

    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err(MusicError::Other(
                "Browser sign-in timed out. Press Enter to try again.",
            ));
        }
        let sig = gecko_cookie_sig(&profile_path);
        if sig.is_some() && sig != last_sig {
            last_sig = sig;
            if let Some(session) = try_capture(on_status, verify, &mut settled, true)? {
                return Ok(session);
            }
        }
        if guard.exited() {
            // Final check after shutdown in case Gecko checkpointed WAL on window close.
            if let Some(session) = try_capture(on_status, verify, &mut settled, false)? {
                return Ok(session);
            }
            return Err(MusicError::Other(
                "Sign-in window closed before completing login. Press Enter to retry.",
            ));
        }
        sleep_cancelable(Duration::from_millis(350), cancel)?;
    }
}

fn gecko_cookie_sig(profile_path: &Path) -> Option<(u64, u128, u64, u128)> {
    let stat = |name: &str| -> Option<(u64, u128)> {
        let m = fs::metadata(profile_path.join(name)).ok()?;
        let ts = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Some((m.len(), ts))
    };
    let (dl, dt) = stat("cookies.sqlite")?;
    let (wl, wt) = stat("cookies.sqlite-wal").unwrap_or((0, 0));
    ((dl > 0) || (wl > 0)).then_some((dl, dt, wl, wt))
}

fn read_gecko_cookies(profile_path: &Path, reader: &(SqliteReader, PathBuf)) -> Option<String> {
    let db_src = profile_path.join("cookies.sqlite");
    if !db_src.is_file() {
        return None;
    }
    // Snapshot inside the owner-only `0700` temp profile so cookies never touch a shared folder.
    let snap = tempfile::Builder::new()
        .prefix(".snap-")
        .tempdir_in(profile_path)
        .ok()?;
    let snap_db = snap.path().join("cookies.sqlite");
    fs::copy(&db_src, &snap_db).ok()?;
    for side in ["cookies.sqlite-wal", "cookies.sqlite-shm"] {
        let src = profile_path.join(side);
        if src.is_file() {
            let _ = fs::copy(&src, snap.path().join(side));
        }
    }
    const SQL: &str = "SELECT hex(host), hex(name), hex(value), expiry FROM moz_cookies WHERE host IN ('music.youtube.com', '.youtube.com', 'youtube.com');";
    let mut cmd = Command::new(&reader.1);
    match reader.0 {
        SqliteReader::Cli => {
            cmd.args(["-batch", "-noheader", "-separator", "|"])
                .arg(&snap_db)
                .arg(SQL);
        }
        SqliteReader::Python3 | SqliteReader::Python => {
            cmd.args(["-c", PY_SQLITE_SCRIPT]).arg(&snap_db);
        }
        #[cfg(windows)]
        SqliteReader::PyLauncher => {
            cmd.args(["-3", "-c", PY_SQLITE_SCRIPT]).arg(&snap_db);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    hex_rows_to_cookie_header(text, now_secs)
}

const PY_SQLITE_SCRIPT: &str = concat!(
    "import sqlite3,sys;",
    "c=sqlite3.connect(sys.argv[1]);",
    "q=\"SELECT hex(host),hex(name),hex(value),expiry FROM moz_cookies WHERE host IN ('music.youtube.com','.youtube.com','youtube.com')\";",
    "print('\\n'.join(f'{h}|{n}|{v}|{e}' for h,n,v,e in c.execute(q)));",
    "c.close()"
);

fn decode_hex_ascii(hex: &str) -> Option<String> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    String::from_utf8(out).ok()
}

fn hex_rows_to_cookie_header(rows: &str, now_secs: u64) -> Option<String> {
    let mut ordered: Vec<(bool, String, String)> = Vec::new();
    for line in rows.lines() {
        let mut cols = line.split('|');
        let (Some(h), Some(n), Some(v), Some(e)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let (Some(host), Some(name), Some(value)) = (
            decode_hex_ascii(h),
            decode_hex_ascii(n),
            decode_hex_ascii(v),
        ) else {
            continue;
        };
        if !cookie_domain_matches(&host) {
            continue;
        }
        if let Ok(raw_exp) = e.trim().parse::<u64>() {
            let exp = if raw_exp > 10_000_000_000 {
                raw_exp / 1000
            } else {
                raw_exp
            };
            if exp > 0 && exp <= now_secs {
                continue;
            }
        }
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b'=' | b'"'))
            || !value
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b) && b != b';')
        {
            continue;
        }
        let exact = host.eq_ignore_ascii_case("music.youtube.com");
        ordered.push((exact, name, value));
    }
    ordered.sort_by_key(|(exact, _, _)| !*exact);
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for (_, name, value) in ordered {
        if seen.insert(name.clone()) {
            parts.push(format!("{name}={value}"));
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn login_in_chromium(
    browser: &BrowserInfo,
    on_status: &mut impl FnMut(&str),
    cancel: &AtomicBool,
    verify: &mut impl FnMut(&mut WebSession) -> Result<()>,
) -> Result<WebSession> {
    let profile = new_isolated_profile()?;
    let profile_path = profile.path().to_path_buf();

    let mut cmd = Command::new(&browser.path);
    cmd.arg(format!("--user-data-dir={}", profile_path.display()))
        .arg("--remote-debugging-port=0")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-sync")
        .arg("--disable-default-apps")
        .arg("--window-size=540,760")
        .arg(format!("--app={LOGIN_URL}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl(PR_SET_PDEATHSIG, SIGTERM) is async-signal-safe and takes no pointers.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }

    on_status(&format!(
        "Opening {} for YouTube Music sign-in...",
        browser.name
    ));
    let child = cmd.spawn().map_err(|_| {
        MusicError::Other("Could not start browser for sign-in. Press C to paste cookie instead.")
    })?;
    let mut guard = ChildGuard {
        child,
        port: None,
        browser_ws_path: None,
        _profile: profile,
    };

    let (port, browser_ws) = wait_devtools_port(&mut guard, &profile_path, cancel)?;
    guard.port = Some(port);
    guard.browser_ws_path = Some(browser_ws);
    on_status(&format!(
        "Sign in to Google in {}. Auto-continues after login (Esc cancels).",
        browser.name
    ));

    let deadline = Instant::now() + LOGIN_TIMEOUT;
    let mut settled = false;
    let mut saw_music = false;
    let mut empty_list_streak = 0u32;

    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err(MusicError::Other(
                "Browser sign-in timed out. Press Enter to try again.",
            ));
        }

        let targets = match http_get_json(port, "/json/list") {
            Ok(list) => list,
            Err(_) => {
                if guard.exited() {
                    return Err(MusicError::Other(
                        "Sign-in window closed before completing login. Press Enter to retry.",
                    ));
                }
                sleep_cancelable(Duration::from_millis(200), cancel)?;
                continue;
            }
        };

        let pages: Vec<&Value> = targets
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"].as_str() == Some("page"))
            .collect();

        if pages.is_empty() {
            empty_list_streak += 1;
            if guard.exited() || empty_list_streak >= 10 {
                return Err(MusicError::Other(
                    "Sign-in window closed before completing login. Press Enter to retry.",
                ));
            }
        } else {
            empty_list_streak = 0;
        }

        if let Some(ws_path) = pages.iter().find_map(|p| {
            let url = p["url"].as_str()?;
            if is_music_origin_ready(url) {
                parse_loopback_ws_path(p["webSocketDebuggerUrl"].as_str()?, port)
            } else {
                None
            }
        }) {
            if !saw_music {
                saw_music = true;
                on_status("YouTube Music loaded — checking account session...");
            }
            if let Ok(Some(mut candidate)) =
                capture_page_session(port, &ws_path, cancel, &mut settled)
            {
                on_status("Verifying YouTube Music account...");
                if verify(&mut candidate).is_ok() {
                    return Ok(candidate);
                }
            }
        }

        sleep_cancelable(Duration::from_millis(350), cancel)?;
    }
}

fn is_music_origin_ready(url: &str) -> bool {
    url.starts_with("https://music.youtube.com/") && !url.contains("/channel_switcher")
}

fn sleep_cancelable(dur: Duration, cancel: &AtomicBool) -> Result<()> {
    let end = Instant::now() + dur;
    while Instant::now() < end {
        check_cancel(cancel)?;
        let left = end.saturating_duration_since(Instant::now());
        thread::sleep(left.min(Duration::from_millis(80)));
    }
    check_cancel(cancel)
}

fn wait_devtools_port(
    guard: &mut ChildGuard,
    profile_path: &Path,
    cancel: &AtomicBool,
) -> Result<(u16, String)> {
    let active = profile_path.join("DevToolsActivePort");
    let deadline = Instant::now() + DEVTOOLS_BOOT_TIMEOUT;
    while Instant::now() < deadline {
        check_cancel(cancel)?;
        if let Ok(content) = fs::read_to_string(&active) {
            let mut lines = content.lines();
            if let (Some(port_line), Some(ws_line)) = (lines.next(), lines.next()) {
                if let Ok(port) = port_line.trim().parse::<u16>() {
                    let ws_path = ws_line.trim();
                    if port > 0 && ws_path.starts_with('/') {
                        return Ok((port, ws_path.to_owned()));
                    }
                }
            }
        }
        if guard.exited() {
            return Err(MusicError::Other(
                "Browser exited before login started. Press C to paste cookie instead.",
            ));
        }
        thread::sleep(Duration::from_millis(80));
    }
    Err(MusicError::Other(
        "Browser login did not expose DevTools port in time. Press C to paste cookie instead.",
    ))
}

fn capture_page_session(
    port: u16,
    ws_path: &str,
    cancel: &AtomicBool,
    settled: &mut bool,
) -> io::Result<Option<WebSession>> {
    let mut ws = WsClient::connect(port, ws_path)?;
    let Some(mut cfg) = probe_ytcfg(&mut ws, cancel)? else {
        return Ok(None);
    };
    if cfg["loggedIn"].as_bool() != Some(true) {
        return Ok(None);
    }
    if !*settled {
        *settled = true;
        if sleep_cancelable(SETTLE_DELAY, cancel).is_err() {
            return Ok(None);
        }
        if let Ok(Some(fresh)) = probe_ytcfg(&mut ws, cancel) {
            if fresh["loggedIn"].as_bool() == Some(true) {
                cfg = fresh;
            }
        }
    }

    let cookies_val = ws.call(
        "Network.getCookies",
        json!({"urls": ["https://music.youtube.com/"]}),
        cancel,
        Duration::from_secs(3),
    )?;
    let mut cookie = cookies_to_header(&cookies_val["cookies"]);
    if cookie.as_deref().and_then(sapisid_from).is_none() {
        if let Ok(all) = ws.call(
            "Storage.getCookies",
            json!({}),
            cancel,
            Duration::from_secs(3),
        ) {
            cookie = cookies_to_header(&all["cookies"]);
        }
    }
    let Some(cookie) = cookie else {
        return Ok(None);
    };
    if sapisid_from(&cookie).is_none() {
        return Ok(None);
    }

    let page_id = clean_opt(cfg["pageId"].as_str());
    let data_sync_id = page_id
        .clone()
        .or_else(|| normalize_data_sync_id(cfg["dataSyncId"].as_str()));
    let auth_user = clean_opt(cfg["authUser"].as_str())
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_else(|| "0".into());

    Ok(Some(WebSession {
        cookie,
        visitor_data: clean_opt(cfg["visitorData"].as_str()),
        data_sync_id,
        page_id,
        auth_user,
        client_version: clean_opt(cfg["clientVersion"].as_str()),
    }))
}

fn probe_ytcfg(ws: &mut WsClient, cancel: &AtomicBool) -> io::Result<Option<Value>> {
    let res = ws.call(
        "Runtime.evaluate",
        json!({
            "expression": YTCFG_PROBE,
            "returnByValue": true,
            "awaitPromise": false,
        }),
        cancel,
        Duration::from_secs(3),
    )?;
    let val = &res["result"]["value"];
    Ok(val.is_object().then(|| val.clone()))
}

fn cookie_domain_matches(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    let d = d.strip_prefix('.').unwrap_or(&d);
    matches!(d, "music.youtube.com" | "youtube.com")
}

fn cookies_to_header(cookies: &Value) -> Option<String> {
    let arr = cookies.as_array()?;
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    // Prefer host-specific `music.youtube.com` cookies over `.youtube.com` on collision.
    let mut ordered: Vec<(bool, &str, &str)> = Vec::new();
    for c in arr {
        let Some(domain) = c["domain"].as_str() else {
            continue;
        };
        if !cookie_domain_matches(domain) {
            continue;
        }
        if let Some(exp) = c["expires"].as_f64() {
            // CDP uses -1 for session cookies.
            if exp > 0.0 && exp <= now_secs {
                continue;
            }
        }
        let Some(name) = c["name"].as_str() else {
            continue;
        };
        let Some(value) = c["value"].as_str() else {
            continue;
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b'=' | b'"'))
            || !value
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b) && b != b';')
        {
            continue;
        }
        let exact = domain.eq_ignore_ascii_case("music.youtube.com");
        ordered.push((exact, name, value));
    }
    ordered.sort_by_key(|(exact, _, _)| !*exact);
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for (_, name, value) in ordered {
        if seen.insert(name) {
            parts.push(format!("{name}={value}"));
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn parse_loopback_ws_path(url: &str, expected_port: u16) -> Option<String> {
    let rest = url.strip_prefix("ws://")?;
    let (authority, path_rest) = rest.split_once('/')?;
    let (host, port_str) = if let Some(inner) = authority.strip_prefix('[') {
        let (h, p) = inner.split_once("]:")?;
        (h, p)
    } else {
        authority.rsplit_once(':')?
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port != expected_port {
        return None;
    }
    let path = format!("/{path_rest}");
    valid_header_value(&path).then_some(path)
}

fn loopback_connect(port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

fn http_get_json(port: u16, path: &str) -> io::Result<Value> {
    let mut stream = loopback_connect(port, Duration::from_secs(2))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let split = loop {
        if let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break idx;
        }
        if raw.len() >= 16 * 1024 {
            return Err(io::Error::other("CDP HTTP header too large"));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        raw.extend_from_slice(&chunk[..n]);
    };
    let header = std::str::from_utf8(&raw[..split]).map_err(|_| io::Error::other("Bad header"))?;
    if !header.starts_with("HTTP/1.1 200") && !header.starts_with("HTTP/1.0 200") {
        return Err(io::Error::other("CDP HTTP status not 200"));
    }
    let content_length = header.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())
            .flatten()
    });
    let body_start = split + 4;
    if let Some(expected) = content_length {
        if expected > MAX_HTTP_BYTES {
            return Err(io::Error::other("CDP HTTP response too large"));
        }
        let total = body_start + expected;
        while raw.len() < total {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            let take = n.min(total - raw.len());
            raw.extend_from_slice(&chunk[..take]);
        }
        serde_json::from_slice(&raw[body_start..total])
            .map_err(|_| io::Error::other("Invalid CDP JSON"))
    } else {
        let rem = (MAX_HTTP_BYTES + 1).saturating_sub(raw.len() - body_start);
        stream.take(rem as u64).read_to_end(&mut raw)?;
        if raw.len() - body_start > MAX_HTTP_BYTES {
            return Err(io::Error::other("CDP HTTP response too large"));
        }
        serde_json::from_slice(&raw[body_start..]).map_err(|_| io::Error::other("Invalid CDP JSON"))
    }
}

struct WsClient {
    stream: TcpStream,
    buf: Vec<u8>,
    pos: usize,
    next_id: u64,
}

impl WsClient {
    fn connect(port: u16, path: &str) -> io::Result<Self> {
        let mut stream = loopback_connect(port, Duration::from_secs(2))?;
        let key_bytes = pseudo_nonce_16();
        let key = base64_encode(&key_bytes);
        write!(
            stream,
            "GET {path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        )?;
        stream.flush()?;

        let mut raw = Vec::with_capacity(512);
        let mut chunk = [0u8; 1024];
        let split = loop {
            if let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break idx;
            }
            if raw.len() >= 16 * 1024 {
                return Err(io::Error::other("WebSocket handshake header too large"));
            }
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            raw.extend_from_slice(&chunk[..n]);
        };

        let header = std::str::from_utf8(&raw[..split])
            .map_err(|_| io::Error::other("Invalid WebSocket handshake"))?;
        let mut lines = header.lines();
        let status = lines.next().unwrap_or("");
        if !status.starts_with("HTTP/1.1 101") {
            return Err(io::Error::other("WebSocket upgrade rejected"));
        }
        let expected_accept = base64_encode(&sha1(format!("{key}{WS_GUID}").as_bytes()));
        let accept_ok = lines.any(|line| {
            line.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("sec-websocket-accept") && v.trim() == expected_accept
            })
        });
        if !accept_ok {
            return Err(io::Error::other("WebSocket accept mismatch"));
        }

        stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        let leftover = raw[split + 4..].to_vec();
        Ok(Self {
            stream,
            buf: leftover,
            pos: 0,
            next_id: 1,
        })
    }

    fn call(
        &mut self,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> io::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"id": id, "method": method, "params": params}).to_string();
        self.send_frame(0x1, payload.as_bytes())?;
        let deadline = Instant::now() + timeout;
        loop {
            let Some(msg) = self.recv_text(cancel, deadline)? else {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            };
            let Ok(value) = serde_json::from_str::<Value>(&msg) else {
                continue;
            };
            if value["id"].as_u64() != Some(id) {
                continue;
            }
            if value.get("error").is_some() {
                return Err(io::Error::other("CDP command returned error"));
            }
            return Ok(value["result"].clone());
        }
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = pseudo_nonce_4();
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream.write_all(&frame)?;
        self.stream.flush()
    }

    fn read_exact_cancelable(
        &mut self,
        out: &mut [u8],
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> io::Result<()> {
        let mut filled = 0;
        while filled < out.len() {
            if self.pos < self.buf.len() {
                let avail = (self.buf.len() - self.pos).min(out.len() - filled);
                out[filled..filled + avail].copy_from_slice(&self.buf[self.pos..self.pos + avail]);
                self.pos += avail;
                filled += avail;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                continue;
            }
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => {
                    let take = n.min(out.len() - filled);
                    out[filled..filled + take].copy_from_slice(&tmp[..take]);
                    filled += take;
                    if take < n {
                        self.buf.extend_from_slice(&tmp[take..n]);
                        self.pos = 0;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn recv_text(&mut self, cancel: &AtomicBool, deadline: Instant) -> io::Result<Option<String>> {
        let mut message = Vec::new();
        let mut assembling = false;
        loop {
            let mut hdr = [0u8; 2];
            self.read_exact_cancelable(&mut hdr, cancel, deadline)?;
            let fin = hdr[0] & 0x80 != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = hdr[1] & 0x80 != 0;
            let len_code = hdr[1] & 0x7f;
            let len: usize = match len_code {
                0..=125 => usize::from(len_code),
                126 => {
                    let mut b = [0u8; 2];
                    self.read_exact_cancelable(&mut b, cancel, deadline)?;
                    usize::from(u16::from_be_bytes(b))
                }
                127 => {
                    let mut b = [0u8; 8];
                    self.read_exact_cancelable(&mut b, cancel, deadline)?;
                    usize::try_from(u64::from_be_bytes(b))
                        .map_err(|_| io::Error::other("WebSocket frame too large"))?
                }
                _ => unreachable!(),
            };
            if len > MAX_WS_BYTES || message.len().saturating_add(len) > MAX_WS_BYTES {
                return Err(io::Error::other("WebSocket message exceeds cap"));
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.read_exact_cancelable(&mut m, cancel, deadline)?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            self.read_exact_cancelable(&mut payload, cancel, deadline)?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            match opcode {
                0x8 => return Ok(None), // Close
                0x9 => {
                    let _ = self.send_frame(0xA, &payload); // Pong
                }
                0xA => (), // Pong
                0x1 => {
                    message = payload;
                    if fin {
                        let text = String::from_utf8(message)
                            .map_err(|_| io::Error::other("Invalid UTF-8 in WebSocket frame"))?;
                        return Ok(Some(text));
                    }
                    assembling = true;
                }
                0x0 if assembling => {
                    message.extend_from_slice(&payload);
                    if fin {
                        let text = String::from_utf8(message)
                            .map_err(|_| io::Error::other("Invalid UTF-8 in WebSocket frame"))?;
                        return Ok(Some(text));
                    }
                }
                _ => (),
            }
        }
    }
}

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn pseudo_nonce_16() -> [u8; 16] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let a = splitmix64(nanos ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let b = splitmix64(pid ^ seq.rotate_left(17) ^ a);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a.to_le_bytes());
    out[8..].copy_from_slice(&b.to_le_bytes());
    out
}

fn pseudo_nonce_4() -> [u8; 4] {
    let n = pseudo_nonce_16();
    [n[0], n[1], n[2], n[3]]
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Pure-Rust SHA-1 (RFC 3174) used solely for Google's `SAPISIDHASH` header
/// and RFC 6455 loopback WebSocket handshake verification.
pub fn sha1(message: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (message.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((message.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(message);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for block in padded.chunks_exact(64) {
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: [u8; 20]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_and_sapisidhash_match_rfc3174() {
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 6455 §1.3 handshake accept vector.
        let accept = base64_encode(&sha1(
            format!("dGhlIHNhbXBsZSBub25jZQ=={WS_GUID}").as_bytes(),
        ));
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

        let header = sapisid_hash("abc", 1700000000, MUSIC_ORIGIN);
        assert!(header.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(header.len(), "SAPISIDHASH 1700000000_".len() + 40);
    }

    #[test]
    fn sapisid_priority_and_data_sync_id_match_android() {
        assert_eq!(
            sapisid_from("__Secure-1PAPISID=one; __Secure-3PAPISID=three; SAPISID=plain")
                .as_deref(),
            Some("plain")
        );
        assert_eq!(
            sapisid_from("__Secure-1PAPISID=one; __Secure-3PAPISID=three").as_deref(),
            Some("three")
        );
        assert_eq!(
            sapisid_from("__Secure-1PAPISID=one").as_deref(),
            Some("one")
        );
        assert_eq!(
            normalize_data_sync_id(Some("first||second")).as_deref(),
            Some("second")
        );
        assert_eq!(
            normalize_data_sync_id(Some("only||")).as_deref(),
            Some("only")
        );
        assert_eq!(normalize_data_sync_id(Some("   ")), None);
    }

    #[test]
    fn extracts_cookie_from_raw_header_and_curl() {
        assert_eq!(
            extract_cookie_input("Cookie: SAPISID=abc; SID=xyz\r\n").as_deref(),
            Some("SAPISID=abc; SID=xyz")
        );
        let curl = "curl 'https://music.youtube.com/youtubei/v1/browse' \\\n  -H 'origin: https://music.youtube.com' \\\n  -H 'cookie: __Secure-3PAPISID=tok123; SID=s1'";
        assert_eq!(
            extract_cookie_input(curl).as_deref(),
            Some("__Secure-3PAPISID=tok123; SID=s1")
        );
        let curl_b = "curl \"https://music.youtube.com/\" -b \"SAPISID=aaa; HSID=bbb\"";
        assert_eq!(
            extract_cookie_input(curl_b).as_deref(),
            Some("SAPISID=aaa; HSID=bbb")
        );
        assert!(WebSession::from_cookie("SID=only_no_sapisid").is_err());
    }

    #[test]
    fn merges_rotated_set_cookie_and_ignores_unchanged() {
        assert_eq!(
            merge_set_cookies(
                "SAPISID=a; __Secure-3PSIDTS=old",
                &["__Secure-3PSIDTS=old; Path=/; Secure"]
            ),
            None
        );
        assert_eq!(
            merge_set_cookies(
                "SAPISID=a; __Secure-3PSIDTS=old; DROP=1",
                &[
                    "__Secure-3PSIDTS=new; Path=/; Secure; HttpOnly",
                    "NEWK=val; Path=/",
                    "DROP=; Max-Age=0; Path=/",
                ]
            )
            .as_deref(),
            Some("SAPISID=a; __Secure-3PSIDTS=new; NEWK=val")
        );
    }

    #[test]
    fn loopback_ws_validator_rejects_remote_and_wrong_port() {
        assert_eq!(
            parse_loopback_ws_path("ws://127.0.0.1:41234/devtools/page/ABC", 41234).as_deref(),
            Some("/devtools/page/ABC")
        );
        assert_eq!(
            parse_loopback_ws_path("ws://127.0.0.1:9999/devtools/page/ABC", 41234),
            None
        );
        assert_eq!(
            parse_loopback_ws_path("ws://evil.example:41234/devtools/page/ABC", 41234),
            None
        );
        assert_eq!(
            parse_loopback_ws_path("wss://127.0.0.1:41234/devtools/page/ABC", 41234),
            None
        );
    }

    #[test]
    fn capture_page_session_reads_ytcfg_and_cookies_over_loopback_ws() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut ws_key = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("sec-websocket-key") {
                        ws_key = v.trim().to_owned();
                    }
                }
            }
            let accept = base64_encode(&sha1(format!("{ws_key}{WS_GUID}").as_bytes()));
            write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .unwrap();
            stream.flush().unwrap();

            let read_client_frame = |r: &mut BufReader<TcpStream>| -> Value {
                let mut hdr = [0u8; 2];
                r.read_exact(&mut hdr).unwrap();
                assert_ne!(hdr[1] & 0x80, 0, "client frames must be masked");
                let len_code = hdr[1] & 0x7f;
                let len = match len_code {
                    0..=125 => usize::from(len_code),
                    126 => {
                        let mut b = [0u8; 2];
                        r.read_exact(&mut b).unwrap();
                        usize::from(u16::from_be_bytes(b))
                    }
                    _ => panic!("unexpected 64-bit test frame"),
                };
                let mut mask = [0u8; 4];
                r.read_exact(&mut mask).unwrap();
                let mut data = vec![0u8; len];
                r.read_exact(&mut data).unwrap();
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= mask[i & 3];
                }
                serde_json::from_slice(&data).unwrap()
            };
            let send_server_text = |s: &mut TcpStream, text: &str, split: bool| {
                let bytes = text.as_bytes();
                let write_part = |s: &mut TcpStream, first_byte: u8, part: &[u8]| {
                    s.write_all(&[first_byte]).unwrap();
                    if part.len() < 126 {
                        s.write_all(&[part.len() as u8]).unwrap();
                    } else {
                        s.write_all(&[126]).unwrap();
                        s.write_all(&(part.len() as u16).to_be_bytes()).unwrap();
                    }
                    s.write_all(part).unwrap();
                };
                if split && bytes.len() > 10 {
                    write_part(s, 0x01, &bytes[..10]);
                    write_part(s, 0x80, &bytes[10..]);
                } else {
                    write_part(s, 0x81, bytes);
                }
                s.flush().unwrap();
            };

            // 1. Runtime.evaluate (with unsolicited event before matching reply)
            let req1 = read_client_frame(&mut reader);
            assert_eq!(req1["method"], "Runtime.evaluate");
            send_server_text(
                &mut stream,
                r#"{"method":"Runtime.consoleAPICalled"}"#,
                false,
            );
            let cfg_reply = json!({
                "id": req1["id"],
                "result": {"result": {"value": {
                    "loggedIn": true,
                    "pageId": null,
                    "dataSyncId": "gaia||sync123",
                    "authUser": "1",
                    "visitorData": "Cgt2aXNpdG9y",
                    "clientVersion": "1.20261206.01.00"
                }}}
            })
            .to_string();
            send_server_text(&mut stream, &cfg_reply, true);

            // 2. Network.getCookies (prefers music.youtube.com over .youtube.com, skips expired)
            let req2 = read_client_frame(&mut reader);
            assert_eq!(req2["method"], "Network.getCookies");
            let cookie_reply = json!({
                "id": req2["id"],
                "result": {"cookies": [
                    {"domain": ".youtube.com", "name": "SAPISID", "value": "broad", "expires": -1},
                    {"domain": "music.youtube.com", "name": "SAPISID", "value": "exact-sid", "expires": -1},
                    {"domain": ".youtube.com", "name": "OLD", "value": "dead", "expires": 1},
                    {"domain": ".evil.com", "name": "LEAK", "value": "no", "expires": -1},
                    {"domain": ".youtube.com", "name": "__Secure-3PSIDTS", "value": "ts1", "expires": -1}
                ]}
            })
            .to_string();
            send_server_text(&mut stream, &cookie_reply, false);
        });

        let cancel = AtomicBool::new(false);
        let mut settled = true;
        let session = capture_page_session(port, "/devtools/page/TEST", &cancel, &mut settled)
            .unwrap()
            .unwrap();
        assert_eq!(session.data_sync_id.as_deref(), Some("sync123"));
        assert_eq!(session.auth_user, "1");
        assert_eq!(session.visitor_data.as_deref(), Some("Cgt2aXNpdG9y"));
        assert_eq!(session.client_version.as_deref(), Some("1.20261206.01.00"));
        assert!(session.cookie.contains("SAPISID=exact-sid"));
        assert!(session.cookie.contains("__Secure-3PSIDTS=ts1"));
        assert!(!session.cookie.contains("broad"));
        assert!(!session.cookie.contains("OLD=dead"));
        assert!(!session.cookie.contains("LEAK=no"));
        server.join().unwrap();
    }

    #[test]
    #[ignore = "launches local headless Chromium browser on about:blank"]
    fn live_cdp_handshake_against_local_chromium() {
        let browser = find_chromium_fallback()
            .expect("no Chromium browser found")
            .path;
        let profile = tempfile::Builder::new()
            .prefix("reloc-cdp-test-")
            .tempdir()
            .unwrap();
        let profile_path = profile.path().to_path_buf();
        let child = Command::new(&browser)
            .arg("--headless=new")
            .arg(format!("--user-data-dir={}", profile_path.display()))
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut guard = ChildGuard {
            child,
            port: None,
            browser_ws_path: None,
            _profile: profile,
        };
        let cancel = AtomicBool::new(false);
        let (port, browser_ws) = wait_devtools_port(&mut guard, &profile_path, &cancel).unwrap();
        guard.port = Some(port);
        guard.browser_ws_path = Some(browser_ws);
        let list = http_get_json(port, "/json/list").unwrap();
        let ws_path = list
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["type"] == "page")
            .and_then(|t| parse_loopback_ws_path(t["webSocketDebuggerUrl"].as_str()?, port))
            .unwrap();
        let mut ws = WsClient::connect(port, &ws_path).unwrap();
        let eval = ws
            .call(
                "Runtime.evaluate",
                json!({"expression": "40 + 2", "returnByValue": true}),
                &cancel,
                Duration::from_secs(3),
            )
            .unwrap();
        assert_eq!(eval["result"]["value"], 42);
    }

    #[test]
    fn parses_desktop_exec_mimeapps_and_classifies_engines() {
        let mime = "[Added Associations]\nx-scheme-handler/https=brave.desktop;\n\
                    [Default Applications]\nx-scheme-handler/https=zen.desktop;firefox.desktop;\n";
        assert_eq!(parse_mimeapps_default(mime).as_deref(), Some("zen.desktop"));

        let desktop = "[Desktop Entry]\nName=Zen Browser\nExec=/opt/zen-browser-bin/zen-bin %u\n\
                       [Desktop Action new-private-window]\nName=Private\nExec=/opt/zen-browser-bin/zen-bin --private-window %u\n";
        let (name, exec) = parse_desktop_entry(desktop);
        assert_eq!(name.as_deref(), Some("Zen Browser"));
        assert_eq!(
            parse_desktop_exec(exec.as_deref().unwrap()).as_deref(),
            Some("/opt/zen-browser-bin/zen-bin")
        );
        assert_eq!(
            parse_desktop_exec(r#"env MOZ_ENABLE_WAYLAND=1 "/opt/My Browser/firefox" %u"#)
                .as_deref(),
            Some("/opt/My Browser/firefox")
        );
        assert_eq!(
            classify_engine(Path::new("/opt/zen-browser-bin/zen-bin"), "zen.desktop"),
            Some(BrowserEngine::Gecko)
        );
        // Bare `/usr/bin/zen` without desktop hint must NOT be mistaken for Zen Browser.
        assert_eq!(classify_engine(Path::new("/usr/bin/zen"), "zen"), None);
        assert_eq!(
            classify_engine(Path::new("/usr/bin/firefox"), ""),
            Some(BrowserEngine::Gecko)
        );
        assert_eq!(
            classify_engine(Path::new("/usr/bin/brave"), ""),
            Some(BrowserEngine::Chromium)
        );
        assert_eq!(classify_engine(Path::new("/usr/bin/epiphany"), ""), None);
        assert_eq!(
            classify_engine(Path::new("/usr/bin/flatpak"), "zen.desktop"),
            None
        );
    }

    #[test]
    fn hex_cookie_rows_filter_expired_and_prefer_music_host() {
        let hex = |s: &str| s.bytes().map(|b| format!("{b:02X}")).collect::<String>();
        let rows = [
            format!(
                "{}|{}|{}|0",
                hex(".youtube.com"),
                hex("SAPISID"),
                hex("broad")
            ),
            format!(
                "{}|{}|{}|2000000000",
                hex("music.youtube.com"),
                hex("SAPISID"),
                hex("exact")
            ),
            format!("{}|{}|{}|100", hex(".youtube.com"), hex("OLD"), hex("dead")),
            format!("{}|{}|{}|0", hex(".evil.com"), hex("LEAK"), hex("no")),
            format!(
                "{}|{}|{}|2000000000000",
                hex(".youtube.com"),
                hex("SID"),
                hex("ms-ok")
            ),
        ]
        .join("\n");
        let hdr = hex_rows_to_cookie_header(&rows, 1_700_000_000).unwrap();
        assert!(hdr.contains("SAPISID=exact"));
        assert!(hdr.contains("SID=ms-ok"));
        assert!(!hdr.contains("broad"));
        assert!(!hdr.contains("OLD=dead"));
        assert!(!hdr.contains("LEAK=no"));
    }

    #[test]
    #[ignore = "launches local default Gecko browser headless to verify cookie snapshot"]
    fn live_gecko_default_browser_detects_and_reads_temp_cookies() {
        let info = find_browser().expect("expected default browser");
        assert_eq!(info.engine, BrowserEngine::Gecko, "got {info:?}");
        let reader = find_sqlite_reader().expect("expected sqlite3 or python3");
        let profile = new_isolated_profile().unwrap();
        let profile_path = profile.path().to_path_buf();
        let child = Command::new(&info.path)
            .args(["--headless", "--no-remote", "--profile"])
            .arg(&profile_path)
            .arg("https://music.youtube.com/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _guard = ChildGuard {
            child,
            port: None,
            browser_ws_path: None,
            _profile: profile,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Some(cookie) = read_gecko_cookies(&profile_path, &reader) {
                assert!(!cookie.is_empty());
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
        panic!("timed out reading temp Gecko cookies from {}", info.name);
    }
}
