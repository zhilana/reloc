//! Blocking YouTube Music catalog with direct browser sign-in (cookie + SAPISIDHASH)
//! and optional legacy Google OAuth device authorization.
//! Unlock only after a private account probe succeeds.

use chrono::Utc;
use directories::BaseDirs;
use reqwest::Url;
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

mod albums;
mod browser;
mod extra;
pub use browser::find_browser;
pub use extra::{RadioContext, core_song_key, primary_artist_key, rank_radio};

const SCOPE: &str = "https://www.googleapis.com/auth/youtube";
const SONGS_FILTER: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";
const SETUP: &str = "Enable YouTube Data API v3 and create a ‘TVs and Limited Input devices’ OAuth client. Import its JSON or set both RELOC_CLIENT_ID and RELOC_CLIENT_SECRET.";
const STORAGE: MusicError = MusicError::Other(
    "Cannot access private Reloc settings. Check the config directory, ownership and file permissions.",
);
const PROTOCOL: MusicError =
    MusicError::Other("Unexpected response from Google. Retry; update Reloc if this persists.");
const NETWORK: MusicError =
    MusicError::Other("Cannot reach Google or YouTube Music. Check the connection and retry.");
const LOCKED: MusicError = MusicError::Expired("Sign in to YouTube Music to access your music.");
const BAD_CODE: MusicError = MusicError::Expired(
    "The sign-in code or saved authorization expired or was revoked. Start a new sign-in.",
);
const REFUSED: MusicError = MusicError::Expired(
    "YouTube Music refused account access. Check the account and OAuth permissions, then sign in again.",
);
const SETTINGS_LIMIT: u64 = 256 * 1024;

type Result<T, E = MusicError> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy)]
pub enum MusicError {
    Expired(&'static str),
    Other(&'static str),
    Http {
        endpoint: &'static str,
        status: u16,
        issue: HttpIssue,
        wait: Option<u64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HttpIssue {
    InvalidArgument,
    Quota,
    Disabled,
    Rate,
    Access,
    Other,
}

impl MusicError {
    pub fn is_expired(&self) -> bool {
        matches!(self, Self::Expired(_) | Self::Http { status: 401, .. })
    }
}

impl fmt::Display for MusicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired(message) | Self::Other(message) => f.write_str(message),
            Self::Http {
                endpoint,
                status,
                issue,
                wait,
            } => {
                write!(f, "{endpoint}: HTTP {status}. ")?;
                match issue {
                    HttpIssue::Rate => if let Some(seconds) = wait {
                        write!(f, "Too many requests. Retry in {seconds}s.")
                    } else { f.write_str("Too many requests. Wait before trying again.") },
                    HttpIssue::Quota => f.write_str("Google Cloud project quota exceeded. Check quota; signing in again will not help."),
                    HttpIssue::Disabled => f.write_str("Enable YouTube Data API v3 in the same OAuth project, then retry."),
                    HttpIssue::Access if *status == 401 => f.write_str("Session rejected. Sign in again."),
                    HttpIssue::Access => f.write_str("Access denied. Check account permissions and OAuth project."),
                    _ if *status >= 500 => f.write_str("Google service error. Try again later."),
                    _ => f.write_str("Request rejected. Check OAuth project configuration."),
                }
            }
        }
    }
}
impl std::error::Error for MusicError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub duration_secs: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub count: Option<u32>,
    pub cover: Option<String>,
}

struct Credentials {
    id: String,
    secret: String,
}
struct Grant {
    access: String,
    refresh: String,
    expires: Instant,
}
enum Auth {
    Web(browser::WebSession),
    OAuth {
        client: Credentials,
        grant: Grant,
        data_api: bool,
    },
}

struct Session {
    auth: Auth,
}

impl Session {
    fn oauth(client: Credentials, grant: Grant, data_api: bool) -> Self {
        Self {
            auth: Auth::OAuth {
                client,
                grant,
                data_api,
            },
        }
    }

    fn web(web: browser::WebSession) -> Self {
        Self {
            auth: Auth::Web(web),
        }
    }

    fn is_web(&self) -> bool {
        matches!(self.auth, Auth::Web(_))
    }

    fn is_data_api(&self) -> bool {
        matches!(self.auth, Auth::OAuth { data_api: true, .. })
    }

    fn set_data_api(&mut self) {
        if let Auth::OAuth { data_api, .. } = &mut self.auth {
            *data_api = true;
        }
    }

    fn oauth_access(&self) -> Option<&str> {
        match &self.auth {
            Auth::OAuth { grant, .. } => Some(grant.access.as_str()),
            Auth::Web(_) => None,
        }
    }

    fn ytm_auth(&self) -> YtmAuth<'_> {
        match &self.auth {
            Auth::Web(web) => YtmAuth::Web(web),
            Auth::OAuth { grant, .. } => YtmAuth::Bearer(&grant.access),
        }
    }
}

