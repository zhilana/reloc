//! A headless mpv process, controlled over its newline-delimited JSON IPC protocol.
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const IPC_ERROR: &str = "Lost connection to mpv. Try playing again.";
const EXTRACT_ERROR: &str =
    "Track unavailable or restricted. Check network, update yt-dlp, and install Deno.";
const STREAM_ERROR: &str = "Audio stream failed. Check your network and audio device, then retry.";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum State {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Error,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub state: State,
    pub elapsed: f64,
    pub duration: f64,
    pub volume: i32,
    pub muted: bool,
    pub error: String,
}

impl Snapshot {
    fn idle(volume: i32, muted: bool) -> Self {
        Self {
            state: State::Idle,
            elapsed: 0.,
            duration: 0.,
            volume,
            muted,
            error: String::new(),
        }
    }

    fn fail(&mut self, msg: &str) {
        self.state = State::Error;
        self.error = msg.to_owned();
    }
}

// Do not let an old loadfile reply, end-file, or file-loaded advance the new queue item.
// The video ID itself isn't sufficient: consecutive selections can name the same track.
struct Track {
    snap: Snapshot,
    request: i64,
    wanted_entry: Option<i64>,
    event_entry: Option<i64>,
    paused: bool,
    extraction_failed: bool,
}

impl Track {
    fn new(volume: i32, muted: bool) -> Self {
        Self {
            snap: Snapshot::idle(volume, muted),
            request: 3,
            wanted_entry: None,
            event_entry: None,
            paused: false,
            extraction_failed: false,
        }
    }

    fn reset(&mut self) {
        let next = self.request + 1;
        *self = Self::new(self.snap.volume, self.snap.muted);
        self.request = next;
    }

    fn event(&mut self, msg: Value) {
        let request = msg["request_id"].as_i64();
        if request == Some(self.request) && self.snap.state == State::Loading {
            self.wanted_entry = msg["data"]["playlist_entry_id"].as_i64();
            if self.wanted_entry.is_none() {
                self.snap.fail(
                    "mpv could not open this track. Install mpv 0.35 or newer and try again.",
                );
            }
            return;
        }
        let active = self.wanted_entry.is_some() && self.event_entry == self.wanted_entry;
        if request == Some(1) && active && msg["error"] != "success" {
            self.snap.error = "Seeking is not supported on this stream.".into();
        }
        let id = msg["playlist_entry_id"].as_i64();
        match msg["event"].as_str() {
            Some("start-file") => self.event_entry = id,
            Some("file-loaded") if active => {
                self.snap.state = if self.paused {
                    State::Paused
                } else {
                    State::Playing
                };
            }
            Some("property-change") if active => {
                if let Some(seconds) = msg["data"].as_f64() {
                    match msg["name"].as_str() {
                        Some("time-pos") => self.snap.elapsed = seconds.max(0.),
                        Some("duration") => self.snap.duration = seconds.max(0.),
                        _ => (),
                    }
                }
            }
            Some("log-message") if active && msg["prefix"] == "ytdl_hook" => {
                self.extraction_failed = true; // Never expose logs: signed URLs, headers, ANSI, etc.
            }
            Some("end-file") if id.is_some() && id == self.wanted_entry => {
                self.wanted_entry = None;
                match msg["reason"].as_str() {
                    Some("eof") => {
                        self.snap.state = State::Ended;
                        if self.snap.duration > 0. {
                            self.snap.elapsed = self.snap.duration;
                        }
                        self.snap.error.clear();
                    }
                    Some("redirect") => {
                        self.wanted_entry = msg["playlist_insert_id"].as_i64();
                        if self.wanted_entry.is_none() {
                            self.snap.fail(STREAM_ERROR);
                        }
                    }
                    Some("error") if self.extraction_failed => self.snap.fail(EXTRACT_ERROR),
                    Some("error") => self.snap.fail(STREAM_ERROR),
                    _ => self.reset(),
                }
            }
            _ => (),
        }
    }
}

