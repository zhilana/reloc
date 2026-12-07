//! Native Linux Discord Rich Presence over local Unix domain IPC (`discord-ipc-0..9`).
//!
//! Pure stdlib + `serde_json` (zero extra crates). Supports standard Linux Discord,
//! Flatpak (Discord / Canary / PTB / Vesktop / Equibop), Snap, and `/tmp` sockets.
//! Lazy worker thread starts only when signed in and enabled; clears presence and
//! closes the socket cleanly on pause, stop, toggle-off, sign-out, or exit.

use crate::{audio::State, deck::Deck};

/// Reloc's registered Discord Application ID.
/// Override with `RELOC_DISCORD_CLIENT_ID` env var or `discord_client_id` in `state.json`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const DEFAULT_CLIENT_ID: &str = "1534155470489518232";

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const RELOC_URL: &str = "https://github.com/zhilana/reloc";

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub elapsed_secs: u64,
    pub duration_secs: u64,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Presence {
    pub fn from_deck(deck: &Deck) -> Option<Self> {
        if !deck.live || !deck.discord_rpc || deck.sound.state != State::Playing {
            return None;
        }
        let track = deck.now()?;
        let duration_secs = if deck.sound.duration > 0. {
            deck.sound.duration.round().max(0.) as u64
        } else {
            u64::from(track.duration_secs.unwrap_or(0))
        };
        let elapsed_secs = deck.sound.elapsed.max(0.).floor() as u64;
        Some(Self {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            cover: track.cover.clone(),
            elapsed_secs,
            duration_secs,
        })
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn valid_client_id(raw: &str) -> bool {
    let s = raw.trim();
    (17..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn resolve_client_id(configured: Option<&str>) -> String {
    if let Ok(env_id) = std::env::var("RELOC_DISCORD_CLIENT_ID") {
        if valid_client_id(&env_id) {
            return env_id.trim().to_owned();
        }
    }
    if let Some(cfg_id) = configured.filter(|s| valid_client_id(s)) {
        return cfg_id.trim().to_owned();
    }
    DEFAULT_CLIENT_ID.to_owned()
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        env,
        io::{self, Read, Write},
        os::unix::net::UnixStream,
        path::PathBuf,
        sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
        thread::{self, JoinHandle},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const OP_HANDSHAKE: u32 = 0;
    const OP_FRAME: u32 = 1;
    const OP_CLOSE: u32 = 2;
    const OP_PING: u32 = 3;
    const OP_PONG: u32 = 4;

    const MAX_FRAME_BYTES: usize = 256 * 1024;
    const IO_TIMEOUT: Duration = Duration::from_secs(2);
    const RETRY_BASE: Duration = Duration::from_secs(5);
    const RETRY_MAX: Duration = Duration::from_secs(15);

    enum Msg {
        Set {
            client_id: String,
            presence: Option<Presence>,
        },
        Disable,
        Shutdown,
    }

    pub struct DiscordRpc {
        tx: Option<Sender<Msg>>,
        join: Option<JoinHandle<()>>,
        last_enabled: bool,
        last_client_id: String,
        last_presence: Option<Presence>,
        anchor: Option<(Instant, f64)>,
    }

    impl DiscordRpc {
        pub fn new() -> Self {
            Self {
                tx: None,
                join: None,
                last_enabled: false,
                last_client_id: String::new(),
                last_presence: None,
                anchor: None,
            }
        }

        fn ensure_started(&mut self) {
            if self.tx.is_some() {
                return;
            }
            let (tx, rx) = mpsc::channel();
            let handle = thread::Builder::new()
                .name("reloc-discord-rpc".into())
                .spawn(move || run_worker(rx))
                .ok();
            if let Some(join) = handle {
                self.tx = Some(tx);
                self.join = Some(join);
            }
        }

        pub fn sync(&mut self, deck: &Deck) {
            let enabled = deck.live && deck.discord_rpc;
            if !enabled {
                if self.last_enabled {
                    self.last_enabled = false;
                    self.last_presence = None;
                    self.anchor = None;
                    if let Some(tx) = &self.tx {
                        let _ = tx.send(Msg::Disable);
                    }
                }
                return;
            }

            self.ensure_started();
            let client_id = resolve_client_id(deck.discord_client_id());
            let next = Presence::from_deck(deck);

            let meta_changed = !self.last_enabled
                || client_id != self.last_client_id
                || match (&self.last_presence, &next) {
                    (None, None) => false,
                    (Some(_), None) | (None, Some(_)) => true,
                    (Some(a), Some(b)) => {
                        a.video_id != b.video_id
                            || a.title != b.title
                            || a.artist != b.artist
                            || a.album != b.album
                            || a.cover != b.cover
                            || (a.duration_secs == 0 && b.duration_secs > 0)
                            || a.duration_secs.abs_diff(b.duration_secs) >= 2
                    }
                };

            let seeked = if !meta_changed {
                if let (Some((t0, e0)), Some(_)) = (self.anchor, &next) {
                    let expected = e0 + t0.elapsed().as_secs_f64();
                    (deck.sound.elapsed.max(0.) - expected).abs() >= 3.0
                } else {
                    false
                }
            } else {
                false
            };

            if meta_changed || seeked {
                self.last_enabled = true;
                self.last_client_id = client_id.clone();
                self.last_presence = next.clone();
                self.anchor = next
                    .as_ref()
                    .map(|_| (Instant::now(), deck.sound.elapsed.max(0.)));
                if let Some(tx) = &self.tx {
                    if tx
                        .send(Msg::Set {
                            client_id,
                            presence: next,
                        })
                        .is_err()
                    {
                        self.tx = None;
                    }
                }
            }
        }
    }

    impl Drop for DiscordRpc {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Msg::Shutdown);
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    struct Conn {
        stream: UnixStream,
        client_id: String,
        nonce: u64,
    }

    impl Conn {
        fn connect(client_id: &str) -> io::Result<Self> {
            let mut last_err = io::Error::from(io::ErrorKind::NotFound);
            for path in socket_candidates() {
                match UnixStream::connect(&path) {
                    Ok(stream) => {
                        stream.set_read_timeout(Some(IO_TIMEOUT))?;
                        stream.set_write_timeout(Some(IO_TIMEOUT))?;
                        let mut conn = Self {
                            stream,
                            client_id: client_id.to_owned(),
                            nonce: 1,
                        };
                        match conn.handshake() {
                            Ok(()) => return Ok(conn),
                            Err(e) => last_err = e,
                        }
                    }
                    Err(e) => last_err = e,
                }
            }
            Err(last_err)
        }

        fn handshake(&mut self) -> io::Result<()> {
            let payload = json!({
                "v": 1,
                "client_id": self.client_id,
            });
            write_frame(&mut self.stream, OP_HANDSHAKE, &payload)?;
            loop {
                let (op, body) = read_frame(&mut self.stream)?;
                match op {
                    OP_PING => write_frame(&mut self.stream, OP_PONG, &body)?,
                    OP_CLOSE => return Err(io::Error::from(io::ErrorKind::ConnectionReset)),
                    OP_FRAME => {
                        if body["evt"].as_str() == Some("READY") {
                            return Ok(());
                        }
                        return Err(io::Error::other("Discord IPC handshake rejected"));
                    }
                    _ => (),
                }
            }
        }

        fn set_activity(&mut self, presence: Option<&Presence>) -> io::Result<()> {
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let nonce = self.next_nonce();
            let payload = build_activity_frame(std::process::id(), &nonce, presence, now_secs);
            write_frame(&mut self.stream, OP_FRAME, &payload)?;
            loop {
                let (op, body) = read_frame(&mut self.stream)?;
                match op {
                    OP_PING => write_frame(&mut self.stream, OP_PONG, &body)?,
                    OP_CLOSE => return Err(io::Error::from(io::ErrorKind::ConnectionReset)),
                    OP_FRAME => {
                        if body["nonce"].as_str() == Some(nonce.as_str()) {
                            if body["evt"].as_str() == Some("ERROR") {
                                return Err(io::Error::other("Discord rejected SET_ACTIVITY"));
                            }
                            return Ok(());
                        }
                    }
                    _ => (),
                }
            }
        }

        fn close(mut self) {
            let _ = self.set_activity(None);
            let _ = write_frame(&mut self.stream, OP_CLOSE, &json!({}));
        }

        fn next_nonce(&mut self) -> String {
            let n = self.nonce;
            self.nonce = self.nonce.wrapping_add(1);
            format!("reloc-{}-{n}", std::process::id())
        }
    }

    fn run_worker(rx: Receiver<Msg>) {
        let mut conn: Option<Conn> = None;
        let mut enabled = false;
        let mut wanted_id = String::new();
        let mut wanted_presence: Option<Presence> = None;
        let mut retry_delay = RETRY_BASE;
        let mut next_retry: Option<Instant> = None;

        loop {
            let msg = if let Some(at) = next_retry {
                let wait = at.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                }
            };

            // Coalesce burst updates so only the freshest track/seek hits Discord IPC.
            let mut latest = msg;
            while let Ok(next) = rx.try_recv() {
                let shutdown = matches!(next, Msg::Shutdown);
                latest = Some(next);
                if shutdown {
                    break;
                }
            }

            if let Some(cmd) = latest {
                match cmd {
                    Msg::Shutdown => {
                        if let Some(c) = conn.take() {
                            c.close();
                        }
                        break;
                    }
                    Msg::Disable => {
                        enabled = false;
                        wanted_presence = None;
                        next_retry = None;
                        retry_delay = RETRY_BASE;
                        if let Some(c) = conn.take() {
                            c.close();
                        }
                        continue;
                    }
                    Msg::Set {
                        client_id,
                        presence,
                    } => {
                        enabled = true;
                        if conn.as_ref().is_some_and(|c| c.client_id != client_id) {
                            if let Some(c) = conn.take() {
                                c.close();
                            }
                        }
                        wanted_id = client_id;
                        wanted_presence = presence;
                        if wanted_presence.is_some() {
                            next_retry = None;
                        }
                    }
                }
            }

            if !enabled {
                continue;
            }

            // Don't connect to Discord solely to send an empty clear when nothing is playing.
            if wanted_presence.is_none() && conn.is_none() {
                next_retry = None;
                continue;
            }

            if conn.is_none() {
                match Conn::connect(&wanted_id) {
                    Ok(c) => {
                        conn = Some(c);
                        retry_delay = RETRY_BASE;
                        next_retry = None;
                    }
                    Err(_) => {
                        next_retry = Some(Instant::now() + retry_delay);
                        retry_delay = (retry_delay + Duration::from_secs(5)).min(RETRY_MAX);
                        continue;
                    }
                }
            }

            if let Some(c) = conn.as_mut() {
                if c.set_activity(wanted_presence.as_ref()).is_err() {
                    conn = None;
                    if wanted_presence.is_some() {
                        next_retry = Some(Instant::now() + retry_delay);
                        retry_delay = (retry_delay + Duration::from_secs(5)).min(RETRY_MAX);
                    }
                } else {
                    next_retry = None;
                }
            }
        }
    }

    fn socket_candidates() -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut push_dir = |p: PathBuf| {
            if !p.as_os_str().is_empty() && !dirs.contains(&p) {
                dirs.push(p);
            }
        };

        if let Some(custom) = env::var_os("RELOC_DISCORD_IPC_DIR") {
            push_dir(PathBuf::from(custom));
        } else {
            if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
                let base = PathBuf::from(runtime);
                push_dir(base.clone());
                for sub in [
                    "app/com.discordapp.Discord",
                    "app/com.discordapp.DiscordCanary",
                    "app/com.discordapp.DiscordPTB",
                    "app/dev.vencord.Vesktop",
                    "app/io.github.equicord.equibop",
                    "snap.discord",
                ] {
                    push_dir(base.join(sub));
                }
            }
            for var in ["TMPDIR", "TMP", "TEMP"] {
                if let Some(val) = env::var_os(var) {
                    push_dir(PathBuf::from(val));
                }
            }
            push_dir(PathBuf::from("/tmp"));
        }

        let mut sockets = Vec::with_capacity(dirs.len() * 10);
        for dir in dirs {
            for slot in 0..10 {
                sockets.push(dir.join(format!("discord-ipc-{slot}")));
            }
        }
        sockets
    }

    fn write_frame(stream: &mut UnixStream, opcode: u32, payload: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "IPC payload too large"))?;
        let mut frame = Vec::with_capacity(8 + bytes.len());
        frame.extend_from_slice(&opcode.to_le_bytes());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&bytes);
        stream.write_all(&frame)?;
        stream.flush()
    }

    fn read_frame(stream: &mut UnixStream) -> io::Result<(u32, Value)> {
        let mut hdr = [0u8; 8];
        stream.read_exact(&mut hdr)?;
        let opcode = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Discord IPC frame exceeds size limit",
            ));
        }
        let mut buf = vec![0u8; len];
        stream.read_exact(&mut buf)?;
        let value = if buf.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        };
        Ok((opcode, value))
    }

    /// Truncate UTF-8 cleanly to `max_bytes` and pad to >= 2 chars (Discord IPC minimum).
    fn clamp_field(raw: &str, max_bytes: usize) -> String {
        let trimmed = raw.trim();
        let mut out = String::new();
        for ch in trimmed.chars() {
            if ch.is_control() {
                continue;
            }
            if out.len() + ch.len_utf8() > max_bytes {
                break;
            }
            out.push(ch);
        }
        while out.chars().count() < 2 {
            out.push(' ');
        }
        out
    }

    fn build_activity_frame(
        pid: u32,
        nonce: &str,
        presence: Option<&Presence>,
        now_secs: u64,
    ) -> Value {
        let activity = match presence {
            None => Value::Null,
            Some(p) => {
                let details = clamp_field(&p.title, 128);
                let state = clamp_field(
                    if p.artist.trim().is_empty() {
                        "Unknown artist"
                    } else {
                        &p.artist
                    },
                    128,
                );
                let mut act = json!({
                    "type": 2,
                    "status_display_type": 2,
                    "details": details,
                    "state": state,
                });

                if p.duration_secs > 0 {
                    let elapsed = p.elapsed_secs.min(p.duration_secs);
                    let start = now_secs.saturating_sub(elapsed);
                    let end = start.saturating_add(p.duration_secs);
                    act["timestamps"] = json!({
                        "start": start,
                        "end": end,
                    });
                }

                let large_text = p
                    .album
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| clamp_field(s, 128))
                    .unwrap_or_else(|| "Reloc · YouTube Music".to_owned());
                let mut assets = json!({ "large_text": large_text });
                if let Some(cover) = p
                    .cover
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| u.starts_with("https://") && u.len() <= 256)
                {
                    assets["large_image"] = json!(cover);
                }
                act["assets"] = assets;

                let mut buttons = Vec::with_capacity(2);
                if p.video_id.len() == 11
                    && p.video_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    buttons.push(json!({
                        "label": "Listen on YouTube Music",
                        "url": format!("https://music.youtube.com/watch?v={}", p.video_id),
                    }));
                }
                buttons.push(json!({
                    "label": "Reloc",
                    "url": RELOC_URL,
                }));
                act["buttons"] = Value::Array(buttons);
                act
            }
        };

        json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": pid,
                "activity": activity,
            },
            "nonce": nonce,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::net::UnixListener;

        fn sample_presence() -> Presence {
            Presence {
                video_id: "dQw4w9WgXcQ".into(),
                title: "A".into(), // tests 2-char minimum padding
                artist: "Artist\x1b[31mName".into(),
                album: Some("Darkroom".into()),
                cover: Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".into()),
                elapsed_secs: 42,
                duration_secs: 212,
            }
        }

        #[test]
        fn activity_frame_builds_listening_payload_with_timestamps_art_and_clear() {
            let p = sample_presence();
            let frame = build_activity_frame(999, "n1", Some(&p), 1_700_000_100);
            assert_eq!(frame["cmd"], "SET_ACTIVITY");
            assert_eq!(frame["args"]["pid"], 999);
            let act = &frame["args"]["activity"];
            assert_eq!(act["type"], 2);
            assert_eq!(act["status_display_type"], 2);
            assert_eq!(act["details"], "A ");
            assert_eq!(act["state"], "Artist[31mName");
            assert_eq!(act["timestamps"]["start"], 1_700_000_058);
            assert_eq!(act["timestamps"]["end"], 1_700_000_270);
            assert_eq!(
                act["assets"]["large_image"],
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
            );
            assert_eq!(act["assets"]["large_text"], "Darkroom");
            assert_eq!(
                act["buttons"][0]["url"],
                "https://music.youtube.com/watch?v=dQw4w9WgXcQ"
            );

            let cleared = build_activity_frame(999, "n2", None, 1_700_000_200);
            assert!(cleared["args"]["activity"].is_null());
        }

        #[test]
        fn client_id_validation_rejects_non_snowflakes() {
            assert!(valid_client_id(DEFAULT_CLIENT_ID));
            assert!(!valid_client_id(""));
            assert!(!valid_client_id("12345"));
            assert!(!valid_client_id("154367916696719362a"));
        }

        #[test]
        fn ipc_handshake_ping_set_activity_and_close_over_unix_socket() {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("discord-ipc-0");
            let listener = UnixListener::bind(&sock).unwrap();

            let server = thread::spawn(move || {
                let (mut peer, _) = listener.accept().unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

                // 1. Handshake
                let (op, hs) = read_frame(&mut peer).unwrap();
                assert_eq!(op, OP_HANDSHAKE);
                assert_eq!(hs["v"], 1);
                assert_eq!(hs["client_id"], DEFAULT_CLIENT_ID);
                write_frame(&mut peer, OP_PING, &json!({"ping": 1})).unwrap();
                let (pop, pong) = read_frame(&mut peer).unwrap();
                assert_eq!(pop, OP_PONG);
                assert_eq!(pong["ping"], 1);
                write_frame(
                    &mut peer,
                    OP_FRAME,
                    &json!({"cmd": "DISPATCH", "evt": "READY"}),
                )
                .unwrap();

                // 2. SET_ACTIVITY with track
                let (op, set) = read_frame(&mut peer).unwrap();
                assert_eq!(op, OP_FRAME);
                assert_eq!(set["cmd"], "SET_ACTIVITY");
                assert_eq!(set["args"]["activity"]["type"], 2);
                let nonce = set["nonce"].as_str().unwrap().to_owned();
                write_frame(
                    &mut peer,
                    OP_FRAME,
                    &json!({"cmd": "SET_ACTIVITY", "nonce": nonce}),
                )
                .unwrap();

                // 3. Clear on close + OP_CLOSE
                let (op, clear) = read_frame(&mut peer).unwrap();
                assert_eq!(op, OP_FRAME);
                assert!(clear["args"]["activity"].is_null());
                let nonce = clear["nonce"].as_str().unwrap().to_owned();
                write_frame(
                    &mut peer,
                    OP_FRAME,
                    &json!({"cmd": "SET_ACTIVITY", "nonce": nonce}),
                )
                .unwrap();

                let (op, _) = read_frame(&mut peer).unwrap();
                assert_eq!(op, OP_CLOSE);
            });

            let stream = UnixStream::connect(&sock).unwrap();
            stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
            let mut conn = Conn {
                stream,
                client_id: DEFAULT_CLIENT_ID.into(),
                nonce: 1,
            };
            conn.handshake().unwrap();
            conn.set_activity(Some(&sample_presence())).unwrap();
            conn.close();
            server.join().unwrap();
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    pub struct DiscordRpc;

    impl DiscordRpc {
        pub fn new() -> Self {
            Self
        }
        pub fn sync(&mut self, _deck: &Deck) {}
    }
}

pub use imp::DiscordRpc;