enum YtmAuth<'a> {
    None,
    Bearer(&'a str),
    Web(&'a browser::WebSession),
}

struct YtmResponse {
    value: Value,
    set_cookies: Vec<String>,
}

pub struct Music {
    dir: Option<PathBuf>,
    wire: Wire,
    session: Option<Session>,
}

impl Music {
    pub fn new() -> Self {
        Self {
            dir: BaseDirs::new().map(|d| d.config_dir().join("reloc")),
            wire: Wire::new(),
            session: None,
        }
    }

    pub fn auth_label(&self) -> &'static str {
        match self.session.as_ref().map(|s| &s.auth) {
            Some(Auth::Web(_)) => "Browser cookie (web.json)",
            Some(Auth::OAuth { data_api: true, .. }) => "OAuth (Data API v3)",
            Some(Auth::OAuth {
                data_api: false, ..
            }) => "OAuth (WEB_REMIX)",
            None => "Signed out",
        }
    }

    fn dir(&self) -> Result<&Path> {
        let path = self.dir.as_deref().ok_or(STORAGE)?;
        private_dir(path)?;
        Ok(path)
    }

    pub fn import_client(&mut self, path: &Path) -> Result<()> {
        let data = read_json(path, false)?.ok_or(MusicError::Other(
            "Client JSON not found. Enter the path to the downloaded Google OAuth client.",
        ))?;
        let client = Credentials::from_json(&data)?;
        write_json(
            &self.dir()?.join("client.json"),
            &json!({"client_id":client.id, "client_secret":protect(&client.secret)?}),
        )
    }

    fn credentials(&self) -> Result<Credentials> {
        match (
            std::env::var("RELOC_CLIENT_ID"),
            std::env::var("RELOC_CLIENT_SECRET"),
        ) {
            (Ok(id), Ok(secret)) => Credentials::validated(id, secret),
            (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) => {
                let value = read_json(&self.dir()?.join("client.json"), true)?
                    .ok_or(MusicError::Other(SETUP))?;
                Credentials::from_json(&value)
            }
            _ => Err(MusicError::Other(SETUP)),
        }
    }

    fn save_refresh(&self, client: &Credentials, refresh: &str) -> Result<()> {
        write_json(
            &self.dir()?.join("oauth.json"),
            &json!({"client_id": client.id, "refresh_token": protect(refresh)?}),
        )
    }

    fn save_web(&self, web: &browser::WebSession) -> Result<()> {
        write_json(&self.dir()?.join("web.json"), &web.to_json()?)
    }

    fn remove_session_file(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.dir()?.join(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err(STORAGE),
        }
    }

    pub fn login_browser(
        &mut self,
        on_status: impl FnMut(&str),
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.session = None;
        check_cancel(cancel)?;
        let web = browser::login_in_browser(on_status, cancel, |candidate| {
            self.wire.verify_web(candidate)
        })?;
        check_cancel(cancel)?;
        self.save_web(&web)?;
        let _ = self.remove_session_file("oauth.json");
        self.session = Some(Session::web(web));
        Ok(())
    }

    pub fn login_cookie(&mut self, raw: &str) -> Result<()> {
        self.session = None;
        let mut web = browser::WebSession::from_cookie(raw)?;
        self.wire.verify_web(&mut web)?;
        self.save_web(&web)?;
        let _ = self.remove_session_file("oauth.json");
        self.session = Some(Session::web(web));
        Ok(())
    }

    pub fn restore(&mut self) -> Result<bool> {
        self.session = None;
        if let Some(saved) = read_json(&self.dir()?.join("web.json"), true)? {
            let mut web = browser::WebSession::from_json(&saved)?;
            let prev_cookie = web.cookie.clone();
            let prev_visitor = web.visitor_data.clone();
            self.wire.verify_web(&mut web)?;
            if web.cookie != prev_cookie || web.visitor_data != prev_visitor {
                let _ = self.save_web(&web);
            }
            self.session = Some(Session::web(web));
            return Ok(true);
        }
        let Some(saved) = read_json(&self.dir()?.join("oauth.json"), true)? else {
            return Ok(false);
        };
        self.restore_saved(self.credentials()?, saved)?;
        Ok(true)
    }

    fn restore_saved(&mut self, client: Credentials, saved: Value) -> Result<()> {
        if saved["client_id"].as_str() != Some(client.id.as_str()) {
            return Err(MusicError::Expired(
                "Session belongs to a different OAuth client. Sign in again.",
            ));
        }
        let refresh = unprotect(&saved["refresh_token"])?;
        if !opaque(&refresh) {
            return Err(BAD_CODE);
        }
        let grant = self.wire.refresh(&client, &refresh)?;
        // A rotated refresh token supersedes the old one even if the probe temporarily fails.
        if grant.refresh != refresh {
            self.save_refresh(&client, &grant.refresh)?;
        }
        let data_api = self.wire.verify(&grant.access)?;
        self.session = Some(Session::oauth(client, grant, data_api));
        Ok(())
    }

    pub fn login(
        &mut self,
        on_code: impl FnMut(String, String),
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.session = None;
        check_cancel(cancel)?;
        self.login_with(self.credentials()?, on_code, cancel)
    }

    fn login_with(
        &mut self,
        client: Credentials,
        mut on_code: impl FnMut(String, String),
        cancel: &AtomicBool,
    ) -> Result<()> {
        let data = self
            .wire
            .oauth(
                "device/code",
                &[("client_id", &client.id), ("scope", SCOPE)],
            )?
            .complete()?;
        let device = text(&data, "device_code")?;
        let code = text(&data, "user_code")?;
        let raw_url = data["verification_url"]
            .as_str()
            .or_else(|| data["verification_uri"].as_str())
            .ok_or(PROTOCOL)?;
        let url = Url::parse(raw_url).map_err(|_| PROTOCOL)?;
        let host = url.host_str().unwrap_or("");
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || !(matches!(host, "g.co" | "google.com" | "youtube.com")
                || host.ends_with(".google.com")
                || host.ends_with(".youtube.com"))
        {
            return Err(PROTOCOL);
        }
        let ttl = positive(&data, "expires_in")?.min(1800);
        let mut interval = if data.get("interval").is_some() {
            positive(&data, "interval")?
        } else {
            5
        };
        let deadline = Instant::now() + Duration::from_secs(ttl);
        check_cancel(cancel)?;
        on_code(url.to_string(), code.to_owned());
        let grant = loop {
            let wait_until =
                (Instant::now() + Duration::from_secs(interval.min(ttl))).min(deadline);
            loop {
                check_cancel(cancel)?;
                let left = wait_until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(Duration::from_millis(100)));
            }
            if Instant::now() >= deadline {
                return Err(BAD_CODE);
            }
            match self.wire.oauth(
                "token",
                &[
                    ("client_id", &client.id),
                    ("client_secret", &client.secret),
                    ("device_code", device),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
            )? {
                OAuthReply::Pending => (),
                OAuthReply::SlowDown => interval = interval.saturating_add(5),
                OAuthReply::Complete(data) => break Grant::parse(&data, None)?,
            }
        };
        check_cancel(cancel)?;
        let data_api = self.wire.verify(&grant.access)?;
        check_cancel(cancel)?;
        self.save_refresh(&client, &grant.refresh)?;
        let _ = self.remove_session_file("web.json");
        self.session = Some(Session::oauth(client, grant, data_api));
        Ok(())
    }

    pub fn logout(&mut self) -> Result<()> {
        self.session = None;
        let dir = self.dir()?;
        let mut failed = false;
        for file in ["web.json", "oauth.json"] {
            match fs::remove_file(dir.join(file)) {
                Ok(()) => (),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(_) => failed = true,
            }
        }
        if failed {
            Err(MusicError::Other(
                "Locked, but could not remove saved session file. Fix permissions and remove web.json/oauth.json before restarting.",
            ))
        } else {
            Ok(())
        }
    }

    fn authorized<T>(&mut self, request: impl FnOnce(&Wire, &Session) -> Result<T>) -> Result<T> {
        let result = (|| {
            let need_refresh = match &self.session.as_ref().ok_or(LOCKED)?.auth {
                Auth::OAuth { grant, .. } => {
                    grant.expires.saturating_duration_since(Instant::now())
                        <= Duration::from_secs(60)
                }
                Auth::Web(_) => false,
            };
            if need_refresh {
                if let Some(Session {
                    auth: Auth::OAuth { client, grant, .. },
                }) = self.session.as_ref()
                {
                    let refreshed = self.wire.refresh(client, &grant.refresh)?;
                    if refreshed.refresh != grant.refresh {
                        self.save_refresh(client, &refreshed.refresh)?;
                    }
                    if let Some(Session {
                        auth: Auth::OAuth { grant, .. },
                    }) = self.session.as_mut()
                    {
                        *grant = refreshed;
                    }
                }
            }
            request(&self.wire, self.session.as_ref().ok_or(LOCKED)?)
        })();
        if result.as_ref().is_err_and(|e| e.is_expired()) {
            self.session = None;
        }
        result
    }

    fn absorb_web_updates(&mut self, resp: &YtmResponse) {
        let mut updated = None;
        if let Some(Session {
            auth: Auth::Web(web),
        }) = self.session.as_mut()
        {
            let mut changed = web.apply_set_cookies(resp.set_cookies.iter().map(String::as_str));
            if web.visitor_data.is_none() {
                if let Some(vd) = resp
                    .value
                    .pointer("/responseContext/visitorData")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| (0x20..=0x7e).contains(&b)))
                {
                    web.visitor_data = Some(vd.to_owned());
                    changed = true;
                }
            }
            if changed {
                updated = Some(web.clone());
            }
        }
        if let Some(web) = updated {
            let _ = self.save_web(&web);
        }
    }

    fn catalog(
        &mut self,
        endpoint: &'static str,
        body: Value,
        next: Option<&str>,
    ) -> Result<Value> {
        let resp = self
            .authorized(|wire, session| wire.ytm_raw(endpoint, body, session.ytm_auth(), next))?;
        self.absorb_web_updates(&resp);
        Ok(resp.value)
    }

    fn list(&mut self, query: Option<&str>) -> Result<Vec<Track>> {
        let session = self.session.as_ref().ok_or(LOCKED)?;
        if session.is_web() {
            return match query {
                Some(q) => self.web_search(q),
                None => self.web_library(),
            };
        }
        if !session.is_data_api() {
            let result = match query {
                Some(q) => self.web_search(q),
                None => self.web_library(),
            };
            if !matches!(
                result,
                Err(MusicError::Http {
                    status: 400,
                    issue: HttpIssue::InvalidArgument,
                    ..
                })
            ) {
                return result;
            }
            self.session.as_mut().ok_or(LOCKED)?.set_data_api();
        }
        let mut tracks = Vec::new();
        let mut page = None::<String>;
        let mut seen = HashSet::new();
        loop {
            let result = self.authorized(|wire, session| {
                let part = if query.is_some() {
                    "snippet"
                } else {
                    "snippet,contentDetails"
                };
                let mut params = vec![("part", part), ("maxResults", "50")];
                let resource = if let Some(q) = query {
                    params.extend([("type", "video"), ("videoCategoryId", "10"), ("q", q)]);
                    "search"
                } else {
                    params.push(("myRating", "like"));
                    "videos"
                };
                if let Some(token) = page.as_deref() {
                    params.push(("pageToken", token));
                }
                let access = session.oauth_access().ok_or(LOCKED)?;
                wire.data(resource, &params, access)
            })?;
            for item in result["items"].as_array().ok_or(PROTOCOL)? {
                if query.is_none() && item["snippet"]["categoryId"] != "10" {
                    continue;
                }
                if let Some(track) = data_track(item) {
                    tracks.push(track);
                }
            }
            let Some(next) = result["nextPageToken"]
                .as_str()
                .filter(|s| !s.is_empty() && query.is_none())
            else {
                return Ok(tracks);
            };
            if !seen.insert(next.to_owned()) {
                return Err(PROTOCOL);
            }
            page = Some(next.to_owned());
        }
    }

    pub fn search(&mut self, query: &str) -> Result<Vec<Track>> {
        if self.session.is_none() {
            return Err(LOCKED);
        }
        if query.trim().is_empty() {
            return Ok(vec![]);
        }
        self.list(Some(query.trim()))
    }

    fn web_search(&mut self, query: &str) -> Result<Vec<Track>> {
        let response = self.catalog(
            "search",
            json!({"query": query.trim(), "params": SONGS_FILTER}),
            None,
        )?;
        let mut tracks = vec![];
        first_page(&response, &mut tracks)?;
        Ok(tracks)
    }

    pub fn library(&mut self) -> Result<Vec<Track>> {
        self.list(None)
    }

    fn web_library(&mut self) -> Result<Vec<Track>> {
        let is_web = self.session.as_ref().is_some_and(Session::is_web);
        let mut tracks = self.web_browse_tracks("FEmusic_liked_videos")?;
        if tracks.is_empty() && is_web {
            if let Ok(liked) = self.web_browse_tracks("VLLM") {
                tracks = liked;
            }
        }
        Ok(tracks)
    }

    fn web_browse_tracks(&mut self, browse_id: &str) -> Result<Vec<Track>> {
        let browse = || json!({"browseId": browse_id});
        let response = self.catalog("browse", browse(), None)?;
        let mut tracks = vec![];
        let mut next = first_page(&response, &mut tracks)?;
        let mut seen = HashSet::new();
        while let Some(cursor) = next {
            if !seen.insert(cursor.token.clone()) {
                return Err(PROTOCOL);
            }
            let response = if cursor.legacy {
                self.catalog("browse", browse(), Some(&cursor.token))?
            } else {
                self.catalog("browse", json!({"continuation": cursor.token}), None)?
            };
            next = continuation_page(&response, &mut tracks, None)?;
        }
        Ok(tracks)
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(MusicError::Other("Sign-in cancelled."))
    } else {
        Ok(())
    }
}