fn executable(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    let sibling = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned));
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs = sibling.into_iter().chain(env::split_paths(&path));
    #[cfg(target_os = "linux")]
    let dirs = dirs.chain(
        std::iter::once_with(|| {
            directories::BaseDirs::new().and_then(|dirs| dirs.executable_dir().map(Path::to_owned))
        })
        .flatten(),
    );
    dirs.filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|p| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(windows)]
            {
                p.is_file()
            }
        })
}

#[cfg(unix)]
mod ipc {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    pub type Stream = std::os::unix::net::UnixStream;

    pub fn endpoint() -> io::Result<(TempDir, PathBuf)> {
        let dir = tempfile::Builder::new()
            .prefix("reloc-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let socket = dir.path().join("mpv");
        Ok((dir, socket))
    }
    pub fn connect(path: &Path) -> io::Result<Stream> {
        let s = Stream::connect(path)?;
        s.set_nonblocking(true)?;
        Ok(s)
    }
    pub fn read(s: &mut Stream, buf: &mut [u8]) -> io::Result<usize> {
        s.read(buf)
    }
}

#[cfg(windows)]
mod ipc {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    pub type Stream = std::fs::File;

    pub fn endpoint() -> io::Result<(TempDir, PathBuf)> {
        let dir = tempfile::Builder::new()
            .prefix("reloc-")
            .rand_bytes(20)
            .tempdir()?;
        let pipe = Path::new(r"\\.\pipe").join(dir.path().file_name().unwrap());
        Ok((dir, pipe))
    }
    pub fn connect(path: &Path) -> io::Result<Stream> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
    }
    pub fn read(s: &mut Stream, buf: &mut [u8]) -> io::Result<usize> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn PeekNamedPipe(
                pipe: *mut c_void,
                data: *mut c_void,
                size: u32,
                read: *mut u32,
                available: *mut u32,
                left: *mut u32,
            ) -> i32;
        }
        let mut available = 0;
        // One reader owns this live pipe handle. Query queued bytes without blocking the TUI.
        if unsafe {
            PeekNamedPipe(
                s.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = buf.len().min(available as usize);
        s.read(&mut buf[..n])
    }
}

struct Player {
    child: Child,
    wire: ipc::Stream,
    partial: Vec<u8>,
    _dir: TempDir,
}

impl Player {
    fn start(volume: i32, muted: bool, output: Option<&str>) -> Result<Self, &'static str> {
        let mpv =
            executable("mpv").ok_or("Install mpv and add it to PATH or place it next to Reloc.")?;
        let ytdlp = executable("yt-dlp")
            .ok_or("Install yt-dlp and add it to PATH or place it next to Reloc.")?;
        // ytdl_hook treats this option as a platform-delimited list of executables.
        if ytdlp
            .as_os_str()
            .as_encoded_bytes()
            .contains(&if cfg!(windows) { b';' } else { b':' })
        {
            return Err("Move yt-dlp to a directory without PATH list separators.");
        }
        let (dir, path) = ipc::endpoint()
            .map_err(|_| "Could not create audio IPC socket. Check your temp directory.")?;
        let mut socket = OsString::from("--input-ipc-server=");
        socket.push(path.as_os_str());
        let mut extractor = OsString::from("--script-opts-append=ytdl_hook-ytdl_path=");
        extractor.push(ytdlp.as_os_str());
        let mut cmd = Command::new(mpv);
        cmd.args([
            "--no-config",
            "--load-scripts=no",
            "--no-terminal",
            "--idle=yes",
            "--vid=no",
            "--no-sub",
            "--force-window=no",
            "--audio-display=no",
            "--no-osc",
            "--no-osd-bar",
            "--no-input-default-bindings",
            "--no-input-terminal",
            "--keep-open=no",
            "--cache=yes",
            "--demuxer-max-bytes=4MiB",
            "--demuxer-max-back-bytes=1MiB",
            "--demuxer-readahead-secs=15",
            "--audio-buffer=0.2",
            "--ytdl=yes",
            "--network-timeout=15",
            "--ytdl-format=bestaudio/best",
            "--script-opts=ytdl_hook-all_formats=no",
            "--ytdl-raw-options=ignore-config=,socket-timeout=15,sub-langs=-all",
        ])
        .arg(socket)
        .arg(extractor)
        .arg(format!("--volume={volume}"))
        .arg(if muted { "--mute=yes" } else { "--mute=no" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if let Some(driver) = output {
            cmd.arg(format!("--ao={driver}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            #[cfg(target_os = "linux")]
            {
                let parent = unsafe { libc::getpid() };
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if libc::getppid() != parent {
                            libc::_exit(1);
                        }
                        Ok(())
                    });
                }
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|_| "Could not start mpv. Check permissions and installation.")?;
        let until = Instant::now() + Duration::from_secs(3);
        let wire = loop {
            if let Ok(wire) = ipc::connect(&path) {
                break wire;
            }
            if !matches!(child.try_wait(), Ok(None)) || Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                return Err(
                    "Could not open mpv IPC. Install mpv 0.35+ with Lua and check your temp directory.",
                );
            }
            sleep(Duration::from_millis(10));
        };
        let mut p = Self {
            child,
            wire,
            partial: Vec::new(),
            _dir: dir,
        };
        for (id, name) in [(1, "time-pos"), (2, "duration")] {
            p.send(json!(["observe_property", id, name]), 0)
                .map_err(|_| IPC_ERROR)?;
        }
        p.send(json!(["request_log_messages", "error"]), 0)
            .map_err(|_| IPC_ERROR)?;
        Ok(p)
    }

    fn send(&mut self, command: Value, request_id: i64) -> io::Result<()> {
        let mut bytes =
            serde_json::to_vec(&json!({ "command": command, "request_id": request_id }))?;
        bytes.push(b'\n');
        self.wire.write_all(&bytes)
    }

    fn drain(&mut self, track: &mut Track) -> io::Result<()> {
        let mut buf = [0; 8192];
        loop {
            let n = match ipc::read(&mut self.wire, &mut buf) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            for part in buf[..n].split_inclusive(|&b| b == b'\n') {
                self.partial.extend_from_slice(part);
                if part.ends_with(b"\n") {
                    track.event(serde_json::from_slice(&self.partial)?);
                    self.partial.clear();
                }
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Silence audio immediately, then let mpv cancel its extractor and unlink the socket.
        let _ = self.send(json!(["stop"]), 0);
        let _ = self.send(json!(["quit"]), 0);
        let until = Instant::now() + Duration::from_millis(400);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < until => sleep(Duration::from_millis(10)),
                _ => break,
            }
        }
        // If mpv's IPC loop is stuck, stop its extractor descendants too.
        #[cfg(unix)]
        {
            // The child was spawned as a process-group leader and has not been reaped.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(root) = env::var_os("SystemRoot") {
            use std::os::windows::process::CommandExt;
            let _ = Command::new(PathBuf::from(root).join("System32/taskkill.exe"))
                .args(["/T", "/F", "/PID"])
                .arg(self.child.id().to_string())
                .creation_flags(0x08000000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Audio {
    player: Option<Player>,
    track: Track,
}

impl Audio {
    pub fn new() -> Self {
        Self {
            player: None,
            track: Track::new(80, false),
        }
    }

    pub fn play(&mut self, id: &str) {
        if id.len() != 11
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            self.stop();
            self.track
                .snap
                .fail("Invalid YouTube video ID. Choose another track.");
            return;
        }
        self.load(
            &format!("ytdl://https://www.youtube.com/watch?v={id}"),
            None,
        );
    }

    fn load(&mut self, url: &str, output: Option<&str>) {
        self.track.reset();
        if self.player.is_none() {
            match Player::start(self.track.snap.volume, self.track.snap.muted, output) {
                Ok(player) => self.player = Some(player),
                Err(msg) => {
                    self.track.snap.fail(msg);
                    return;
                }
            }
        }
        self.track.snap.state = State::Loading;
        self.send(json!(["set_property", "pause", false]), 0);
        self.send(json!(["loadfile", url, "replace"]), self.track.request);
    }

    fn send(&mut self, command: Value, request: i64) {
        if let Some(p) = self.player.as_mut() {
            if p.send(command, request).is_err() {
                self.player = None;
                self.track.snap.fail(IPC_ERROR);
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        let state = self.track.snap.state;
        if matches!(state, State::Loading | State::Playing | State::Paused) {
            self.track.paused = paused;
            if state != State::Loading {
                self.track.snap.state = if paused {
                    State::Paused
                } else {
                    State::Playing
                };
            }
            self.send(json!(["set_property", "pause", paused]), 0);
        }
    }

    pub fn toggle(&mut self) {
        self.set_paused(!self.track.paused);
    }

    pub fn seek(&mut self, delta: i64) {
        if matches!(self.track.snap.state, State::Playing | State::Paused) {
            self.send(json!(["seek", delta, "relative+exact"]), 1);
        }
    }

    pub fn set_volume(&mut self, value: i32) {
        let value = value.clamp(0, 100);
        self.track.snap.volume = value;
        if value > 0 && self.track.snap.muted {
            self.track.snap.muted = false;
            self.send(json!(["set_property", "mute", false]), 0);
        }
        self.send(json!(["set_property", "volume", value]), 0);
    }

    pub fn volume(&mut self, delta: i32) {
        self.set_volume(self.track.snap.volume.saturating_add(delta));
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.track.snap.muted = muted;
        self.send(json!(["set_property", "mute", muted]), 0);
    }

    pub fn toggle_mute(&mut self) {
        if self.track.snap.muted {
            self.set_muted(false);
            if self.track.snap.volume == 0 {
                self.set_volume(50);
            }
        } else {
            self.set_muted(true);
        }
    }

    pub fn stop(&mut self) {
        self.track.reset();
        self.send(json!(["stop"]), 0);
    }

    pub fn snapshot(&mut self) -> Snapshot {
        if let Some(p) = self.player.as_mut() {
            if p.drain(&mut self.track).is_err() {
                self.player = None;
                self.track.snap.fail(IPC_ERROR);
            }
        }
        self.track.snap.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_eof_after_replace_or_stop_does_not_advance_the_queue() {
        let mut track = Track::new(60, false);
        for id in [12, 13] {
            track.reset();
            track.snap.state = State::Loading;
            track.event(json!({"request_id":track.request,"data":{"playlist_entry_id":id}}));
            if id == 13 {
                track.event(json!({"event":"start-file","playlist_entry_id":12}));
                track.event(json!({"event":"file-loaded"}));
                track.event(json!({"event":"end-file","reason":"eof","playlist_entry_id":12}));
                assert_eq!(track.snap.state, State::Loading);
            }
            track.event(json!({"event":"start-file","playlist_entry_id":id}));
            track.event(json!({"event":"file-loaded"}));
            assert_eq!(track.snap.state, State::Playing);
        }
        track.reset();
        track.event(json!({"event":"end-file","reason":"eof","playlist_entry_id":13}));
        assert_eq!(track.snap.state, State::Idle);
    }

    #[test]
    fn extractor_errors_are_actionable_and_do_not_expose_logs() {
        let mut track = Track::new(90, false);
        track.snap.state = State::Loading;
        track.event(json!({"request_id":track.request,"data":{"playlist_entry_id":2}}));
        track.event(json!({"event":"start-file","playlist_entry_id":2}));
        track.event(
            json!({"event":"log-message","prefix":"ytdl_hook","text":"\u{1b}[2J?secret=token"}),
        );
        track.event(json!({"event":"end-file","playlist_entry_id":2,"reason":"error"}));
        assert_eq!(track.snap.state, State::Error);
        assert!(track.snap.error.contains("yt-dlp"));
        assert!(!track.snap.error.contains("token"));
        assert!(!track.snap.error.contains('\u{1b}'));
    }

    #[test]
    fn rejects_paths_as_tracks_and_clamps_volume_even_without_mpv() {
        let mut audio = Audio::new();
        audio.play("../test.wav");
        assert_eq!(audio.snapshot().state, State::Error);
        assert!(audio.snapshot().error.contains("ID"));
        audio.volume(i32::MAX);
        assert_eq!(audio.snapshot().volume, 100);
        audio.volume(i32::MIN);
        assert_eq!(audio.snapshot().volume, 0);
        assert!(audio.player.is_none());
    }

    #[test]
    fn mute_preserves_volume_and_raising_volume_unmutes() {
        let mut audio = Audio::new();
        audio.set_volume(75);
        assert!(!audio.snapshot().muted);

        audio.toggle_mute();
        let s = audio.snapshot();
        assert!(s.muted);
        assert_eq!(s.volume, 75);

        audio.toggle_mute();
        let s = audio.snapshot();
        assert!(!s.muted);
        assert_eq!(s.volume, 75);

        audio.set_muted(true);
        audio.volume(5);
        let s = audio.snapshot();
        assert!(!s.muted);
        assert_eq!(s.volume, 80);

        // Unmuting at 0% restores an audible default level.
        audio.set_volume(0);
        audio.set_muted(true);
        audio.toggle_mute();
        let s = audio.snapshot();
        assert!(!s.muted);
        assert_eq!(s.volume, 50);
    }

    // An HTML page rather than a direct media URL: mpv must actually invoke yt-dlp
    // to find the WAV. No Google account, external network, window, or speakers.
    #[test]
    #[ignore = "requires mpv and yt-dlp executables"]
    fn native_loopback_playback() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::thread;

        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let url = format!("ytdl://http://{}/song.html", server.local_addr().unwrap());
        let (stop, stopped) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let bytes = 8000u32 * 2 * 4;
            let mut wave = b"RIFF".to_vec();
            wave.extend_from_slice(&(36 + bytes).to_le_bytes());
            wave.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
            wave.extend_from_slice(&8000u32.to_le_bytes());
            wave.extend_from_slice(&16000u32.to_le_bytes());
            wave.extend_from_slice(b"\x02\0\x10\0data");
            wave.extend_from_slice(&bytes.to_le_bytes());
            wave.resize(wave.len() + bytes as usize, 0);
            while matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                let mut conn = match server.accept() {
                    Ok((conn, _)) => conn,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                conn.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut headers = BufReader::new(&conn).lines();
                let Some(Ok(request)) = headers.next() else {
                    continue;
                };
                let (mime, content): (&str, &[u8]) = if request.contains("/song.html") {
                    ("text/html", b"<!doctype html><title>Track</title><audio controls src='/track.wav'></audio>")
                } else {
                    ("audio/wav", &wave)
                };
                let mut offset = 0;
                for header in headers.map_while(Result::ok).take_while(|h| !h.is_empty()) {
                    if let Some(range) = header.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        offset = range.split('-').next().unwrap_or("").parse().unwrap_or(0);
                    }
                }
                let from = offset.min(content.len());
                let status = if from == 0 {
                    "200 OK"
                } else {
                    "206 Partial Content"
                };
                let _ = write!(
                    conn,
                    "HTTP/1.0 {status}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\n"
                );
                if from > 0 {
                    let _ = write!(
                        conn,
                        "Content-Range: bytes {from}-{}/{}\r\n",
                        content.len() - 1,
                        content.len()
                    );
                }
                let _ = write!(
                    conn,
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    content.len() - from
                );
                if !request.starts_with("HEAD ") {
                    let _ = conn.write_all(&content[from..]);
                }
            }
        });

        let mut audio = Audio::new();
        audio.load(&url, Some("null"));
        let wait = |audio: &mut Audio, predicate: fn(&Snapshot) -> bool| {
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                let s = audio.snapshot();
                assert_ne!(s.state, State::Error, "{}", s.error);
                if predicate(&s) {
                    return s;
                }
                assert!(Instant::now() < until, "timed out; last snapshot: {s:?}");
                sleep(Duration::from_millis(20));
            }
        };
        wait(&mut audio, |s| {
            s.state == State::Playing && s.duration >= 3.9
        });
        audio.toggle();
        audio.seek(1);
        wait(&mut audio, |s| s.state == State::Paused && s.elapsed >= 0.9);
        audio.toggle();
        let end = wait(&mut audio, |s| s.state == State::Ended);
        assert!((end.elapsed - 4.).abs() < 0.1);
        drop(audio);
        drop(stop);
        worker.join().unwrap();
    }
}