struct Wire {
    client: Result<Client>,
    oauth_base: String,
    music_base: String,
    data_base: String,
}

enum OAuthReply {
    Complete(Value),
    Pending,
    SlowDown,
}
impl OAuthReply {
    fn complete(self) -> Result<Value> {
        match self {
            Self::Complete(v) => Ok(v),
            _ => Err(PROTOCOL),
        }
    }
}

impl Wire {
    fn new() -> Self {
        Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(15))
                .pool_max_idle_per_host(2)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("Reloc/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|_| NETWORK),
            oauth_base: "https://oauth2.googleapis.com".into(),
            music_base: "https://music.youtube.com/youtubei/v1".into(),
            data_base: "https://youtube.googleapis.com/youtube/v3".into(),
        }
    }

    fn oauth(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<OAuthReply> {
        let res = self
            .client
            .as_ref()
            .map_err(|e| *e)?
            .post(format!("{}/{endpoint}", self.oauth_base))
            .form(fields)
            .send()
            .map_err(|_| NETWORK)?;
        let status = res.status();
        let data = response_json(res, SETTINGS_LIMIT)?;
        let error = data["error"]
            .as_str()
            .or_else(|| data["error_code"].as_str());
        match error {
            None if status.is_success() => Ok(OAuthReply::Complete(data)),
            Some("authorization_pending") => Ok(OAuthReply::Pending),
            Some("slow_down") => Ok(OAuthReply::SlowDown),
            Some("invalid_grant" | "expired_token" | "invalid_token") => Err(BAD_CODE),
            Some("invalid_client" | "unauthorized_client" | "invalid_scope") => {
                Err(MusicError::Expired(SETUP))
            }
            Some("access_denied" | "admin_policy_enforced" | "org_internal") => {
                Err(MusicError::Expired(
                    "Google denied access. Check consent, test users and account policies, then sign in again.",
                ))
            }
            _ => Err(MusicError::Other(
                "Google could not authorize this request. Check project configuration, quota and connection, then retry.",
            )),
        }
    }

    fn refresh(&self, client: &Credentials, previous: &str) -> Result<Grant> {
        let data = self
            .oauth(
                "token",
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", &client.id),
                    ("client_secret", &client.secret),
                    ("refresh_token", previous),
                ],
            )?
            .complete()?;
        Grant::parse(&data, Some(previous))
    }

    fn ytm(
        &self,
        endpoint: &'static str,
        body: Value,
        auth: YtmAuth<'_>,
        next: Option<&str>,
    ) -> Result<Value> {
        self.ytm_raw(endpoint, body, auth, next).map(|r| r.value)
    }

    fn ytm_raw(
        &self,
        endpoint: &'static str,
        mut body: Value,
        auth: YtmAuth<'_>,
        next: Option<&str>,
    ) -> Result<YtmResponse> {
        let now = Utc::now();
        let default_version = now.format("1.%Y%m%d.01.00").to_string();
        let version = match auth {
            YtmAuth::Web(web) => web.client_version.as_deref().unwrap_or(&default_version),
            _ => &default_version,
        };
        let mut client_ctx = json!({
            "clientName": "WEB_REMIX",
            "clientVersion": version,
            "hl": "en",
        });
        let mut user_ctx = json!({});
        if let YtmAuth::Web(web) = auth {
            if let Some(vd) = &web.visitor_data {
                client_ctx["visitorData"] = json!(vd);
            }
            user_ctx["lockedSafetyMode"] = json!(false);
            if let Some(ds) = &web.data_sync_id {
                user_ctx["onBehalfOfUser"] = json!(ds);
            }
            body["context"] = json!({
                "client": client_ctx,
                "user": user_ctx,
                "request": {"useSsl": true},
            });
        } else {
            body["context"] = json!({"client": client_ctx, "user": user_ctx});
        }
        let mut req = self
            .client
            .as_ref()
            .map_err(|e| *e)?
            .post(format!("{}/{endpoint}?alt=json", self.music_base))
            .header("Origin", browser::MUSIC_ORIGIN)
            .header("X-Origin", browser::MUSIC_ORIGIN)
            .header("X-Goog-Request-Time", now.timestamp().to_string());
        let is_authenticated = !matches!(auth, YtmAuth::None);
        match auth {
            YtmAuth::None => (),
            YtmAuth::Bearer(access) => {
                req = req.bearer_auth(access);
            }
            YtmAuth::Web(web) => {
                let sapisid_auth = web.authorization(now.timestamp()).ok_or(REFUSED)?;
                req = req
                    .header("User-Agent", browser::BROWSER_USER_AGENT)
                    .header("Referer", format!("{}/", browser::MUSIC_ORIGIN))
                    .header("X-YouTube-Client-Name", browser::WEB_REMIX_CLIENT_ID)
                    .header("X-YouTube-Client-Version", version)
                    .header("X-Goog-AuthUser", &web.auth_user)
                    .header("Cookie", &web.cookie)
                    .header("Authorization", sapisid_auth);
                if let Some(page_id) = &web.page_id {
                    req = req.header("X-Goog-PageId", page_id);
                }
                if let Some(vd) = &web.visitor_data {
                    req = req.header("X-Goog-Visitor-Id", vd);
                }
            }
        }
        if let Some(next) = next {
            req = req.query(&[("ctoken", next), ("continuation", next)]);
        }
        let res = req.json(&body).send().map_err(|_| NETWORK)?;
        // Public release discovery is gated locally, not an identity probe.
        // Its rejection must not revoke a verified private session.
        if !is_authenticated && res.status().as_u16() == 401 {
            return Err(MusicError::Other(
                "YouTube Music declined the public catalog request.",
            ));
        }
        if !res.status().is_success() {
            return Err(http_error(endpoint, res));
        }
        let set_cookies: Vec<String> = if matches!(auth, YtmAuth::Web(_)) {
            res.headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|v| v.to_str().ok().map(str::to_owned))
                .collect()
        } else {
            Vec::new()
        };
        let value = response_json(res, 16 * 1024 * 1024)?;
        if is_authenticated
            && (matches!(
                value.pointer("/error/code").and_then(Value::as_u64),
                Some(401 | 403)
            ) || value
                .pointer("/responseContext/mainAppWebResponseContext/loggedOut")
                .and_then(Value::as_bool)
                == Some(true))
        {
            return Err(REFUSED);
        }
        if value.get("error").is_some() {
            return Err(PROTOCOL);
        }
        Ok(YtmResponse { value, set_cookies })
    }

    fn data_post(
        &self,
        endpoint: &'static str,
        params: &[(&str, &str)],
        access: &str,
    ) -> Result<()> {
        let res = self
            .client
            .as_ref()
            .map_err(|e| *e)?
            .post(format!("{}/{endpoint}", self.data_base))
            .query(params)
            .header("Content-Length", "0")
            .bearer_auth(access)
            .send()
            .map_err(|_| NETWORK)?;
        if !res.status().is_success() {
            return Err(http_error(endpoint, res));
        }
        Ok(())
    }

    fn data(&self, endpoint: &'static str, params: &[(&str, &str)], access: &str) -> Result<Value> {
        let res = self
            .client
            .as_ref()
            .map_err(|e| *e)?
            .get(format!("{}/{endpoint}", self.data_base))
            .query(params)
            .bearer_auth(access)
            .send()
            .map_err(|_| NETWORK)?;
        if !res.status().is_success() {
            return Err(http_error(endpoint, res));
        }
        response_json(res, 16 * 1024 * 1024)
    }

    fn verify_web(&self, web: &mut browser::WebSession) -> Result<()> {
        let resp = self.ytm_raw("account/account_menu", json!({}), YtmAuth::Web(web), None)?;
        if !account_menu_verified(&resp.value) {
            return Err(MusicError::Expired(
                "Browser session expired or not signed in to YouTube Music. Press Enter to sign in again.",
            ));
        }
        let _ = web.apply_set_cookies(resp.set_cookies.iter().map(String::as_str));
        if web.visitor_data.is_none() {
            if let Some(vd) = resp
                .value
                .pointer("/responseContext/visitorData")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.bytes().all(|b| (0x20..=0x7e).contains(&b)))
            {
                web.visitor_data = Some(vd.to_owned());
            }
        }
        Ok(())
    }

    fn verify(&self, access: &str) -> Result<bool> {
        let value = match self.ytm(
            "account/account_menu",
            json!({}),
            YtmAuth::Bearer(access),
            None,
        ) {
            Ok(v) => v,
            Err(MusicError::Http {
                status: 400,
                issue: HttpIssue::InvalidArgument,
                ..
            }) => {
                // WEB_REMIX can reject TV-device grants that Data API v3 accepts.
                // mine=true is account-only; public search is never proof of login.
                let own = self.data("channels", &[("part", "id"), ("mine", "true")], access)?;
                if own["items"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|r| r["id"].as_str().is_some_and(|s| !s.is_empty()))
                }) {
                    return Ok(true);
                }
                return Err(MusicError::Expired(
                    "Akun ini belum memiliki channel YouTube aktif. Buka YouTube Music dengan akun tersebut lalu masuk lagi.",
                ));
            }
            Err(e) => return Err(e),
        };
        if account_menu_verified(&value) {
            Ok(false)
        } else {
            Err(MusicError::Expired(
                "No active YouTube Music account was verified. Open YouTube Music with that Google account, then sign in again.",
            ))
        }
    }
}

fn account_menu_verified(value: &Value) -> bool {
    value["actions"].as_array().is_some_and(|actions| {
        actions.iter().any(|action| {
            action
                .pointer("/openPopupAction/popup/multiPageMenuRenderer/header/activeAccountHeaderRenderer/accountName/runs/0/text")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
    })
}

fn http_error(endpoint: &'static str, res: Response) -> MusicError {
    let status = res.status().as_u16();
    let wait = res
        .headers()
        .get("Retry-After")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse().ok());
    let body = response_json(res, SETTINGS_LIMIT).unwrap_or(Value::Null);
    let err = &body["error"];
    let reasons = ["errors", "details"]
        .iter()
        .flat_map(|k| err[k].as_array().into_iter().flatten())
        .filter_map(|e| e["reason"].as_str())
        .chain(err["status"].as_str());
    let mut issue = match status {
        429 => HttpIssue::Rate,
        401 | 403 => HttpIssue::Access,
        _ => HttpIssue::Other,
    };
    for reason in reasons {
        let explicit = match (status, reason) {
            (400, "INVALID_ARGUMENT" | "invalidArgument") => HttpIssue::InvalidArgument,
            (403, "quotaExceeded" | "dailyLimitExceeded") => HttpIssue::Quota,
            (403, "accessNotConfigured" | "SERVICE_DISABLED") => HttpIssue::Disabled,
            (403 | 429, "rateLimitExceeded" | "userRateLimitExceeded") => HttpIssue::Rate,
            _ => continue,
        };
        issue = explicit;
        break;
    }
    MusicError::Http {
        endpoint,
        status,
        issue,
        wait,
    }
}

fn response_json(res: Response, limit: u64) -> Result<Value> {
    let mut bytes = vec![];
    res.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| NETWORK)?;
    if bytes.len() as u64 > limit {
        return Err(PROTOCOL);
    }
    serde_json::from_slice(&bytes).map_err(|_| PROTOCOL)
}

fn opaque(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic())
}
fn text<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key].as_str().filter(|s| opaque(s)).ok_or(PROTOCOL)
}
fn positive(data: &Value, key: &str) -> Result<u64> {
    data[key].as_u64().filter(|&v| v > 0).ok_or(PROTOCOL)
}

impl Grant {
    fn parse(data: &Value, previous: Option<&str>) -> Result<Self> {
        if data["token_type"].as_str() != Some("Bearer") {
            return Err(PROTOCOL);
        }
        if data.get("scope").is_some_and(|s| {
            !s.as_str()
                .is_some_and(|s| s.split_whitespace().any(|part| part == SCOPE))
        }) {
            return Err(REFUSED);
        }
        let refresh = match data.get("refresh_token") {
            Some(_) => text(data, "refresh_token")?,
            None => previous.ok_or(PROTOCOL)?,
        };
        let expires = Instant::now()
            .checked_add(Duration::from_secs(positive(data, "expires_in")?))
            .ok_or(PROTOCOL)?;
        Ok(Self {
            access: text(data, "access_token")?.into(),
            refresh: refresh.into(),
            expires,
        })
    }
}

impl Credentials {
    fn validated(id: String, secret: String) -> Result<Self> {
        if !id
            .strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(id_char))
            || !opaque(&secret)
        {
            return Err(MusicError::Other(SETUP));
        }
        Ok(Self { id, secret })
    }
    fn from_json(value: &Value) -> Result<Self> {
        // Google uses 'installed' for both TV and desktop clients. Google checks the
        // actual client type at the device endpoint. Never trust hosts in a JSON import.
        let value = value.get("installed").unwrap_or(value);
        let id = value["client_id"]
            .as_str()
            .ok_or(MusicError::Other(SETUP))?;
        let secret = unprotect(&value["client_secret"]).map_err(|_| MusicError::Other(SETUP))?;
        Self::validated(id.into(), secret)
    }
}

fn private_dir(path: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path).map_err(|_| STORAGE)?;
    let info = path.symlink_metadata().map_err(|_| STORAGE)?;
    if !info.is_dir() {
        return Err(STORAGE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid takes no arguments and always succeeds.
        if info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o022 != 0 {
            return Err(STORAGE);
        }
        if info.mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| STORAGE)?;
        }
    }
    Ok(())
}

fn read_json(path: &Path, private: bool) -> Result<Option<Value>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | if private { libc::O_NOFOLLOW } else { 0 });
    }
    #[cfg(windows)]
    {
        let _ = private;
    }
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(STORAGE),
    };
    let meta = file.metadata().map_err(|_| STORAGE)?;
    if !meta.is_file() || meta.len() > SETTINGS_LIMIT {
        return Err(STORAGE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments and always succeeds.
        if private && (meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0) {
            return Err(MusicError::Other(
                "Private Reloc files must be owned by you with mode 600. Fix permissions or re-import the client.",
            ));
        }
    }
    let mut bytes = vec![];
    file.take(SETTINGS_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STORAGE)?;
    if bytes.len() as u64 > SETTINGS_LIMIT {
        return Err(STORAGE);
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| MusicError::Other("Invalid JSON settings. Re-import the downloaded client or sign in again to replace the session."))
}

fn write_json(path: &Path, data: &Value) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().ok_or(STORAGE)?).map_err(|_| STORAGE)?;
    serde_json::to_writer(tmp.as_file_mut(), data).map_err(|_| STORAGE)?;
    tmp.as_file().sync_all().map_err(|_| STORAGE)?;
    tmp.persist(path).map_err(|_| STORAGE)?;
    Ok(())
}

#[cfg(not(windows))]
fn protect(value: &str) -> Result<Value> {
    Ok(Value::String(value.to_owned()))
}

fn unprotect(value: &Value) -> Result<String> {
    if let Some(s) = value.as_str() {
        return Ok(s.to_owned());
    }
    #[cfg(windows)]
    {
        let blob: Vec<u8> = serde_json::from_value(value["dpapi"].clone()).map_err(|_| STORAGE)?;
        String::from_utf8(dpapi(&blob, false)?).map_err(|_| STORAGE)
    }
    #[cfg(not(windows))]
    {
        Err(STORAGE)
    }
}

#[cfg(windows)]
fn protect(value: &str) -> Result<Value> {
    Ok(json!({"dpapi":dpapi(value.as_bytes(), true)?}))
}

#[cfg(windows)]
fn dpapi(input: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    if input.is_empty() {
        return Err(STORAGE);
    }
    let data = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into().map_err(|_| STORAGE)?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: DPAPI reads `data` and allocates `out` on success; optional parameters
    // are null. Copy its buffer before releasing it once with LocalFree. User scope only.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &data,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &data,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err(MusicError::Other(
                "Windows could not unlock or protect that credential. Use the same Windows profile; re-import the client or sign in again.",
            ));
        }
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}

fn id_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
/// Decode HTML entities (named, decimal `&#39;`, hex `&#x27;`), normalize
/// typographic quotes/apostrophes that render awkwardly in some monospace fonts,
/// and strip control/bidi characters to prevent terminal escape injection.
pub fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = input[i + 1..].find(';') {
                if rel > 0 && rel <= 10 {
                    let entity = &input[i + 1..i + 1 + rel];
                    let decoded = match entity {
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" | "lsquo" | "rsquo" | "sbquo" => Some("'"),
                        "ldquo" | "rdquo" | "bdquo" => Some("\""),
                        "nbsp" => Some(" "),
                        "ndash" | "mdash" | "minus" => Some("-"),
                        "hellip" => Some("..."),
                        _ => None,
                    };
                    if let Some(rep) = decoded {
                        out.push_str(rep);
                        i += rel + 2;
                        continue;
                    }
                    if let Some(num) = entity.strip_prefix('#') {
                        let code = if let Some(hex) =
                            num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                        {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            num.parse::<u32>().ok()
                        };
                        if let Some(ch) = code.and_then(char::from_u32) {
                            out.push(ch);
                            i += rel + 2;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut clean = String::with_capacity(out.len());
    for c in out.trim().chars() {
        if c.is_control()
            || matches!(
                c,
                '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
        {
            continue;
        }
        match c {
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{02bc}' | '\u{2032}'
            | '\u{ff07}' => clean.push('\''),
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' | '\u{ff02}' => {
                clean.push('"')
            }
            '\u{00a0}' | '\u{2007}' | '\u{202f}' => clean.push(' '),
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => {
                clean.push('-')
            }
            _ => clean.push(c),
        }
    }
    clean
}

fn display(text: &str) -> String {
    if text.contains('&') {
        // Handle occasional double-encoded entities from YouTube Data API (`&amp;#39;`).
        let once = decode_entities(text);
        if once.contains("&#") || once.contains("&apos;") || once.contains("&quot;") {
            decode_entities(&once)
        } else {
            once
        }
    } else {
        decode_entities(text)
    }
}

fn best_cover<'a>(thumbs: impl Iterator<Item = &'a Value>) -> Option<String> {
    thumbs
        .filter_map(|thumb| {
            let raw = thumb["url"].as_str()?;
            if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return None;
            }
            let url = Url::parse(raw).ok()?;
            let host = url.host_str()?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port().is_some()
                || !["ytimg.com", "ggpht.com", "googleusercontent.com"]
                    .iter()
                    .any(|&domain| {
                        host == domain
                            || host.strip_suffix(domain).is_some_and(|s| s.ends_with('.'))
                    })
            {
                return None;
            }
            Some((thumb["width"].as_u64().unwrap_or(0), raw))
        })
        .max_by_key(|(width, _)| *width)
        .map(|(_, url)| url.to_owned())
}

fn web_cover(row: &Value) -> Option<String> {
    let thumbs = row
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .or_else(|| row.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails"))
        .or_else(|| {
            row.pointer("/thumbnail/croppedSquareThumbnailRenderer/thumbnail/thumbnails")
        })?;
    best_cover(thumbs.as_array()?.iter())
}

// YouTube videos.list returns ISO 8601 durations (search.list does not).
fn iso_duration(value: &str) -> Option<u32> {
    let mut rest = value.strip_prefix('P')?;
    let mut total = 0u32;
    let mut found = false;
    for (unit, scale) in [('D', 86400), ('H', 3600), ('M', 60), ('S', 1)] {
        if unit == 'H' {
            if rest.is_empty() {
                break;
            }
            rest = rest.strip_prefix('T')?;
        }
        if let Some((num, tail)) = rest.split_once(unit) {
            if !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            total = total.checked_add(num.parse::<u32>().ok()?.checked_mul(scale)?)?;
            found = true;
            rest = tail;
        }
    }
    (found && rest.is_empty()).then_some(total)
}

fn clock_duration(value: &str) -> Option<u32> {
    let mut parts = value.split(':');
    let lead = parts.next()?;
    if !lead.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pair = |s: &str| {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
            .filter(|&v| v < 60)
    };
    let mut seconds = lead
        .parse::<u32>()
        .ok()?
        .checked_mul(60)?
        .checked_add(pair(parts.next()?)?)?;
    if let Some(s) = parts.next() {
        seconds = seconds.checked_mul(60)?.checked_add(pair(s)?)?;
    }
    parts.next().is_none().then_some(seconds)
}

fn video_thumbnail(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")
}

fn data_track(item: &Value) -> Option<Track> {
    let id = item["id"]
        .as_str()
        .or_else(|| item.pointer("/id/videoId")?.as_str())?;
    let snippet = &item["snippet"];
    let title = display(snippet["title"].as_str()?);
    if id.len() != 11 || !id.bytes().all(id_char) || title.is_empty() {
        return None;
    }
    Some(Track {
        video_id: id.into(),
        title,
        artist: display(snippet["channelTitle"].as_str()?),
        album: None, // v3 does not expose music release metadata.
        cover: Some(
            snippet["thumbnails"]
                .as_object()
                .and_then(|thumbs| best_cover(thumbs.values()))
                .unwrap_or_else(|| video_thumbnail(id)),
        ),
        duration_secs: item
            .pointer("/contentDetails/duration")
            .and_then(Value::as_str)
            .and_then(iso_duration),
    })
}

fn browse_id(run: &Value) -> Option<&str> {
    run.pointer("/navigationEndpoint/browseEndpoint/browseId")?
        .as_str()
}

fn release_id(id: &str) -> bool {
    id.starts_with("MPRE") && id.len() > 4 && id.bytes().all(id_char)
}

fn is_artist(run: &Value) -> bool {
    matches!(
        run.pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
            .and_then(Value::as_str),
        Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL" | "MUSIC_PAGE_TYPE_UNKNOWN")
    ) || browse_id(run).is_some_and(|id| id.starts_with("UC") || id.starts_with("MPLA"))
}

fn run_text(runs: &[Value]) -> String {
    let mut label = String::new();
    for part in runs.iter().filter_map(|r| r["text"].as_str()) {
        label.push_str(part);
    }
    display(&label)
}

fn column_runs(col: &Value) -> &[Value] {
    col.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}
fn track(item: &Value, release: Option<&Album>) -> Option<Track> {
    let row = item.get("musicResponsiveListItemRenderer")?;
    if row["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT" {
        return None;
    }
    let cols = row["flexColumns"].as_array()?;
    let title_runs = cols
        .iter()
        .map(column_runs)
        .find(|runs| {
            runs.first().is_some_and(|r| {
                r.pointer("/navigationEndpoint/watchEndpoint/videoId")
                    .is_some()
            })
        })
        .or_else(|| cols.first().map(column_runs))?;
    let id = row.pointer("/playlistItemData/videoId").or_else(|| row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId"))
        .or_else(|| row.pointer("/navigationEndpoint/watchEndpoint/videoId"))
        .or_else(|| title_runs.first()?.pointer("/navigationEndpoint/watchEndpoint/videoId"))?.as_str()?;
    if id.len() != 11 || !id.bytes().all(id_char) {
        return None;
    }
    let title = run_text(title_runs);
    if title.is_empty() {
        return None;
    }
    let mut artists = vec![];
    for run in cols.iter().flat_map(column_runs) {
        if is_artist(run) {
            if let Some(name) = run["text"].as_str() {
                let name = display(name);
                if !name.is_empty() {
                    artists.push(name);
                }
            }
        }
    }
    // Non-clickable artist labels occur on library uploads and some song searches.
    if artists.is_empty() {
        if let Some(runs) = cols.get(1).map(column_runs) {
            let mut groups =
                runs.split(|r| matches!(r["text"].as_str().map(str::trim), Some("•" | "·")));
            if let Some(group) = groups.find(|g| !g.is_empty() && g[0]["text"] != "Song") {
                if group.iter().all(|r| r.get("navigationEndpoint").is_none()) {
                    let name = run_text(group);
                    if !name.is_empty()
                        && clock_duration(&name).is_none()
                        && !name.ends_with(" views")
                        && !name.ends_with(" plays")
                    {
                        artists.push(name);
                    }
                }
            }
        }
    }
    let album = release.map(|r| r.title.clone()).or_else(|| {
        cols.iter()
            .skip(1)
            .flat_map(column_runs)
            .find(|r| browse_id(r).is_some_and(release_id))
            .and_then(|r| r["text"].as_str())
            .map(display)
            .filter(|s| !s.is_empty())
    });
    let fixed = row.pointer("/fixedColumns/0/musicResponsiveListItemFixedColumnRenderer/text");
    let duration_secs = fixed
        .and_then(|t| {
            t["simpleText"]
                .as_str()
                .or_else(|| t.pointer("/runs/0/text")?.as_str())
        })
        .and_then(clock_duration)
        .or_else(|| {
            cols.iter()
                .skip(1)
                .flat_map(column_runs)
                .rev()
                .filter(|r| r.get("navigationEndpoint").is_none())
                .find_map(|r| clock_duration(r["text"].as_str()?))
        });
    Some(Track {
        video_id: id.into(),
        title,
        artist: if artists.is_empty() {
            release.map(|r| r.artist.clone()).unwrap_or_default()
        } else {
            artists.join(", ")
        },
        album,
        cover: Some(
            web_cover(row)
                .or_else(|| release?.cover.clone())
                .unwrap_or_else(|| video_thumbnail(id)),
        ),
        duration_secs,
    })
}

struct Cursor {
    token: String,
    legacy: bool,
}

fn parse_items(items: &[Value], tracks: &mut Vec<Track>, album: Option<&Album>) -> Option<Cursor> {
    tracks.extend(items.iter().filter_map(|item| track(item, album)));
    item_cursor(items)
}

fn item_cursor(items: &[Value]) -> Option<Cursor> {
    let last = items
        .last()?
        .pointer("/continuationItemRenderer/continuationEndpoint")?;
    let token = last
        .pointer("/continuationCommand/token")
        .or_else(|| {
            last.pointer("/commandExecutorCommand/commands")?
                .as_array()?
                .iter()
                .find_map(|cmd| cmd.pointer("/continuationCommand/token"))
        })?
        .as_str()?;
    Some(Cursor {
        token: token.into(),
        legacy: false,
    })
}

fn legacy_cursor(shelf: &Value) -> Option<Cursor> {
    let token = shelf
        .pointer("/continuations/0/nextContinuationData/continuation")?
        .as_str()?;
    Some(Cursor {
        token: token.into(),
        legacy: true,
    })
}

fn shelf_page(
    shelf: &Value,
    tracks: &mut Vec<Track>,
    album: Option<&Album>,
) -> Result<Option<Cursor>> {
    let items = shelf["contents"].as_array().ok_or(PROTOCOL)?;
    Ok(parse_items(items, tracks, album).or_else(|| legacy_cursor(shelf)))
}

// Walk only result sections: never treat menu, recommendation or queue endpoints as songs.
fn sections(node: &Value, tracks: &mut Vec<Track>) -> Result<Option<Cursor>> {
    let Some(items) = node.as_array() else {
        return Err(PROTOCOL);
    };
    let has_playlist_shelf = items
        .iter()
        .any(|item| item.get("musicPlaylistShelfRenderer").is_some());
    let mut next = None;
    for item in items {
        if let Some(shelf) = item.get("musicPlaylistShelfRenderer") {
            next = shelf_page(shelf, tracks, None)?.or(next);
        } else if let Some(shelf) = item.get("musicShelfRenderer") {
            // Skip trailing "Suggestions" shelf on playlist pages (matches reloc-android).
            let is_suggestions = has_playlist_shelf
                && shelf
                    .pointer("/title/runs")
                    .and_then(Value::as_array)
                    .is_some_and(|runs| run_text(runs).eq_ignore_ascii_case("Suggestions"));
            if !is_suggestions {
                next = shelf_page(shelf, tracks, None)?.or(next);
            }
        } else if let Some(inner) = item.pointer("/itemSectionRenderer/contents") {
            next = sections(inner, tracks)?.or(next);
        }
    }
    Ok(next)
}

fn first_page(value: &Value, tracks: &mut Vec<Track>) -> Result<Option<Cursor>> {
    let content = value.get("contents").ok_or(PROTOCOL)?;
    if let Some(section) = content.pointer("/sectionListRenderer/contents") {
        return sections(section, tracks);
    }
    if let Some(section) = content
        .pointer("/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents")
    {
        return sections(section, tracks);
    }
    if let Some(tabs) = content.get("tabbedSearchResultsRenderer") {
        // Other search tabs belong to the user's library/uploads, not catalog results.
        return sections(
            tabs.pointer("/tabs/0/tabRenderer/content/sectionListRenderer/contents")
                .ok_or(PROTOCOL)?,
            tracks,
        );
    }
    let tabs = content
        .pointer("/singleColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
        .ok_or(PROTOCOL)?;
    let mut sections_found = false;
    for tab in tabs {
        if let Some(section) = tab.pointer("/tabRenderer/content/sectionListRenderer/contents") {
            sections_found = true;
            let next = sections(section, tracks)?;
            if next.is_some() || !tracks.is_empty() {
                return Ok(next);
            }
        }
    }
    if sections_found {
        Ok(None)
    } else {
        Err(PROTOCOL)
    }
}

fn continuation_page(
    value: &Value,
    tracks: &mut Vec<Track>,
    album: Option<&Album>,
) -> Result<Option<Cursor>> {
    if let Some(shelf) = value
        .pointer("/continuationContents/musicShelfContinuation")
        .or_else(|| value.pointer("/continuationContents/musicPlaylistShelfContinuation"))
    {
        return shelf_page(shelf, tracks, album);
    }
    Ok(parse_items(
        append_items(value).ok_or(PROTOCOL)?,
        tracks,
        album,
    ))
}

fn append_items(value: &Value) -> Option<&[Value]> {
    value["onResponseReceivedActions"]
        .as_array()
        .and_then(|actions| {
            actions.iter().find_map(|action| {
                action.pointer("/appendContinuationItemsAction/continuationItems")
            })
        })
        .and_then(Value::as_array)
        .map(Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn client() -> Credentials {
        Credentials {
            id: "123-test.apps.googleusercontent.com".into(),
            secret: "test-only".into(),
        }
    }

    fn grant_json() -> Value {
        json!({"access_token":"new-access", "refresh_token":"rotated", "expires_in":3600, "token_type":"Bearer", "scope":SCOPE})
    }

    // Local synthetic HTTP, with no environment mutation, Google accounts or live calls.
    fn serve(
        music: &mut Music,
        replies: Vec<(&'static str, u16, Value)>,
    ) -> std::thread::JoinHandle<()> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        music.wire.oauth_base = base.clone();
        music.wire.data_base = format!("{base}/v3");
        music.wire.music_base = base;
        music.wire.client = Ok(Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap());
        std::thread::spawn(move || {
            for (endpoint, status, reply) in replies {
                let public = endpoint.starts_with("public:");
                let endpoint = endpoint.strip_prefix("public:").unwrap_or(endpoint);
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let method = if endpoint.starts_with("v3/") {
                    "GET"
                } else {
                    "POST"
                };
                assert!(line.starts_with(&format!("{method} /{endpoint}")), "{line}");
                if endpoint == "v3/channels" {
                    assert!(line.contains("mine=true"));
                }
                if endpoint == "v3/videos" {
                    assert!(line.contains("myRating=like"));
                }
                if endpoint == "v3/search" {
                    assert!(line.contains("videoCategoryId=10") && line.contains("q=track"));
                }
                let mut size = 0;
                let mut bearer = false;
                let mut auth_header = false;
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            size = value.trim().parse().unwrap();
                        }
                        if key.eq_ignore_ascii_case("authorization") {
                            auth_header = true;
                            bearer = value.trim() == "Bearer new-access";
                        }
                    }
                }
                let mut body = vec![0u8; size];
                reader.read_exact(&mut body).unwrap();
                if endpoint == "token" {
                    let form = String::from_utf8(body).unwrap();
                    assert!(
                        form.contains("grant_type=refresh_token")
                            || (form.contains(
                                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"
                            ) && form.contains("device_code=private-code"))
                    );
                } else if public {
                    assert!(
                        !auth_header,
                        "release discovery must never carry account credentials"
                    );
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["browseId"], "FEmusic_new_releases_albums");
                } else if endpoint != "device/code" {
                    assert!(
                        bearer,
                        "private and Data API requests require the fresh access token"
                    );
                }
                let reply = reply.to_string();
                let retry = if status == 429 {
                    "Retry-After: 37\r\n"
                } else {
                    ""
                };
                write!(stream, "HTTP/1.1 {status} Reply\r\n{retry}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            }
        })
    }

    #[test]
    fn rejected_tv_grant_uses_authenticated_data_api_for_account_likes_and_search() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        let invalid = json!({"error":{"status":"INVALID_ARGUMENT"}});
        let snippet = json!({"categoryId":"10","title":"Track","channelTitle":"Singer",
                             "thumbnails":{"high":{"url":"https://i.ytimg.com/vi/12345678902/hqdefault.jpg","width":480}}});
        let server = serve(
            &mut music,
            vec![
                ("token", 200, grant_json()),
                ("account/account_menu", 400, invalid.clone()),
                ("v3/channels", 200, json!({"items":[]})),
                ("token", 200, grant_json()),
                ("account/account_menu", 400, invalid),
                ("v3/channels", 200, json!({"items":[{"id":"my-channel"}]})),
                ("public:browse", 429, json!({})),
                (
                    "public:browse",
                    200,
                    json!({"responseContext":{"mainAppWebResponseContext":{"loggedOut":true}},
                    "contents":{"sectionListRenderer":{"contents":[{"gridRenderer":{"items":[]}}]}}}),
                ),
                (
                    "v3/videos",
                    200,
                    json!({"items":[{"id":"12345678901","snippet":{"categoryId":"20"}}],"nextPageToken":"page2"}),
                ),
                (
                    "v3/videos",
                    200,
                    json!({"items":[{"id":"12345678902","snippet":snippet,"contentDetails":{"duration":"PT3M7S"}}]}),
                ),
                (
                    "v3/search",
                    429,
                    json!({"error":{"message":"sensitive payload"}}),
                ),
                (
                    "v3/search",
                    200,
                    json!({"items":[{"id":{"videoId":"12345678903"},"snippet":snippet}]}),
                ),
            ],
        );
        let saved = || json!({"client_id":client().id,"refresh_token":protect("old").unwrap()});
        assert!(
            music
                .restore_saved(client(), saved())
                .unwrap_err()
                .is_expired()
        );
        assert!(music.library().unwrap_err().is_expired());
        assert!(music.albums(None).unwrap_err().is_expired());
        music.restore_saved(client(), saved()).unwrap();
        assert!(matches!(
            music.albums(None),
            Err(MusicError::Http { status: 429, .. })
        ));
        assert!(music.albums(None).unwrap().is_empty());
        let tracks = music.library().unwrap();
        assert_eq!(
            tracks.iter().map(|t| &*t.video_id).collect::<Vec<_>>(),
            ["12345678902"]
        );
        assert_eq!(
            tracks[0].cover.as_deref(),
            Some("https://i.ytimg.com/vi/12345678902/hqdefault.jpg")
        );
        assert_eq!(tracks[0].duration_secs, Some(187));
        let err = music.search("track").unwrap_err().to_string();
        assert!(err.contains("HTTP 429") && err.contains("37s") && !err.contains("sensitive"));
        assert_eq!(music.search("track").unwrap()[0].video_id, "12345678903");
        server.join().unwrap();
    }

    #[test]
    fn invalid_argument_on_public_releases_is_not_a_reason_to_switch_song_backends() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        let account = json!({"actions":[{"openPopupAction":{"popup":{"multiPageMenuRenderer":{"header":{
            "activeAccountHeaderRenderer":{"accountName":{"runs":[{"text":"Listener"}]}}
        }}}}}]});
        let invalid = json!({"error":{"status":"INVALID_ARGUMENT"}});
        let server = serve(
            &mut music,
            vec![
                ("token", 200, grant_json()),
                ("account/account_menu", 200, account),
                ("public:browse", 400, invalid.clone()),
                ("search", 429, json!({})),
                ("search", 400, invalid),
                (
                    "v3/search",
                    200,
                    json!({"items":[{"id":{"videoId":"abc_def-123"},
                "snippet":{"title":"Track","channelTitle":"Singer"}}]}),
                ),
            ],
        );
        music
            .restore_saved(
                client(),
                json!({"client_id":client().id,"refresh_token":protect("old").unwrap()}),
            )
            .unwrap();
        assert!(matches!(
            music.albums(None),
            Err(MusicError::Http {
                issue: HttpIssue::InvalidArgument,
                ..
            })
        ));
        assert!(matches!(
            music.search("track"),
            Err(MusicError::Http {
                issue: HttpIssue::Rate,
                ..
            })
        ));
        let tracks = music.search("track").unwrap();
        assert_eq!(
            tracks[0].cover.as_deref(),
            Some("https://i.ytimg.com/vi/abc_def-123/hqdefault.jpg")
        );
        assert_eq!(tracks[0].duration_secs, None);
        server.join().unwrap();
    }

    #[test]
    fn distinguishes_quota_disabled_service_and_outage_without_reauth() {
        let mut music = Music::new();
        let server = serve(
            &mut music,
            vec![
                (
                    "account/account_menu",
                    403,
                    json!({"error":{"errors":[{"reason":"quotaExceeded"}]}}),
                ),
                (
                    "account/account_menu",
                    403,
                    json!({"error":{"details":[{"reason":"SERVICE_DISABLED"}]}}),
                ),
                ("account/account_menu", 503, json!(null)),
            ],
        );
        for (status, action) in [("403", "quota"), ("403", "Enable"), ("503", "later")] {
            let err = music.wire.verify("new-access").unwrap_err();
            assert!(!err.is_expired());
            let msg = err.to_string();
            assert!(msg.contains(status) && msg.contains(action));
        }
        server.join().unwrap();
    }

    #[test]
    fn decodes_html_entities_quotes_and_strips_escape_injections() {
        assert_eq!(
            display("I&#39;m Yours &amp; Don&#x27;t Stop"),
            "I'm Yours & Don't Stop"
        );
        assert_eq!(
            display("Guns N&apos; Roses &amp;#39;87"),
            "Guns N' Roses '87"
        );
        assert_eq!(display("&quot;Heroes&quot; &#8217;77"), "\"Heroes\" '77");
        assert_eq!(display("It’s “Mono” – Live"), "It's \"Mono\" - Live");
        assert_eq!(display("Safe&#x1b;[31mText&#x202e;!"), "Safe[31mText!");
    }

    #[test]
    fn device_approval_without_an_active_account_never_installs_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        let device = json!({"verification_url":"https://www.google.com/device", "user_code":"TEST-CODE",
                            "device_code":"private-code", "expires_in":120, "interval":1});
        let server = serve(
            &mut music,
            vec![
                ("device/code", 200, device),
                ("token", 200, grant_json()),
                ("account/account_menu", 200, json!({"actions":[]})),
            ],
        );
        let mut prompt = None;
        let err = music
            .login_with(
                client(),
                |url, code| prompt = Some((url, code)),
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert_eq!(
            prompt,
            Some(("https://www.google.com/device".into(), "TEST-CODE".into()))
        );
        assert!(err.is_expired());
        assert!(!music.restore().unwrap());
        assert!(
            music
                .search("publicly searchable song")
                .unwrap_err()
                .is_expired()
        );
        server.join().unwrap();
    }

    #[test]
    fn restore_requires_private_identity_then_locks_on_rejection() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        assert!(!music.restore().unwrap());
        let saved = || json!({"client_id":client().id, "refresh_token":protect("old").unwrap()});
        let account = json!({"actions":[{"openPopupAction":{"popup":{"multiPageMenuRenderer":{"header":{
            "activeAccountHeaderRenderer":{"accountName":{"runs":[{"text":"Listener"}]}}
        }}}}}]});
        let server = serve(
            &mut music,
            vec![
                ("token", 200, grant_json()),
                (
                    "account/account_menu",
                    200,
                    json!({"accountName":"unauthenticated text is insufficient"}),
                ),
                ("token", 200, grant_json()),
                ("account/account_menu", 200, account),
                (
                    "search",
                    401,
                    json!({"error":{"message":"private provider message"}}),
                ),
            ],
        );
        assert!(
            music
                .restore_saved(client(), saved())
                .unwrap_err()
                .is_expired()
        );
        assert!(music.search("song").unwrap_err().is_expired());
        let path = music.dir().unwrap().join("oauth.json");
        let rotated = read_json(&path, true).unwrap().unwrap();
        assert_eq!(unprotect(&rotated["refresh_token"]).unwrap(), "rotated");
        assert!(!fs::read_to_string(&path).unwrap().contains("new-access"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        #[cfg(windows)]
        assert!(!fs::read_to_string(&path).unwrap().contains("rotated"));
        music.restore_saved(client(), rotated).unwrap();
        let err = music.search("song").unwrap_err();
        assert!(err.is_expired());
        assert!(!err.to_string().contains("private provider message"));
        assert!(music.search("").unwrap_err().is_expired());
        music.logout().unwrap();
        assert!(!music.restore().unwrap());
        server.join().unwrap();
    }

    fn row() -> Value {
        let col = |runs: Value| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        json!({"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"abc_def-123"},"flexColumns":[
            col(json!([{"text":"Duet"}])),
            col(json!([{"text":"Song"},{"text":" • "},{"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCa"}}},
                      {"text":" & "},{"text":"Artist B","navigationEndpoint":{"browseEndpoint":{"browseId":"UCb"}}},
                      {"text":" • "},{"text":"Album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREc"}}}]))
        ]}})
    }

    #[test]
    fn library_shelf_and_append_continuation_skip_non_songs_and_unavailable_rows() {
        let mut unavailable = row();
        unavailable["musicResponsiveListItemRenderer"]["musicItemRendererDisplayPolicy"] =
            json!("MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT");
        let shelf = json!({"musicShelfRenderer":{"contents":[{"messageRenderer":{}},row(),unavailable],
                           "continuations":[{"nextContinuationData":{"continuation":"old-style"}}]}});
        let page = json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
            "sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[shelf]}}]}
        }}}]}}});
        let mut rows = vec![];
        let cursor = first_page(&page, &mut rows).unwrap().unwrap();
        assert!(cursor.legacy);
        assert_eq!(cursor.token, "old-style");
        let song = Track {
            video_id: "abc_def-123".into(),
            title: "Duet".into(),
            artist: "Artist A, Artist B".into(),
            album: Some("Album".into()),
            cover: Some("https://i.ytimg.com/vi/abc_def-123/hqdefault.jpg".into()),
            duration_secs: None,
        };
        assert_eq!(rows, [song.clone()]);
        let page = json!({"onResponseReceivedActions":[{"appendContinuationItemsAction":{"continuationItems":[row(),{
            "continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"new-style"}}}
        }]}}]});
        let cursor = continuation_page(&page, &mut rows, None).unwrap().unwrap();
        assert!(!cursor.legacy);
        assert_eq!(cursor.token, "new-style");
        assert_eq!(rows, [song.clone(), song]);
    }

    #[test]
    fn invalid_import_preserves_original_client_and_pre_cancel_never_opens_login() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        let path = tmp.path().join("download.json");
        let cred = json!({"client_id":client().id,"client_secret":client().secret});
        fs::write(&path, json!({"installed":cred}).to_string()).unwrap();
        music.import_client(&path).unwrap();
        fs::write(&path, json!({"web":cred}).to_string()).unwrap();
        assert!(music.import_client(&path).is_err());
        let data = read_json(&music.dir().unwrap().join("client.json"), true)
            .unwrap()
            .unwrap();
        assert_eq!(
            Credentials::from_json(&data).unwrap().secret,
            client().secret
        );
        let cancel = AtomicBool::new(true);
        assert!(music.login(|_, _| panic!("cancelled"), &cancel).is_err());
        assert!(music.library().unwrap_err().is_expired());
    }

    #[test]
    fn web_cookie_session_signs_sapisidhash_rotates_cookies_and_cleans_up_on_logout() {
        let tmp = tempfile::tempdir().unwrap();
        let mut music = Music::new();
        music.dir = Some(tmp.path().join("reloc"));
        // Seed an existing client.json and stale oauth.json to prove logout keeps client.json
        // and web login removes stale oauth.json.
        let dir = music.dir().unwrap().to_path_buf();
        write_json(
            &dir.join("client.json"),
            &json!({"client_id": client().id, "client_secret": client().secret}),
        )
        .unwrap();
        write_json(
            &dir.join("oauth.json"),
            &json!({"client_id": client().id, "refresh_token": "old-oauth"}),
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        music.wire.music_base = base;
        music.wire.client = Ok(Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap());
        let account = json!({
            "responseContext": {"visitorData": "Cgt2aXNpdG9yMTIz"},
            "actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {"header": {
                "activeAccountHeaderRenderer": {"accountName": {"runs": [{"text": "DirectListener"}]}}
            }}}}}]
        });
        let playlist_page = json!({
            "contents": {"twoColumnBrowseResultsRenderer": {"secondaryContents": {"sectionListRenderer": {
                "contents": [
                    {"musicPlaylistShelfRenderer": {"contents": [row()]}},
                    {"musicShelfRenderer": {"title": {"runs": [{"text": "Suggestions"}]}, "contents": [row()]}}
                ]
            }}}}
        });
        let replies = vec![
            (
                "account/account_menu",
                200u16,
                Some("Set-Cookie: __Secure-3PSIDTS=rotated-ts; Path=/; Secure\r\n"),
                account.clone(),
            ),
            ("account/account_menu", 200u16, None, account),
            ("browse", 200u16, None, playlist_page),
            (
                "next",
                200u16,
                None,
                json!({"playerOverlays": {"likeButtonRenderer": {"likeStatus": "LIKE"}}}),
            ),
            ("like/removelike", 200u16, None, json!({"actions": []})),
        ];
        let server = std::thread::spawn(move || {
            for (idx, (endpoint, status, extra_hdr, body_val)) in replies.into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!("POST /{endpoint}")), "{line}");
                let mut size = 0usize;
                let mut has_sapisidhash = false;
                let mut cookie_hdr = String::new();
                let mut client_name = String::new();
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            size = v.trim().parse().unwrap();
                        } else if k.eq_ignore_ascii_case("authorization") {
                            has_sapisidhash = v.trim().starts_with("SAPISIDHASH ");
                        } else if k.eq_ignore_ascii_case("cookie") {
                            cookie_hdr = v.trim().to_owned();
                        } else if k.eq_ignore_ascii_case("x-youtube-client-name") {
                            client_name = v.trim().to_owned();
                        }
                    }
                }
                let mut req_body = vec![0u8; size];
                reader.read_exact(&mut req_body).unwrap();
                assert!(has_sapisidhash, "expected SAPISIDHASH on {endpoint}");
                assert_eq!(client_name, "67");
                if idx >= 1 {
                    assert!(cookie_hdr.contains("__Secure-3PSIDTS=rotated-ts"));
                }
                let body = body_val.to_string();
                let extra = extra_hdr.unwrap_or("");
                write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        music
            .login_cookie("curl 'https://music.youtube.com/' -H 'cookie: SAPISID=test-sid; SID=s1'")
            .unwrap();
        assert!(dir.join("web.json").exists());
        assert!(!dir.join("oauth.json").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                dir.join("web.json")
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        // Restore picks up persisted web.json including rotated Set-Cookie & visitorData.
        assert!(music.restore().unwrap());
        let pl = Playlist {
            id: "PL123".into(),
            title: "Mix".into(),
            count: None,
            cover: None,
        };
        let tracks = music.playlist_tracks(&pl).unwrap();
        assert_eq!(tracks.len(), 1, "Suggestions shelf must be skipped");
        assert!(music.like_state("abc_def-123").unwrap());
        music.set_like("abc_def-123", false).unwrap();
        music.logout().unwrap();
        assert!(!dir.join("web.json").exists());
        assert!(dir.join("client.json").exists());
        server.join().unwrap();
    }
}
