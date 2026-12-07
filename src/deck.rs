use crate::{
    audio::{Audio, Snapshot, State},
    editor::Editor,
    mpris::MprisCmd,
    music::{
        Album, Music, MusicError, Playlist, RadioContext, Track, core_song_key, primary_artist_key,
        rank_radio,
    },
    sleeve::{DiscHit, VinylPose},
    spectrum::{BANDS, Spectrum},
    state::{self, ArtMode, CodeLang, LyricMode, Repeat, SavedState},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    f32::consts::{PI, TAU},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

enum Source {
    Library,
    Songs(String),
    Albums(Option<String>),
    Release(Album),
    Playlists,
    Playlist(Playlist),
}
enum Items {
    Tracks(Vec<Track>),
    Albums(Vec<Album>),
    Playlists(Vec<Playlist>),
}
enum Request {
    Restore,
    LoginBrowser(Arc<AtomicBool>),
    LoginCookie(String),
    Login(Arc<AtomicBool>),
    Import(String),
    Logout,
    Browse(u64, Source),
    UpNext(u64, u64, String),
    LikeState(u64, String),
    SetLike(u64, String, bool),
}

enum Reply {
    Restored(Result<bool, MusicError>),
    Code(String, String),
    AuthStatus(String),
    SessionKind(&'static str),
    Signed(Result<(), MusicError>),
    Imported(Result<(), MusicError>),
    LoggedOut(Result<(), MusicError>),
    Rows(u64, Result<Items, MusicError>),
    UpNext(u64, u64, String, Result<Vec<Track>, MusicError>),
    LikeState(u64, String, Result<bool, MusicError>),
    Liked(u64, String, bool, Result<(), MusicError>),
}

fn worker(
    latest: Arc<AtomicU64>,
    latest_radio: Arc<AtomicU64>,
) -> (Sender<Request>, Receiver<Reply>) {
    let (tx, work) = mpsc::channel();
    let (updates, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut music = Music::new();
        let mut last_auth = music.auth_label();
        for req in work {
            let result = match req {
                Request::Restore => Reply::Restored(music.restore()),
                Request::LoginBrowser(cancel) => Reply::Signed(music.login_browser(
                    |msg| {
                        let _ = updates.send(Reply::AuthStatus(msg.to_owned()));
                    },
                    &cancel,
                )),
                Request::LoginCookie(raw) => Reply::Signed(music.login_cookie(&raw)),
                Request::Login(cancel) => Reply::Signed(music.login(
                    |url, code| {
                        let _ = updates.send(Reply::Code(url, code));
                    },
                    &cancel,
                )),
                Request::Logout => Reply::LoggedOut(music.logout()),
                Request::Import(path) => Reply::Imported(music.import_client(Path::new(&path))),
                Request::Browse(id, source) => {
                    if id != latest.load(Ordering::Relaxed) {
                        continue;
                    }
                    Reply::Rows(
                        id,
                        match source {
                            Source::Library => music.library().map(Items::Tracks),
                            Source::Songs(q) => music.search(&q).map(Items::Tracks),
                            Source::Albums(q) => music.albums(q.as_deref()).map(Items::Albums),
                            Source::Release(a) => music.album_tracks(&a).map(Items::Tracks),
                            Source::Playlists => music.playlists().map(Items::Playlists),
                            Source::Playlist(p) => music.playlist_tracks(&p).map(Items::Tracks),
                        },
                    )
                }
                Request::UpNext(id, epoch, vid) => {
                    if id != latest_radio.load(Ordering::Relaxed) {
                        continue;
                    }
                    let res = music.up_next(&vid);
                    Reply::UpNext(id, epoch, vid, res)
                }
                Request::LikeState(epoch, vid) => {
                    let res = music.like_state(&vid);
                    Reply::LikeState(epoch, vid, res)
                }
                Request::SetLike(epoch, vid, liked) => {
                    let res = music.set_like(&vid, liked);
                    Reply::Liked(epoch, vid, liked, res)
                }
            };
            if updates.send(result).is_err() {
                break;
            }
            let auth_now = music.auth_label();
            if auth_now != last_auth {
                last_auth = auth_now;
                if updates.send(Reply::SessionKind(auth_now)).is_err() {
                    break;
                }
            }
        }
    });
    (tx, rx)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Page {
    Library,
    Search,
    Queue,
    Albums,
    Release,
    Playlists,
    Playlist,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Input {
    Client,
    Cookie,
    Search,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Scope {
    Songs,
    Albums,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingItem {
    Volume,
    SeekStep,
    Shuffle,
    Repeat,
    Autoplay,
    ArtMode,
    Motion,
    Sparkles,
    Spectrum,
    LyricMode,
    CodeLang,
    TrackSync,
    DiscordRpc,
    ClearHistory,
    ClearOffsets,
    ResetPrefs,
    SignOut,
}

pub const SETTING_ITEMS: [SettingItem; 17] = [
    SettingItem::Volume,
    SettingItem::SeekStep,
    SettingItem::Shuffle,
    SettingItem::Repeat,
    SettingItem::Autoplay,
    SettingItem::ArtMode,
    SettingItem::Motion,
    SettingItem::Sparkles,
    SettingItem::Spectrum,
    SettingItem::LyricMode,
    SettingItem::CodeLang,
    SettingItem::TrackSync,
    SettingItem::DiscordRpc,
    SettingItem::ClearHistory,
    SettingItem::ClearOffsets,
    SettingItem::ResetPrefs,
    SettingItem::SignOut,
];

impl SettingItem {
    pub fn section(self) -> &'static str {
        match self {
            Self::Volume | Self::SeekStep | Self::Shuffle | Self::Repeat | Self::Autoplay => {
                "PLAYBACK"
            }
            Self::ArtMode | Self::Motion | Self::Sparkles | Self::Spectrum => "APPEARANCE",
            Self::LyricMode | Self::CodeLang | Self::TrackSync => "LYRICS",
            Self::DiscordRpc => "INTEGRATIONS",
            Self::ClearHistory | Self::ClearOffsets | Self::ResetPrefs => "DATA & RECOVERY",
            Self::SignOut => "ACCOUNT",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Volume => "Volume",
            Self::SeekStep => "Seek step",
            Self::Shuffle => "Shuffle",
            Self::Repeat => "Repeat mode",
            Self::Autoplay => "Smart Radio autoplay",
            Self::ArtMode => "Cover art renderer",
            Self::Motion => "Motion animations",
            Self::Sparkles => "Background sparkles",
            Self::Spectrum => "Live FFT spectrum",
            Self::LyricMode => "Lyric style",
            Self::CodeLang => "Coding language",
            Self::TrackSync => "Track sync offset",
            Self::DiscordRpc => "Discord Rich Presence",
            Self::ClearHistory => "Clear search history",
            Self::ClearOffsets => "Clear lyric offsets",
            Self::ResetPrefs => "Reset preferences",
            Self::SignOut => "Sign out",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            Self::Volume => "+ / -  X",
            Self::SeekStep => "Left / Right",
            Self::Shuffle => "S",
            Self::Repeat => "O",
            Self::Autoplay => "U",
            Self::ArtMode => "V",
            Self::Motion => "M",
            Self::Sparkles => "—",
            Self::Spectrum => "—",
            Self::LyricMode => "T",
            Self::CodeLang => "E",
            Self::TrackSync => "[ / ]  \\",
            Self::DiscordRpc => "—",
            Self::ClearHistory => "—",
            Self::ClearOffsets => "—",
            Self::ResetPrefs => "—",
            Self::SignOut => "Ctrl-L",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Volume => "Master playback volume (Left/Right ±5%, Enter/Space mutes).",
            Self::SeekStep => "Seconds skipped when pressing Left or Right arrow while playing.",
            Self::Shuffle => "Randomize order within the active album or playlist queue.",
            Self::Repeat => "Repeat off, repeat whole queue, or loop the current track.",
            Self::Autoplay => "Stream ranked YouTube Music Up Next tracks after your queue ends.",
            Self::ArtMode => {
                "Switch monochrome renderer: HD half-block, Braille, ASCII, Cassette, or Turntable."
            }
            Self::Motion => "Pause animations to drop into low-power idle refresh (250–1000 ms).",
            Self::Sparkles => {
                "Render subtle grayscale stardust on empty darkroom background cells."
            }
            Self::Spectrum => {
                "Tap PipeWire/PulseAudio monitor via parec for audio-reactive FFT bars."
            }
            Self::LyricMode => "Choose Original liquid wave, Coding typewriter, or Word spotlight.",
            Self::CodeLang => "Syntax language used in Coding lyric mode (Rust, Python, JS).",
            Self::TrackSync => {
                "Per-track lyric timing nudge (Left/Right ±0.25s, Enter resets to 0)."
            }
            Self::DiscordRpc => {
                "Broadcast playing track to local Linux Discord IPC (set RELOC_DISCORD_CLIENT_ID for custom app name)."
            }
            Self::ClearHistory => "Erase saved search queries from state.json.",
            Self::ClearOffsets => "Erase all saved per-track lyric sync offsets from state.json.",
            Self::ResetPrefs => {
                "Restore default playback, visual, and lyric settings (keeps queue and login)."
            }
            Self::SignOut => {
                "Lock Reloc and delete local web.json / oauth.json (keeps client.json)."
            }
        }
    }

    pub fn is_stepper(self) -> bool {
        !matches!(
            self,
            Self::ClearHistory | Self::ClearOffsets | Self::ResetPrefs | Self::SignOut
        )
    }

    pub fn confirm_on_click(self) -> bool {
        !self.is_stepper()
    }
}

/// Three-tier playback queue:
/// - `tracks[0..current]`: played history (supports Previous `P`)
/// - `tracks[current]`: currently playing track (identity by position, not video ID)
/// - `tracks[current+1..user_end]`: tracks explicitly added by the user (`A`)
/// - `tracks[user_end..]`: remaining context tracks (ONLY for Album / Playlist playback)
/// - `radio`: algorithm-ranked YouTube Music Up Next recommendations (kept separate from manual queue)
#[derive(Default)]
pub struct Queue {
    pub tracks: Vec<Track>,
    pub current: Option<usize>,
    pub user_end: usize,
    pub context_label: Option<String>,
    pub radio: Vec<Track>,
    pub radio_seed_title: Option<String>,
}
impl Queue {
    fn start(&mut self, tracks: &[Track], at: usize) {
        self.tracks = tracks.to_vec();
        self.current = Some(at);
        self.user_end = at + 1;
        self.context_label = None;
        self.radio.clear();
        self.radio_seed_title = None;
    }
    fn start_single(&mut self, track: Track) {
        self.tracks = vec![track];
        self.current = Some(0);
        self.user_end = 1;
        self.context_label = None;
        self.radio.clear();
        self.radio_seed_title = None;
    }
    fn start_context(&mut self, tracks: &[Track], at: usize, label: Option<String>) {
        self.start(tracks, at);
        self.context_label = label;
    }
    fn add(&mut self, track: Track) {
        let at = self.user_end.max(self.current.map_or(0, |i| i + 1));
        self.tracks.insert(at, track);
        self.user_end = at + 1;
    }
    /// Number of upcoming user-queued or album/playlist tracks after the current track
    /// (excludes played history and unasked radio recommendations).
    pub fn upcoming_count(&self) -> usize {
        match self.current {
            Some(c) => self.tracks.len().saturating_sub(c + 1),
            None => self.tracks.len(),
        }
    }
    /// Clear upcoming manual and context tracks while keeping the active track and history.
    fn clear_upcoming(&mut self) -> usize {
        let keep = self.current.map_or(0, |c| c + 1);
        let removed = self.tracks.len().saturating_sub(keep);
        self.tracks.truncate(keep);
        self.user_end = keep;
        self.context_label = None;
        removed
    }
    fn push_radio_pick(&mut self, track: Track) -> usize {
        let at = self.current.map_or(self.tracks.len(), |c| {
            self.user_end.max(c + 1).min(self.tracks.len())
        });
        if at == self.tracks.len() {
            self.tracks.push(track);
            self.user_end = self.tracks.len();
            self.tracks.len() - 1
        } else {
            self.tracks.insert(at, track);
            self.user_end = self.user_end.max(at + 1);
            at
        }
    }
    fn remove(&mut self, at: usize) -> bool {
        if at >= self.tracks.len() || self.current == Some(at) {
            return false;
        }
        self.tracks.remove(at);
        if let Some(i) = self.current.as_mut() {
            if at < *i {
                *i -= 1;
            }
        }
        if at < self.user_end {
            self.user_end -= 1;
        }
        true
    }
    fn persist_slice(&self) -> (Vec<Track>, Option<usize>) {
        match self.current {
            Some(c) if c < self.tracks.len() => {
                let end = self.user_end.max(c + 1).min(self.tracks.len());
                (self.tracks[c..end].to_vec(), Some(0))
            }
            _ => {
                let end = self.user_end.min(self.tracks.len());
                (self.tracks[..end].to_vec(), None)
            }
        }
    }
}

struct GrabState {
    start_x: f32,
    start_y: f32,
    last_x: f32,
    last_y: f32,
    base_pull_x: f32,
    base_pull_y: f32,
    last_angle: f32,
    anchor_cx: f32,
    anchor_cy: f32,
    pullable: bool,
    moved_max: f32,
    accum_rad: f32,
    scrubbing: bool,
    base_elapsed: f64,
    sent_delta_secs: i64,
    last_seek_sent: Instant,
}

struct VinylPhysics {
    angle: f32,
    spin_vel: f32,
    pull_x: f32,
    pull_y: f32,
    pull_vx: f32,
    pull_vy: f32,
    hover: f32,
    hovering: bool,
    light_angle: Option<f32>,
    grab: Option<GrabState>,
    hud: Option<(String, Instant)>,
    last_tick: Instant,
}

impl VinylPhysics {
    fn new() -> Self {
        Self {
            angle: 0.78,
            spin_vel: 0.0,
            pull_x: 0.0,
            pull_y: 0.0,
            pull_vx: 0.0,
            pull_vy: 0.0,
            hover: 0.0,
            hovering: false,
            light_angle: None,
            grab: None,
            hud: None,
            last_tick: Instant::now(),
        }
    }

    fn reset(&mut self) {
        self.grab = None;
        self.hovering = false;
        self.hover = 0.0;
        self.light_angle = None;
        self.spin_vel = 0.0;
        self.pull_x = 0.0;
        self.pull_y = 0.0;
        self.pull_vx = 0.0;
        self.pull_vy = 0.0;
        self.hud = None;
    }

    fn step(&mut self, dt: f32, playing: bool, motion: bool, now: Instant) {
        let dt = dt.clamp(0.004, 0.08);
        if let Some((_, expires)) = &self.hud {
            if now >= *expires {
                self.hud = None;
            }
        }
        let target_hover = if self.hovering || self.grab.is_some() {
            1.0
        } else {
            0.0
        };
        let lerp = (dt * 12.0).min(1.0);
        self.hover += (target_hover - self.hover) * lerp;
        if (self.hover - target_hover).abs() < 0.005 {
            self.hover = target_hover;
        }

        if self.grab.is_none() {
            if playing && motion {
                self.angle += dt * 1.15;
            }
            if self.spin_vel.abs() > 0.02 {
                self.angle += self.spin_vel * dt;
                self.spin_vel *= (-dt * 5.2).exp();
            } else {
                self.spin_vel = 0.0;
            }
            // Underdamped elastic harmonic spring pulling vinyl smoothly back into sleeve.
            if self.pull_x.hypot(self.pull_y) > 0.001 || self.pull_vx.hypot(self.pull_vy) > 0.001 {
                const K: f32 = 115.0;
                const DAMP: f32 = 13.0;
                let h = dt * 0.5;
                for _ in 0..2 {
                    let ax = -K * self.pull_x - DAMP * self.pull_vx;
                    let ay = -K * self.pull_y - DAMP * self.pull_vy;
                    self.pull_vx += ax * h;
                    self.pull_vy += ay * h;
                    self.pull_x += self.pull_vx * h;
                    self.pull_y += self.pull_vy * h;
                }
                if self.pull_x.hypot(self.pull_y) < 0.06 && self.pull_vx.hypot(self.pull_vy) < 0.18
                {
                    self.pull_x = 0.0;
                    self.pull_y = 0.0;
                    self.pull_vx = 0.0;
                    self.pull_vy = 0.0;
                }
            }
        }
        self.angle = self.angle.rem_euclid(TAU);
    }

    fn is_animating_fast(&self) -> bool {
        self.grab.is_some()
            || self.pull_x.hypot(self.pull_y) > 0.05
            || self.pull_vx.hypot(self.pull_vy) > 0.1
            || self.spin_vel.abs() > 0.05
            || (self.hover > 0.01 && self.hover < 0.99)
    }
}

fn wrap_angle(mut d: f32) -> f32 {
    while d > PI {
        d -= TAU;
    }
    while d <= -PI {
        d += TAU;
    }
    d
}

fn fmt_mmss(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn format_scrub(base: f64, target: f64) -> String {
    let delta = (target - base).round() as i64;
    format!("{} → {} ({:+}s)", fmt_mmss(base), fmt_mmss(target), delta)
}

pub struct Deck {
    work: Sender<Request>,
    replies: Receiver<Reply>,
    cancel: Option<Arc<AtomicBool>>,
    generation: Arc<AtomicU64>,
    audio: Audio,
    spectrum: Spectrum,
    pub bands: Option<[f32; BANDS]>,
    pub sound: Snapshot,
    pub live: bool,
    pub busy: bool,
    pub loading: bool,
    pub code: Option<(String, String)>,
    pub browser_auth: bool,
    pub browser_name: Option<String>,
    pub page: Page,
    pub input: Option<Input>,
    pub editor: Editor,
    pub scope: Scope,
    pub query: String,
    pub cursor: usize,
    pub queue: Queue,
    catalog: Vec<Track>,
    pub albums: Vec<Album>,
    pub release: Option<Album>,
    pub album_query: Option<String>,
    shelf_cursor: usize,
    pub playlists: Vec<Playlist>,
    pub active_playlist: Option<Playlist>,
    playlist_cursor: usize,
    pub lyrics_open: bool,
    pub lyric_scroll: isize,
    pub zen: bool,
    pub art_mode: ArtMode,
    pub lyric_mode: LyricMode,
    pub code_lang: CodeLang,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    shuffle_seen: HashSet<usize>,
    shuffle_rng: u64,
    radio_generation: Arc<AtomicU64>,
    pub radio_loading: bool,
    radio_pending: Option<String>,
    radio_seed: Option<Track>,
    pending_radio_advance: bool,
    current_from_radio: bool,
    played_order: VecDeque<(String, String)>,
    played_ids: HashSet<String>,
    played_keys: HashSet<String>,
    dismissed_ids: HashSet<String>,
    dismissed_keys: HashSet<String>,
    saved_library_ids: HashSet<String>,
    skipped_artists: HashMap<String, u8>,
    affinity_artists: HashMap<String, u8>,
    pub liked: HashMap<String, bool>,
    like_probed: HashSet<String>,
    saved: SavedState,
    persist: bool,
    history_idx: Option<usize>,
    pub catalog_failed: bool,
    pub epoch: u64,
    pub media_retry: u64,
    pub entered_at: usize,
    pub status: String,
    pub help: bool,
    pub settings: bool,
    pub settings_cursor: usize,
    pub sparkles: bool,
    pub fft_enabled: bool,
    pub seek_secs: i64,
    pub discord_rpc: bool,
    pub session_kind: &'static str,
    pub motion: bool,
    pub frame: usize,
    vinyl: VinylPhysics,
    vol_hud_until: Option<Instant>,
}

impl Deck {
    pub fn new() -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let radio_generation = Arc::new(AtomicU64::new(0));
        let (work, replies) = worker(generation.clone(), radio_generation.clone());
        let saved = state::load();
        let mut deck =
            Self::with_channels_and_state(work, replies, generation, radio_generation, saved, true);
        deck.request(Request::Restore);
        deck
    }

    #[cfg(test)]
    pub fn new_for_test() -> Self {
        let (work, _work_rx) = mpsc::channel();
        let (_reply_tx, replies) = mpsc::channel();
        Self::with_channels_and_state(
            work,
            replies,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            SavedState::default(),
            false,
        )
    }

    #[cfg(test)]
    pub fn reset_vinyl_for_test(&mut self) {
        self.vinyl.reset();
    }

    #[cfg(test)]
    fn with_channels(
        work: Sender<Request>,
        replies: Receiver<Reply>,
        generation: Arc<AtomicU64>,
    ) -> Self {
        Self::with_channels_and_state(
            work,
            replies,
            generation,
            Arc::new(AtomicU64::new(0)),
            SavedState::default(),
            false,
        )
    }

    fn with_channels_and_state(
        work: Sender<Request>,
        replies: Receiver<Reply>,
        generation: Arc<AtomicU64>,
        radio_generation: Arc<AtomicU64>,
        saved: SavedState,
        persist: bool,
    ) -> Self {
        let mut audio = Audio::new();
        audio.set_volume(saved.volume);
        audio.set_muted(saved.muted);
        let sound = audio.snapshot();
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed_cafe_1234_5678)
            | 1;
        Self {
            work,
            replies,
            audio,
            spectrum: Spectrum::new(),
            bands: None,
            sound,
            cancel: None,
            generation,
            live: false,
            busy: true,
            loading: false,
            code: None,
            browser_auth: false,
            browser_name: if persist {
                crate::music::find_browser().map(|b| b.name)
            } else {
                Some("Browser".into())
            },
            page: Page::Library,
            input: None,
            editor: Editor::default(),
            scope: Scope::Songs,
            query: String::new(),
            cursor: 0,
            queue: Queue::default(),
            catalog: Vec::new(),
            albums: Vec::new(),
            release: None,
            album_query: None,
            shelf_cursor: 0,
            playlists: Vec::new(),
            active_playlist: None,
            playlist_cursor: 0,
            lyrics_open: false,
            lyric_scroll: 0,
            zen: false,
            art_mode: saved.art_mode,
            lyric_mode: saved.lyric_mode,
            code_lang: saved.code_lang,
            shuffle: saved.shuffle,
            repeat: saved.repeat,
            autoplay: saved.autoplay,
            shuffle_seen: HashSet::new(),
            shuffle_rng: seed,
            radio_generation,
            radio_loading: false,
            radio_pending: None,
            radio_seed: None,
            pending_radio_advance: false,
            current_from_radio: false,
            played_order: VecDeque::new(),
            played_ids: HashSet::new(),
            played_keys: HashSet::new(),
            dismissed_ids: HashSet::new(),
            dismissed_keys: HashSet::new(),
            saved_library_ids: HashSet::new(),
            skipped_artists: HashMap::new(),
            affinity_artists: HashMap::new(),
            liked: HashMap::new(),
            like_probed: HashSet::new(),
            motion: saved.motion,
            sparkles: saved.sparkles,
            fft_enabled: saved.fft_enabled,
            seek_secs: state::normalize_seek_secs(saved.seek_secs),
            discord_rpc: saved.discord_rpc,
            saved,
            persist,
            history_idx: None,
            catalog_failed: false,
            epoch: 0,
            media_retry: 0,
            entered_at: 0,
            status: "Checking saved session...".into(),
            help: false,
            settings: false,
            settings_cursor: 0,
            session_kind: "Signed out",
            frame: 0,
            vinyl: VinylPhysics::new(),
            vol_hud_until: None,
        }
    }

    fn save_state(&mut self) {
        if !self.persist {
            return;
        }
        self.saved.volume = self.sound.volume;
        self.saved.muted = self.sound.muted;
        self.saved.motion = self.motion;
        self.saved.sparkles = self.sparkles;
        self.saved.fft_enabled = self.fft_enabled;
        self.saved.seek_secs = state::normalize_seek_secs(self.seek_secs);
        self.saved.discord_rpc = self.discord_rpc;
        self.saved.shuffle = self.shuffle;
        self.saved.repeat = self.repeat;
        self.saved.autoplay = self.autoplay;
        self.saved.art_mode = self.art_mode;
        self.saved.lyric_mode = self.lyric_mode;
        self.saved.code_lang = self.code_lang;
        if self.live {
            let (q, cur) = self.queue.persist_slice();
            self.saved.queue = q;
            self.saved.queue_current = cur;
        }
        state::save(&self.saved);
    }

    fn request(&mut self, req: Request) {
        if self.work.send(req).is_err() {
            self.lock();
            self.busy = false;
            self.status = "Account service stopped. Restart Reloc.".into();
        }
    }

    pub fn rows(&self) -> &[Track] {
        if self.page == Page::Queue {
            &self.queue.tracks
        } else {
            &self.catalog
        }
    }

    fn next_ticket(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }
    fn ticket(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
    fn next_radio_ticket(&self) -> u64 {
        self.radio_generation.fetch_add(1, Ordering::Relaxed) + 1
    }
    fn radio_ticket(&self) -> u64 {
        self.radio_generation.load(Ordering::Relaxed)
    }

    fn browse(&mut self, source: Source) {
        self.lyrics_open = false;
        self.zen = false;
        self.catalog_failed = false;
        self.loading = true;
        self.entered_at = self.frame;
        self.catalog.clear();
        if !matches!(&source, Source::Release(_)) {
            self.release = None;
            self.albums.clear();
        }
        if !matches!(&source, Source::Playlist(_)) {
            self.active_playlist = None;
        }
        self.page = match &source {
            Source::Library => {
                self.query.clear();
                Page::Library
            }
            Source::Songs(q) => {
                self.query.clone_from(q);
                Page::Search
            }
            Source::Albums(q) => {
                self.album_query.clone_from(q);
                self.shelf_cursor = 0;
                Page::Albums
            }
            Source::Release(a) => {
                self.shelf_cursor = self.cursor;
                self.release = Some(a.clone());
                Page::Release
            }
            Source::Playlists => {
                self.playlists.clear();
                self.playlist_cursor = 0;
                Page::Playlists
            }
            Source::Playlist(p) => {
                self.playlist_cursor = self.cursor;
                self.active_playlist = Some(p.clone());
                Page::Playlist
            }
        };
        self.cursor = 0;
        self.status = "Loading...".into();
        self.request(Request::Browse(self.next_ticket(), source));
    }

    pub fn now(&self) -> Option<&Track> {
        self.queue.current.and_then(|i| self.queue.tracks.get(i))
    }

    pub fn selected(&self) -> Option<&Track> {
        match self.page {
            Page::Albums | Page::Playlists => None,
            Page::Queue => self.queue.tracks.get(self.cursor).or_else(|| {
                self.queue
                    .radio
                    .get(self.cursor.saturating_sub(self.queue.tracks.len()))
            }),
            _ => self.catalog.get(self.cursor),
        }
    }

    pub fn lyric_track(&self) -> Option<&Track> {
        self.now().or_else(|| self.selected())
    }

    pub fn lyric_duration(&self) -> Option<u32> {
        let t = self.lyric_track()?;
        if self.now().is_some() && self.sound.duration > 0. {
            Some(self.sound.duration.round() as u32)
        } else {
            t.duration_secs.filter(|&s| s > 0)
        }
    }

    pub fn lyric_offset_ms(&self) -> i64 {
        self.lyric_track()
            .map(|t| self.saved.offset(&t.video_id))
            .unwrap_or(0)
    }

    pub fn is_liked(&self, video_id: &str) -> Option<bool> {
        self.liked.get(video_id).copied()
    }

    pub fn focus_cover(&self) -> Option<&str> {
        if self.lyrics_open || self.zen {
            return self.lyric_track()?.cover.as_deref();
        }
        match self.page {
            Page::Albums => self
                .albums
                .get(self.cursor)
                .and_then(|a| a.cover.as_deref()),
            Page::Release => self
                .release
                .as_ref()
                .and_then(|a| a.cover.as_deref())
                .or_else(|| self.selected().and_then(|t| t.cover.as_deref())),
            Page::Playlists => self
                .playlists
                .get(self.cursor)
                .and_then(|p| p.cover.as_deref()),
            Page::Playlist => self
                .selected()
                .and_then(|t| t.cover.as_deref())
                .or_else(|| {
                    self.active_playlist
                        .as_ref()
                        .and_then(|p| p.cover.as_deref())
                }),
            _ => self.selected().and_then(|t| t.cover.as_deref()),
        }
        .or_else(|| self.now()?.cover.as_deref())
    }

    pub fn album_window(&self, width: u16) -> std::ops::Range<usize> {
        let n = ((width.saturating_sub(2) / 24) as usize)
            .clamp(1, 5)
            .min(self.albums.len());
        let first = self
            .cursor
            .saturating_sub(n / 2)
            .min(self.albums.len().saturating_sub(n));
        first..first + n
    }

    fn back_to_shelf(&mut self) {
        self.next_ticket();
        self.catalog.clear();
        self.release = None;
        self.loading = false;
        self.catalog_failed = false;
        self.page = Page::Albums;
        self.cursor = self.shelf_cursor.min(self.albums.len().saturating_sub(1));
        self.entered_at = self.frame;
        self.status.clear();
    }

    fn back_to_playlists(&mut self) {
        self.next_ticket();
        self.catalog.clear();
        self.active_playlist = None;
        self.loading = false;
        self.catalog_failed = false;
        self.page = Page::Playlists;
        self.cursor = self
            .playlist_cursor
            .min(self.playlists.len().saturating_sub(1));
        self.entered_at = self.frame;
        self.status.clear();
    }

    fn lock(&mut self) {
        self.live = false;
        self.loading = false;
        self.help = false;
        self.settings = false;
        self.session_kind = "Signed out";
        self.zen = false;
        self.input = None;
        self.history_idx = None;
        self.editor.clear();
        self.code = None;
        self.browser_auth = false;
        self.catalog.clear();
        self.query.clear();
        self.albums.clear();
        self.album_query = None;
        self.release = None;
        self.playlists.clear();
        self.active_playlist = None;
        self.lyrics_open = false;
        self.lyric_scroll = 0;
        self.catalog_failed = false;
        self.radio_loading = false;
        self.radio_pending = None;
        self.radio_seed = None;
        self.pending_radio_advance = false;
        self.current_from_radio = false;
        self.played_order.clear();
        self.played_ids.clear();
        self.played_keys.clear();
        self.dismissed_ids.clear();
        self.dismissed_keys.clear();
        self.saved_library_ids.clear();
        self.skipped_artists.clear();
        self.affinity_artists.clear();
        self.liked.clear();
        self.like_probed.clear();
        self.shuffle_seen.clear();
        self.epoch = self.epoch.wrapping_add(1);
        self.queue = Queue::default();
        self.cursor = 0;
        self.next_ticket();
        self.next_radio_ticket();
        self.audio.stop();
        self.spectrum.set_active(false);
        self.bands = None;
        self.vinyl.reset();
    }

    fn unlock(&mut self) {
        self.live = true;
        // Restore persisted queue only after verified YouTube Music login.
        if !self.saved.queue.is_empty() && self.queue.tracks.is_empty() {
            self.queue.tracks = self.saved.queue.clone();
            self.queue.current = self
                .saved
                .queue_current
                .filter(|&i| i < self.queue.tracks.len());
            self.queue.user_end = self.queue.tracks.len();
            if let Some(vid) = self.now().map(|t| t.video_id.clone()) {
                self.probe_like(&vid);
            }
        }
        self.browse(Source::Library);
    }

    fn probe_like(&mut self, video_id: &str) {
        if !self.live || self.like_probed.contains(video_id) {
            return;
        }
        self.like_probed.insert(video_id.to_owned());
        self.request(Request::LikeState(self.epoch, video_id.to_owned()));
    }

    fn receive(&mut self, reply: Reply) {
        match reply {
            Reply::Restored(result) => {
                self.busy = false;
                match result {
                    Ok(true) => self.unlock(),
                    Ok(false) => {
                        self.status = "Connect your YouTube Music account to begin.".into()
                    }
                    Err(e) => self.status = e.to_string(),
                }
            }
            Reply::Code(url, code) => {
                if self
                    .cancel
                    .as_ref()
                    .is_some_and(|v| !v.load(Ordering::Relaxed))
                {
                    self.code = Some((url, code));
                    self.status = "Enter the code at Google and approve access.".into();
                }
            }
            Reply::AuthStatus(msg) => {
                if !self.live && self.busy {
                    self.status = msg;
                }
            }
            Reply::SessionKind(kind) => {
                self.session_kind = kind;
            }
            Reply::Signed(result) => {
                self.busy = false;
                self.browser_auth = false;
                self.code = None;
                let cancelled = self
                    .cancel
                    .take()
                    .is_some_and(|v| v.load(Ordering::Relaxed));
                match result {
                    Ok(()) if cancelled => self.logout(),
                    Ok(()) => self.unlock(),
                    Err(_) if cancelled => self.status = "Sign-in cancelled.".into(),
                    Err(e) => self.status = e.to_string(),
                }
            }
            Reply::Imported(result) => {
                self.busy = false;
                self.status = result.map_or_else(
                    |e| e.to_string(),
                    |_| "OAuth client imported. Press O to start device sign-in.".into(),
                );
            }
            Reply::LoggedOut(result) => {
                self.busy = false;
                self.status = result.map_or_else(|e| e.to_string(), |_| "Signed out.".into());
            }
            Reply::Rows(id, result) => {
                if !self.live {
                    return;
                }
                if let Err(e) = &result {
                    if e.is_expired() {
                        self.lock();
                        self.status = e.to_string();
                        return;
                    }
                }
                if id != self.ticket() {
                    return;
                }
                self.loading = false;
                match result {
                    Ok(Items::Tracks(rows)) => {
                        if self.page == Page::Library {
                            self.saved_library_ids =
                                rows.iter().map(|t| t.video_id.clone()).collect();
                        }
                        self.catalog = rows;
                        self.status.clear();
                    }
                    Ok(Items::Albums(albums)) => {
                        self.albums = albums;
                        self.status.clear();
                    }
                    Ok(Items::Playlists(playlists)) => {
                        self.playlists = playlists;
                        self.status.clear();
                    }
                    Err(e) => {
                        self.catalog_failed = true;
                        self.status = e.to_string();
                    }
                }
            }
            Reply::UpNext(ticket, epoch, seed_id, result) => {
                if !self.live || epoch != self.epoch || ticket != self.radio_ticket() {
                    return;
                }
                self.radio_loading = false;
                self.radio_pending = None;
                let wants_advance = self.pending_radio_advance || self.sound.state == State::Ended;
                self.pending_radio_advance = false;
                match result {
                    Ok(candidates) => {
                        let seed = self
                            .radio_seed
                            .clone()
                            .filter(|s| s.video_id == seed_id)
                            .or_else(|| self.now().cloned());
                        let Some(seed) = seed else {
                            return;
                        };
                        let mut excluded_ids = self.played_ids.clone();
                        excluded_ids.extend(self.dismissed_ids.iter().cloned());
                        for t in self.queue.tracks.iter().chain(self.queue.radio.iter()) {
                            excluded_ids.insert(t.video_id.clone());
                        }
                        let mut excluded_keys = self.played_keys.clone();
                        excluded_keys.extend(self.dismissed_keys.iter().cloned());
                        for t in self.queue.tracks.iter().chain(self.queue.radio.iter()) {
                            excluded_keys.insert(core_song_key(&t.title, &t.artist));
                        }
                        let jitter_seed = self.next_rand() as u64;
                        let ranked = rank_radio(
                            candidates,
                            &seed,
                            &RadioContext {
                                excluded_ids: &excluded_ids,
                                excluded_keys: &excluded_keys,
                                saved_ids: &self.saved_library_ids,
                                skipped_artists: &self.skipped_artists,
                                affinity_artists: &self.affinity_artists,
                                rng_seed: jitter_seed,
                                limit: 28,
                            },
                        );
                        if !ranked.is_empty() {
                            self.queue.radio.extend(ranked);
                            self.queue.radio.truncate(32);
                            self.queue.radio_seed_title = Some(seed.title);
                            if wants_advance {
                                self.play_next_radio();
                            } else if self.status == "Finding next track..."
                                || self.status == "Refreshing radio recommendations..."
                            {
                                self.status.clear();
                            }
                        } else if wants_advance {
                            self.status = "No more radio recommendations found.".into();
                        }
                    }
                    Err(e) => {
                        if e.is_expired() {
                            self.lock();
                            self.status = e.to_string();
                        } else if wants_advance {
                            self.status = "Could not load radio recommendations.".into();
                        }
                    }
                }
            }
            Reply::LikeState(epoch, vid, result) => {
                if !self.live || epoch != self.epoch {
                    return;
                }
                if let Ok(liked) = result {
                    self.liked.insert(vid, liked);
                }
            }
            Reply::Liked(epoch, vid, liked, result) => {
                if !self.live || epoch != self.epoch {
                    return;
                }
                match result {
                    Ok(()) => {
                        self.liked.insert(vid, liked);
                        self.status = if liked {
                            "Added to Liked Music.".into()
                        } else {
                            "Removed from Liked Music.".into()
                        };
                    }
                    Err(e) => {
                        if e.is_expired() {
                            self.lock();
                        }
                        self.status = e.to_string();
                    }
                }
            }
        }
    }

    pub fn update(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            self.receive(reply);
        }
        if self.motion {
            self.frame = self.frame.wrapping_add(1);
        }
        self.sound = self.audio.snapshot();
        let needs_fft = self.live
            && self.motion
            && self.fft_enabled
            && self.sound.state == State::Playing
            && !self.help
            && !self.settings
            && (self.lyrics_open || self.zen || self.page != Page::Albums);
        self.spectrum.set_active(needs_fft);
        self.bands = if needs_fft {
            self.spectrum.sample()
        } else {
            None
        };
        let now = Instant::now();
        let dt = now.duration_since(self.vinyl.last_tick).as_secs_f32();
        self.vinyl.last_tick = now;
        self.vinyl.step(
            dt,
            self.live && self.sound.state == State::Playing,
            self.motion,
            now,
        );
        if self.vol_hud_until.is_some_and(|until| now >= until) {
            self.vol_hud_until = None;
        }
        if self.live && self.sound.state == State::Ended {
            self.on_track_ended();
        }
    }

    pub fn is_animating_fast(&self) -> bool {
        self.live && self.vinyl.is_animating_fast()
    }

    /// Adaptive UI redraw interval (ms): stays snappy during direct vinyl interaction
    /// and active lyrics, and sleeps deeply when idle, paused, or on static screens.
    pub fn tick_interval_ms(&self) -> u64 {
        if self.is_animating_fast() {
            return 33;
        }
        let playing = self.live && self.sound.state == State::Playing;
        let spinning = self.busy
            || self.loading
            || self.radio_loading
            || (self.live && self.sound.state == State::Loading);
        let base = if !self.motion {
            if playing || spinning { 250 } else { 1000 }
        } else if !self.live {
            if spinning { 125 } else { 180 }
        } else if self.help || self.settings {
            600
        } else if playing {
            if self.lyrics_open || self.zen { 66 } else { 95 }
        } else if spinning {
            125
        } else {
            350
        };
        if self.vol_hud_active() {
            base.min(150)
        } else {
            base
        }
    }

    pub fn vol_hud_active(&self) -> bool {
        self.vol_hud_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn show_vol_hud(&mut self) {
        self.vol_hud_until = Some(Instant::now() + Duration::from_millis(1600));
    }

    pub fn audio_energy(&self) -> f32 {
        if !self.live || self.sound.state != State::Playing {
            return 0.0;
        }
        if let Some(bands) = &self.bands {
            let sum: f32 = bands[..10].iter().sum();
            return (sum / 10.0 * 1.35).clamp(0.0, 1.0);
        }
        if self.motion {
            0.16 + 0.14 * ((self.frame as f32 * 0.16).sin() * 0.5 + 0.5)
        } else {
            0.0
        }
    }

    pub fn vinyl_pose(&self) -> VinylPose {
        let progress = if self.sound.duration > 0.0 {
            (self.sound.elapsed / self.sound.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        VinylPose {
            angle: self.vinyl.angle,
            pull_x: self.vinyl.pull_x,
            pull_y: self.vinyl.pull_y,
            hover: self.vinyl.hover,
            light_angle: self.vinyl.light_angle,
            grabbed: self.vinyl.grab.is_some(),
            progress,
            energy: self.audio_energy(),
        }
    }

    pub fn is_disc_hovering(&self) -> bool {
        self.vinyl.hovering && self.vinyl.grab.is_none()
    }

    pub fn is_disc_grabbed(&self) -> bool {
        self.vinyl.grab.is_some()
    }

    pub fn vinyl_hud(&self) -> Option<&str> {
        self.vinyl.hud.as_ref().map(|(s, _)| s.as_str())
    }

    fn scrub_duration_secs(&self) -> f64 {
        if self.sound.duration > 1.0 {
            self.sound.duration
        } else {
            self.now()
                .and_then(|t| t.duration_secs)
                .filter(|&s| s > 0)
                .unwrap_or(180) as f64
        }
    }

    pub fn disc_hover(&mut self, col: u16, row: u16, hit: DiscHit) -> bool {
        if !self.live || self.help || self.input.is_some() || hit.bounds.is_empty() {
            let was = self.vinyl.hovering || self.vinyl.light_angle.is_some();
            self.vinyl.hovering = false;
            self.vinyl.light_angle = None;
            return was;
        }
        let inside = hit.bounds.contains((col, row).into());
        let prev_hover = self.vinyl.hovering;
        self.vinyl.hovering = inside;
        if inside {
            let px = f32::from(col) + 0.5;
            let py = f32::from(row) + 0.5;
            let anchor_cx = match hit.cx2 {
                Some(cx2) if (px - cx2).abs() < (px - hit.cx).abs() => cx2,
                _ => hit.cx,
            };
            let next_light = ((py - hit.cy) * 2.0).atan2(px - anchor_cx);
            let changed = self
                .vinyl
                .light_angle
                .is_none_or(|prev| (prev - next_light).abs() > 0.04);
            self.vinyl.light_angle = Some(next_light);
            prev_hover != inside || changed
        } else {
            let had_light = self.vinyl.light_angle.take().is_some();
            prev_hover != inside || had_light
        }
    }

    pub fn disc_down(&mut self, col: u16, row: u16, right_btn: bool, hit: DiscHit) -> bool {
        if !self.live
            || self.help
            || self.input.is_some()
            || hit.bounds.is_empty()
            || !hit.bounds.contains((col, row).into())
        {
            return false;
        }
        let now = Instant::now();
        let can_seek = matches!(self.sound.state, State::Playing | State::Paused);
        if right_btn {
            self.vinyl.spin_vel = (self.vinyl.spin_vel - 9.5).clamp(-24.0, 24.0);
            if can_seek {
                self.audio.seek(-10);
                self.vinyl.hud = Some(("-10s".into(), now + Duration::from_millis(950)));
            }
            return true;
        }
        let px = f32::from(col) + 0.5;
        let py = f32::from(row) + 0.5;
        let anchor_cx = match hit.cx2 {
            Some(cx2) if (px - cx2).abs() < (px - hit.cx).abs() => cx2,
            _ => hit.cx,
        };
        let rest_cx = if hit.pullable {
            anchor_cx - self.vinyl.pull_x
        } else {
            anchor_cx
        };
        let rest_cy = if hit.pullable {
            hit.cy - self.vinyl.pull_y
        } else {
            hit.cy
        };
        let start_angle = ((py - rest_cy) * 2.0).atan2(px - rest_cx);
        self.vinyl.hovering = true;
        self.vinyl.spin_vel = 0.0;
        self.vinyl.pull_vx = 0.0;
        self.vinyl.pull_vy = 0.0;
        self.vinyl.light_angle = Some(start_angle);
        self.vinyl.grab = Some(GrabState {
            start_x: px,
            start_y: py,
            last_x: px,
            last_y: py,
            base_pull_x: if hit.pullable { self.vinyl.pull_x } else { 0.0 },
            base_pull_y: if hit.pullable { self.vinyl.pull_y } else { 0.0 },
            last_angle: start_angle,
            anchor_cx: rest_cx,
            anchor_cy: rest_cy,
            pullable: hit.pullable,
            moved_max: 0.0,
            accum_rad: 0.0,
            scrubbing: false,
            base_elapsed: self.sound.elapsed,
            sent_delta_secs: 0,
            last_seek_sent: now - Duration::from_secs(1),
        });
        true
    }

    pub fn disc_drag(&mut self, col: u16, row: u16) -> bool {
        let Some(g) = self.vinyl.grab.as_mut() else {
            return false;
        };
        let now = Instant::now();
        let px = f32::from(col) + 0.5;
        let py = f32::from(row) + 0.5;
        let dx = px - g.last_x;
        let dy = py - g.last_y;
        let total = (px - g.start_x).hypot((py - g.start_y) * 1.6);
        g.moved_max = g.moved_max.max(total);

        let rx = px - g.anchor_cx;
        let ry = (py - g.anchor_cy) * 2.0;
        let rad_dist = rx.hypot(ry);
        let cur_angle = ry.atan2(rx);
        let d_theta = if rad_dist >= 2.2 {
            wrap_angle(cur_angle - g.last_angle)
        } else {
            (dx + dy * 0.5) * 0.24
        };
        g.last_angle = cur_angle;
        g.last_x = px;
        g.last_y = py;
        self.vinyl.light_angle = Some(cur_angle);

        let pullable = g.pullable;
        if pullable {
            self.vinyl.pull_x = (g.base_pull_x + (px - g.start_x)).clamp(-58.0, 28.0);
            self.vinyl.pull_y = (g.base_pull_y + (py - g.start_y)).clamp(-18.0, 18.0);
            g.accum_rad += d_theta;
            self.vinyl.angle = (self.vinyl.angle + d_theta + dx * 0.08).rem_euclid(TAU);
            if g.accum_rad.abs() >= 0.42 {
                g.scrubbing = true;
            }
        } else {
            self.vinyl.pull_x = 0.0;
            self.vinyl.pull_y = 0.0;
            g.accum_rad += d_theta;
            self.vinyl.angle = (self.vinyl.angle + d_theta).rem_euclid(TAU);
            if g.accum_rad.abs() >= 0.14 {
                g.scrubbing = true;
            }
        }

        let scrubbing = g.scrubbing;
        let accum_rad = g.accum_rad;
        let base_elapsed = g.base_elapsed;
        let sent_delta = g.sent_delta_secs;
        let can_send = now.duration_since(g.last_seek_sent) >= Duration::from_millis(90);

        if scrubbing && matches!(self.sound.state, State::Playing | State::Paused) {
            let dur = self.scrub_duration_secs();
            let secs_per_rev = (dur * 0.14).clamp(16.0, 48.0);
            let scrub_secs = f64::from(accum_rad) / f64::from(TAU) * secs_per_rev;
            let target = (base_elapsed + scrub_secs).clamp(0.0, dur);
            let desired_delta = (target - base_elapsed).round() as i64;
            let step = desired_delta - sent_delta;
            if step != 0 && can_send {
                self.audio.seek(step);
                if let Some(g) = self.vinyl.grab.as_mut() {
                    g.sent_delta_secs += step;
                    g.last_seek_sent = now;
                }
            }
            self.vinyl.hud = Some((
                format_scrub(base_elapsed, target),
                now + Duration::from_millis(1200),
            ));
        } else if pullable && self.vinyl.pull_x.hypot(self.vinyl.pull_y) > 4.5 {
            self.vinyl.hud = Some((
                "Circle to scrub · release to snap".into(),
                now + Duration::from_millis(600),
            ));
        }
        true
    }

    pub fn disc_up(&mut self) -> bool {
        let Some(g) = self.vinyl.grab.take() else {
            return false;
        };
        let now = Instant::now();
        let can_seek = matches!(self.sound.state, State::Playing | State::Paused);
        if g.moved_max < 1.8 {
            self.vinyl.spin_vel = (self.vinyl.spin_vel + 9.5).clamp(-24.0, 24.0);
            if can_seek {
                self.audio.seek(10);
                self.vinyl.hud = Some(("+10s".into(), now + Duration::from_millis(950)));
            }
        } else if g.scrubbing && can_seek {
            let dur = self.scrub_duration_secs();
            let secs_per_rev = (dur * 0.14).clamp(16.0, 48.0);
            let scrub_secs = f64::from(g.accum_rad) / f64::from(TAU) * secs_per_rev;
            let target = (g.base_elapsed + scrub_secs).clamp(0.0, dur);
            let desired_delta = (target - g.base_elapsed).round() as i64;
            let step = desired_delta - g.sent_delta_secs;
            if step != 0 {
                self.audio.seek(step);
            }
            self.vinyl.hud = Some((
                format_scrub(g.base_elapsed, target),
                now + Duration::from_millis(750),
            ));
        } else {
            self.vinyl.hud = None;
        }
        true
    }

    fn on_track_ended(&mut self) {
        if self.repeat == Repeat::One {
            if let Some(cur) = self.queue.current {
                self.play(cur);
            }
            return;
        }
        self.advance(true);
    }

    fn next_rand(&mut self) -> usize {
        // xorshift64* for deterministic-cost lightweight shuffle.
        let mut x = self.shuffle_rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.shuffle_rng = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d) as usize
    }

    fn record_played(&mut self, track: &Track) {
        let id = track.video_id.clone();
        let key = core_song_key(&track.title, &track.artist);
        if self.played_ids.insert(id.clone()) {
            self.played_keys.insert(key.clone());
            self.played_order.push_back((id, key));
            while self.played_order.len() > 140 {
                if let Some((old_id, old_key)) = self.played_order.pop_front() {
                    self.played_ids.remove(&old_id);
                    self.played_keys.remove(&old_key);
                }
            }
        }
    }

    fn note_artist_skip(&mut self, artist: &str) {
        let key = primary_artist_key(artist);
        if key.is_empty() {
            return;
        }
        let slot = self.skipped_artists.entry(key.clone()).or_insert(0);
        *slot = slot.saturating_add(1).min(4);
        // Push immediate matching-artist songs back in the radio buffer so Next shifts vibe.
        let mut other = Vec::with_capacity(self.queue.radio.len());
        let mut pushed = Vec::new();
        for t in self.queue.radio.drain(..) {
            if primary_artist_key(&t.artist) == key {
                pushed.push(t);
            } else {
                other.push(t);
            }
        }
        other.extend(pushed);
        self.queue.radio = other;
    }

    fn note_artist_affinity(&mut self, artist: &str) {
        let key = primary_artist_key(artist);
        if key.is_empty() {
            return;
        }
        let slot = self.affinity_artists.entry(key).or_insert(0);
        *slot = slot.saturating_add(1).min(3);
    }

    fn ensure_radio(&mut self, force_reseed: bool) {
        if !self.live || !self.autoplay {
            return;
        }
        let Some(seed) = self.now().cloned() else {
            return;
        };
        if force_reseed {
            self.queue.radio.clear();
            self.queue.radio_seed_title = None;
            self.radio_pending = None;
        } else {
            if self.queue.upcoming_count() > 2 || self.queue.radio.len() > 5 {
                return;
            }
            if self.radio_pending.as_deref() == Some(seed.video_id.as_str()) {
                return;
            }
        }
        let ticket = self.next_radio_ticket();
        self.radio_loading = true;
        self.radio_pending = Some(seed.video_id.clone());
        self.radio_seed = Some(seed.clone());
        self.request(Request::UpNext(ticket, self.epoch, seed.video_id));
    }

    fn play_next_radio(&mut self) -> bool {
        if self.queue.radio.is_empty() {
            return false;
        }
        // When shuffle is on, pick slightly wider inside the top 5 high-relevance radio picks.
        let pick_idx = if self.shuffle && self.queue.radio.len() > 1 {
            self.next_rand() % self.queue.radio.len().min(5)
        } else {
            0
        };
        let track = self.queue.radio.remove(pick_idx);
        let at = self.queue.push_radio_pick(track);
        self.play_inner(at, true, false);
        true
    }

    fn advance(&mut self, from_eof: bool) {
        let len = self.queue.tracks.len();
        if len == 0 {
            return;
        }
        // Record session taste feedback from the track we are leaving.
        if let Some(cur_artist) = self.now().map(|t| t.artist.clone()) {
            let finished = from_eof
                || (self.sound.duration > 30.0 && self.sound.elapsed / self.sound.duration >= 0.70);
            if finished {
                self.note_artist_affinity(&cur_artist);
            } else if self.current_from_radio
                && self.sound.elapsed > 0.5
                && self.sound.elapsed < 22.0
            {
                self.note_artist_skip(&cur_artist);
            }
        }

        let cur = self.queue.current;
        let next = cur.map_or(0, |i| i + 1);
        let manual_end = self.queue.user_end.min(len);

        // 1. Always honor manually queued tracks (`A`) next, in order.
        if next < manual_end {
            self.play_inner(next, false, false);
            return;
        }

        // 2. Remaining Album / Playlist context tracks (with shuffle if enabled).
        if self.queue.context_label.is_some() && self.shuffle {
            if let Some(c) = cur {
                self.shuffle_seen.insert(c);
            }
            let candidates: Vec<usize> = (0..len)
                .filter(|i| !self.shuffle_seen.contains(i) && !(next..manual_end).contains(i))
                .collect();
            if !candidates.is_empty() {
                let pick = candidates[self.next_rand() % candidates.len()];
                self.play_inner(pick, false, false);
                return;
            }
        } else if manual_end < len && next < len {
            self.play_inner(next, false, false);
            return;
        }

        // 3. Repeat All wraps the active queue/album/playlist.
        if self.repeat == Repeat::All {
            self.shuffle_seen.clear();
            let pick = if self.shuffle && len > 1 {
                let c = cur.unwrap_or(0);
                let mut p = self.next_rand() % len;
                if p == c {
                    p = (p + 1) % len;
                }
                p
            } else {
                0
            };
            self.play_inner(pick, false, false);
            return;
        }

        // 4. Smart YouTube Music Radio ("Up Next") recommendation algorithm.
        if self.autoplay {
            if self.play_next_radio() {
                return;
            }
            self.pending_radio_advance = true;
            self.status = "Finding next track...".into();
            self.ensure_radio(false);
        } else if !from_eof {
            self.status = "Radio off · press U for smart Up Next.".into();
        }
    }

    fn logout(&mut self) {
        self.saved.clear_session();
        if self.persist {
            state::save(&self.saved);
        }
        self.lock();
        self.busy = true;
        self.status = "Signing out...".into();
        self.request(Request::Logout);
    }

    fn play(&mut self, at: usize) {
        self.play_inner(at, false, false);
    }

    fn play_inner(&mut self, at: usize, from_radio: bool, reseed_radio: bool) {
        if let Some(t) = self.queue.tracks.get(at).cloned() {
            let vid = t.video_id.clone();
            self.queue.current = Some(at);
            if self.queue.context_label.is_none() || at == self.queue.user_end {
                self.queue.user_end = self.queue.user_end.max(at + 1);
            }
            self.current_from_radio = from_radio;
            self.pending_radio_advance = false;
            self.shuffle_seen.insert(at);
            self.record_played(&t);
            self.lyric_scroll = 0;
            self.audio.play(&vid);
            self.sound = self.audio.snapshot();
            if self.page == Page::Queue {
                self.cursor = at;
            }
            self.probe_like(&vid);
            self.ensure_radio(reseed_radio);
            self.save_state();
        }
    }

    fn skip(&mut self, d: isize) {
        if d > 0 {
            self.advance(false);
        } else if let Some(at) = self.queue.current.and_then(|i| i.checked_add_signed(d)) {
            self.play_inner(at, false, false);
        }
    }

    fn count(&self) -> usize {
        match self.page {
            Page::Albums => self.albums.len(),
            Page::Playlists => self.playlists.len(),
            Page::Queue => self.queue.tracks.len() + self.queue.radio.len(),
            _ => self.catalog.len(),
        }
    }

    pub fn select(&mut self, at: usize) {
        if self.live && at < self.count() && !self.lyrics_open && !self.zen && !self.help {
            self.cursor = at;
            self.entered_at = self.frame;
        }
    }

    fn move_by(&mut self, d: isize) {
        if self.lyrics_open || self.zen {
            self.lyric_scroll = self.lyric_scroll.saturating_add(d).clamp(-2048, 2048);
        } else {
            self.select(
                self.cursor
                    .saturating_add_signed(d)
                    .min(self.count().saturating_sub(1)),
            );
        }
    }

    fn edit(&mut self, mode: Input) {
        self.input = Some(mode);
        self.history_idx = None;
        self.editor.clear();
        self.scope = if matches!(self.page, Page::Albums | Page::Release) {
            Scope::Albums
        } else {
            Scope::Songs
        };
    }

    fn history_step(&mut self, delta: isize) {
        let len = self.saved.search_history.len();
        if len == 0 {
            return;
        }
        let next = match (self.history_idx, delta) {
            (None, d) if d < 0 => Some(0),
            (None, _) => None,
            (Some(i), d) if d < 0 => Some((i + 1).min(len - 1)),
            (Some(0), _) => None,
            (Some(i), _) => Some(i - 1),
        };
        self.history_idx = next;
        match next {
            Some(i) => {
                let q = self.saved.search_history[i].clone();
                self.editor.set(&q);
            }
            None => self.editor.clear(),
        }
    }

    fn activate(&mut self) {
        if self.loading || self.help {
            return;
        }
        if self.page == Page::Albums {
            if let Some(a) = self.albums.get(self.cursor) {
                self.browse(Source::Release(a.clone()));
            }
        } else if self.page == Page::Playlists {
            if let Some(p) = self.playlists.get(self.cursor) {
                self.browse(Source::Playlist(p.clone()));
            }
        } else if self.page == Page::Queue {
            if self.cursor < self.queue.tracks.len() {
                self.play_inner(self.cursor, false, false);
            } else {
                let r_idx = self.cursor - self.queue.tracks.len();
                if r_idx < self.queue.radio.len() {
                    let chosen = self.queue.radio.remove(r_idx);
                    let at = self.queue.push_radio_pick(chosen);
                    // Jumping directly to a recommendation steers the radio vibe toward it.
                    self.play_inner(at, true, true);
                }
            }
        } else if !self.catalog.is_empty() {
            self.shuffle_seen.clear();
            match self.page {
                Page::Release => {
                    let label = self.release.as_ref().map(|a| a.title.clone());
                    self.queue.start_context(&self.catalog, self.cursor, label);
                    self.play_inner(self.cursor, false, false);
                }
                Page::Playlist => {
                    let label = self.active_playlist.as_ref().map(|p| p.title.clone());
                    self.queue.start_context(&self.catalog, self.cursor, label);
                    self.play_inner(self.cursor, false, false);
                }
                // Library & Search play the chosen song cleanly and seed real Radio Up Next
                // instead of dumping the entire saved list or search results into Queue.
                _ => {
                    if let Some(track) = self.catalog.get(self.cursor).cloned() {
                        self.queue.start_single(track);
                        self.play_inner(0, false, true);
                    }
                }
            }
        }
    }

    pub fn seek_lyric(&mut self, ms: u64) {
        if self.live
            && (self.lyrics_open || self.zen)
            && matches!(self.sound.state, State::Playing | State::Paused)
        {
            let offset = self.lyric_offset_ms();
            let target_ms = (ms as i64 - offset).max(0) as f64;
            self.audio
                .seek((target_ms / 1000. - self.sound.elapsed).round() as i64);
            self.lyric_scroll = 0;
        }
    }

    pub fn nudge_lyric_offset(&mut self, delta_ms: i64) {
        if !self.live {
            return;
        }
        let Some(vid) = self.lyric_track().map(|t| t.video_id.clone()) else {
            return;
        };
        let next = if delta_ms == 0 {
            0
        } else {
            self.saved.offset(&vid).saturating_add(delta_ms)
        };
        self.saved.set_offset(&vid, next);
        self.save_state();
        let actual = self.saved.offset(&vid);
        self.status = if actual == 0 {
            "Lyrics sync offset reset.".into()
        } else {
            format!("Lyrics offset: {:+.2}s", actual as f64 / 1000.0)
        };
    }

    pub fn open_search(&mut self, scope: Option<Scope>) {
        if !self.live {
            return;
        }
        self.vinyl.grab = None;
        self.help = false;
        self.settings = false;
        self.zen = false;
        if self.input != Some(Input::Search) {
            self.edit(Input::Search);
        }
        if let Some(s) = scope {
            self.scope = s;
        }
    }

    pub fn open_library(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.browse(Source::Library);
    }

    pub fn open_albums(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.browse(Source::Albums(None));
    }

    pub fn open_playlists(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.browse(Source::Playlists);
    }

    pub fn open_queue(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.zen = false;
        self.lyrics_open = false;
        self.catalog_failed = false;
        self.page = Page::Queue;
        self.loading = false;
        self.next_ticket();
        self.cursor = self.queue.current.unwrap_or(0);
        self.entered_at = self.frame;
        self.status.clear();
    }

    pub fn toggle_lyrics(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.zen = false;
        self.lyrics_open = !self.lyrics_open;
        self.lyric_scroll = 0;
        self.entered_at = self.frame;
    }

    pub fn toggle_zen(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.settings = false;
        self.zen = !self.zen;
        self.lyric_scroll = 0;
        self.entered_at = self.frame;
    }

    pub fn cycle_art_mode(&mut self) {
        if !self.live {
            return;
        }
        self.vinyl.grab = None;
        self.art_mode = self.art_mode.next();
        self.status = self.art_mode.label().into();
        self.save_state();
    }

    pub fn set_lyric_mode(&mut self, mode: LyricMode) {
        if !self.live {
            return;
        }
        self.lyric_mode = mode;
        self.lyric_scroll = 0;
        self.status = if mode == LyricMode::Coding {
            format!("{} ({})", mode.label(), self.code_lang.pill())
        } else {
            mode.label().into()
        };
        self.save_state();
    }

    pub fn cycle_lyric_mode(&mut self) {
        self.set_lyric_mode(self.lyric_mode.next());
    }

    pub fn set_code_lang(&mut self, lang: CodeLang) {
        if !self.live {
            return;
        }
        self.code_lang = lang;
        self.lyric_mode = LyricMode::Coding;
        self.status = lang.label().into();
        self.save_state();
    }

    pub fn cycle_code_lang(&mut self) {
        if !self.live {
            return;
        }
        self.code_lang = self.code_lang.next();
        self.status = if self.lyric_mode == LyricMode::Coding {
            self.code_lang.label().into()
        } else {
            format!("{} · press T for Coding lyrics", self.code_lang.label())
        };
        self.save_state();
    }

    pub fn toggle_shuffle(&mut self) {
        if !self.live {
            return;
        }
        self.shuffle = !self.shuffle;
        self.shuffle_seen.clear();
        if let Some(cur) = self.queue.current {
            self.shuffle_seen.insert(cur);
        }
        self.status = if self.shuffle {
            "Shuffle on.".into()
        } else {
            "Shuffle off.".into()
        };
        self.save_state();
    }

    pub fn cycle_repeat(&mut self) {
        if !self.live {
            return;
        }
        self.repeat = self.repeat.next();
        self.status = format!("{}.", self.repeat.label());
        self.save_state();
    }

    pub fn toggle_autoplay(&mut self) {
        if !self.live {
            return;
        }
        self.autoplay = !self.autoplay;
        if self.autoplay {
            self.status = "Smart radio autoplay on.".into();
            self.ensure_radio(false);
        } else {
            self.pending_radio_advance = false;
            self.radio_loading = false;
            self.radio_pending = None;
            self.next_radio_ticket();
            self.queue.radio.clear();
            self.queue.radio_seed_title = None;
            self.status = "Radio autoplay off.".into();
        }
        self.save_state();
    }

    pub fn toggle_like(&mut self) {
        if !self.live {
            return;
        }
        let Some(track) = self.lyric_track().cloned() else {
            return;
        };
        let vid = track.video_id;
        let next = !self.liked.get(&vid).copied().unwrap_or(false);
        self.liked.insert(vid.clone(), next);
        if next {
            self.note_artist_affinity(&track.artist);
        }
        self.status = if next {
            "Liking..."
        } else {
            "Removing like..."
        }
        .into();
        self.request(Request::SetLike(self.epoch, vid, next));
    }

    pub fn toggle_help(&mut self) {
        if !self.live {
            return;
        }
        self.vinyl.grab = None;
        self.input = None;
        self.editor.clear();
        self.settings = false;
        self.help = !self.help;
    }

    pub fn toggle_settings(&mut self) {
        if !self.live {
            return;
        }
        self.vinyl.grab = None;
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.zen = false;
        self.settings = !self.settings;
    }

    pub fn settings_step(&mut self, delta: isize) {
        if !self.settings {
            return;
        }
        let max = SETTING_ITEMS.len().saturating_sub(1);
        self.settings_cursor = self.settings_cursor.saturating_add_signed(delta).min(max);
    }

    pub fn search_history_len(&self) -> usize {
        self.saved.search_history.len()
    }

    pub fn lyric_offsets_len(&self) -> usize {
        self.saved.lyric_offsets.len()
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn discord_client_id(&self) -> Option<&str> {
        self.saved.discord_client_id.as_deref()
    }

    pub fn setting_value(&self, item: SettingItem) -> String {
        match item {
            SettingItem::Volume => {
                if self.sound.muted {
                    format!("MUTE ({}%)", self.sound.volume)
                } else {
                    format!("{}%", self.sound.volume)
                }
            }
            SettingItem::SeekStep => format!("{}s", self.seek_secs),
            SettingItem::Shuffle => if self.shuffle { "On" } else { "Off" }.into(),
            SettingItem::Repeat => match self.repeat {
                Repeat::Off => "Off",
                Repeat::All => "Queue",
                Repeat::One => "Track",
            }
            .into(),
            SettingItem::Autoplay => if self.autoplay { "On" } else { "Off" }.into(),
            SettingItem::ArtMode => self
                .art_mode
                .label()
                .strip_prefix("Art: ")
                .unwrap_or(self.art_mode.label())
                .into(),
            SettingItem::Motion => if self.motion { "On" } else { "Low-power" }.into(),
            SettingItem::Sparkles => if self.sparkles { "On" } else { "Off" }.into(),
            SettingItem::Spectrum => if self.fft_enabled { "On" } else { "Off" }.into(),
            SettingItem::LyricMode => self.lyric_mode.pill().into(),
            SettingItem::CodeLang => match self.code_lang {
                CodeLang::Rust => "Rust",
                CodeLang::Python => "Python",
                CodeLang::JavaScript => "JavaScript",
            }
            .into(),
            SettingItem::TrackSync => {
                if self.lyric_track().is_none() {
                    "No track".into()
                } else {
                    let ms = self.lyric_offset_ms();
                    if ms == 0 {
                        "0.00s".into()
                    } else {
                        format!("{:+.2}s", ms as f64 / 1000.0)
                    }
                }
            }
            SettingItem::DiscordRpc => {
                if cfg!(target_os = "linux") {
                    if self.discord_rpc { "On" } else { "Off" }.into()
                } else {
                    "Linux only".into()
                }
            }
            SettingItem::ClearHistory => {
                let n = self.saved.search_history.len();
                if n == 0 {
                    "Empty".into()
                } else {
                    format!("{n} saved")
                }
            }
            SettingItem::ClearOffsets => {
                let n = self.saved.lyric_offsets.len();
                if n == 0 {
                    "Empty".into()
                } else {
                    format!("{n} saved")
                }
            }
            SettingItem::ResetPrefs => "Defaults".into(),
            SettingItem::SignOut => "Lock app".into(),
        }
    }

    pub fn click_setting(&mut self, idx: usize, dir: i8) {
        if !self.live || !self.settings || idx >= SETTING_ITEMS.len() {
            return;
        }
        let item = SETTING_ITEMS[idx];
        if item.confirm_on_click() && self.settings_cursor != idx {
            self.settings_cursor = idx;
            self.status = format!("Click again or press Enter to run: {}.", item.label());
            return;
        }
        self.settings_cursor = idx;
        self.adjust_setting(idx, dir);
    }

    pub fn adjust_setting(&mut self, idx: usize, dir: i8) {
        let Some(&item) = SETTING_ITEMS.get(idx) else {
            return;
        };
        if !self.live {
            return;
        }
        match item {
            SettingItem::Volume => {
                if dir == 0 {
                    self.toggle_mute();
                } else {
                    self.volume(if dir < 0 { -5 } else { 5 });
                }
            }
            SettingItem::SeekStep => {
                self.seek_secs =
                    state::step_seek_secs(self.seek_secs, if dir < 0 { -1 } else { 1 });
                self.status = format!("Seek step: {}s.", self.seek_secs);
                self.save_state();
            }
            SettingItem::Shuffle => self.toggle_shuffle(),
            SettingItem::Repeat => {
                if dir < 0 {
                    self.repeat = self.repeat.next();
                }
                self.cycle_repeat();
            }
            SettingItem::Autoplay => self.toggle_autoplay(),
            SettingItem::ArtMode => {
                if dir < 0 {
                    for _ in 0..3 {
                        self.art_mode = self.art_mode.next();
                    }
                }
                self.cycle_art_mode();
            }
            SettingItem::Motion => {
                self.motion = !self.motion;
                self.status = if self.motion {
                    "Motion enabled."
                } else {
                    "Motion paused (low-power)."
                }
                .into();
                self.save_state();
            }
            SettingItem::Sparkles => {
                self.sparkles = !self.sparkles;
                self.status = if self.sparkles {
                    "Background sparkles on."
                } else {
                    "Background sparkles off."
                }
                .into();
                self.save_state();
            }
            SettingItem::Spectrum => {
                self.fft_enabled = !self.fft_enabled;
                if !self.fft_enabled {
                    self.spectrum.set_active(false);
                    self.bands = None;
                }
                self.status = if self.fft_enabled {
                    "Live FFT spectrum on."
                } else {
                    "Live FFT spectrum off."
                }
                .into();
                self.save_state();
            }
            SettingItem::LyricMode => {
                let target = if dir < 0 {
                    self.lyric_mode.next().next()
                } else {
                    self.lyric_mode.next()
                };
                self.set_lyric_mode(target);
            }
            SettingItem::CodeLang => {
                if dir < 0 {
                    self.code_lang = self.code_lang.next();
                }
                self.cycle_code_lang();
            }
            SettingItem::TrackSync => {
                if self.lyric_track().is_none() {
                    self.status = "Select or play a track to adjust lyric offset.".into();
                } else if dir == 0 {
                    self.nudge_lyric_offset(0);
                } else {
                    self.nudge_lyric_offset(if dir < 0 { -250 } else { 250 });
                }
            }
            SettingItem::DiscordRpc => {
                if !cfg!(target_os = "linux") {
                    self.status = "Discord IPC is only supported on Linux.".into();
                    return;
                }
                self.discord_rpc = !self.discord_rpc;
                self.status = if self.discord_rpc {
                    "Discord Rich Presence on."
                } else {
                    "Discord Rich Presence off."
                }
                .into();
                self.save_state();
            }
            SettingItem::ClearHistory if dir == 0 => {
                let n = self.saved.search_history.len();
                self.saved.search_history.clear();
                self.history_idx = None;
                self.save_state();
                self.status = if n == 0 {
                    "Search history is already empty.".into()
                } else {
                    format!(
                        "Cleared {n} search history item{}.",
                        if n == 1 { "" } else { "s" }
                    )
                };
            }
            SettingItem::ClearOffsets if dir == 0 => {
                let n = self.saved.lyric_offsets.len();
                self.saved.lyric_offsets.clear();
                self.save_state();
                self.status = if n == 0 {
                    "No saved lyric offsets to clear.".into()
                } else {
                    format!(
                        "Cleared {n} saved lyric offset{}.",
                        if n == 1 { "" } else { "s" }
                    )
                };
            }
            SettingItem::ResetPrefs if dir == 0 => {
                self.reset_preferences();
            }
            SettingItem::SignOut if dir == 0 => {
                self.logout();
            }
            _ => (),
        }
    }

    fn reset_preferences(&mut self) {
        self.saved.reset_preferences();
        self.motion = self.saved.motion;
        self.sparkles = self.saved.sparkles;
        self.fft_enabled = self.saved.fft_enabled;
        self.seek_secs = self.saved.seek_secs;
        self.discord_rpc = self.saved.discord_rpc;
        self.shuffle = self.saved.shuffle;
        self.repeat = self.saved.repeat;
        self.autoplay = self.saved.autoplay;
        self.art_mode = self.saved.art_mode;
        self.lyric_mode = self.saved.lyric_mode;
        self.code_lang = self.saved.code_lang;
        self.audio.set_volume(self.saved.volume);
        if self.sound.muted != self.saved.muted {
            self.audio.toggle_mute();
        }
        self.sound = self.audio.snapshot();
        self.save_state();
        self.status = "Preferences restored to defaults.".into();
    }

    pub fn back(&mut self) {
        if !self.live {
            return;
        }
        if self.help {
            self.help = false;
        } else if self.settings {
            self.settings = false;
        } else if self.zen {
            self.zen = false;
            self.lyric_scroll = 0;
        } else if self.lyrics_open {
            self.lyrics_open = false;
            self.lyric_scroll = 0;
        } else if self.page == Page::Release {
            self.back_to_shelf();
        } else if self.page == Page::Playlist {
            self.back_to_playlists();
        }
    }

    pub fn click_item(&mut self, at: usize) {
        if !self.live
            || self.help
            || self.settings
            || self.lyrics_open
            || self.zen
            || at >= self.count()
        {
            return;
        }
        self.input = None;
        self.editor.clear();
        if self.cursor == at {
            self.activate();
        } else {
            self.select(at);
        }
    }

    pub fn toggle_play(&mut self) {
        if !self.live {
            return;
        }
        if matches!(
            self.sound.state,
            State::Playing | State::Paused | State::Loading
        ) {
            self.audio.toggle();
        } else if self.queue.tracks.is_empty() && self.selected().is_some() {
            self.activate();
        } else {
            self.play(self.queue.current.unwrap_or(0));
        }
    }

    pub fn step_track(&mut self, delta: isize) {
        if self.live {
            self.skip(delta);
        }
    }

    pub fn seek_fraction(&mut self, fraction: f64) {
        if self.live
            && self.sound.duration > 0.
            && matches!(self.sound.state, State::Playing | State::Paused)
        {
            let target = fraction.clamp(0., 1.) * self.sound.duration;
            self.audio
                .seek((target - self.sound.elapsed).round() as i64);
        }
    }

    pub fn volume(&mut self, delta: i32) {
        if self.live {
            self.audio.volume(delta);
            self.sound = self.audio.snapshot();
            self.show_vol_hud();
            self.save_state();
        }
    }

    pub fn set_volume(&mut self, value: i32) {
        if self.live {
            self.audio.set_volume(value);
            self.sound = self.audio.snapshot();
            self.show_vol_hud();
            self.save_state();
        }
    }

    pub fn set_volume_fraction(&mut self, fraction: f64) {
        let pct = (fraction.clamp(0.0, 1.0) * 100.0).round() as i32;
        self.set_volume(pct);
    }

    pub fn toggle_mute(&mut self) {
        if self.live {
            self.audio.toggle_mute();
            self.sound = self.audio.snapshot();
            self.show_vol_hud();
            self.save_state();
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        if self.live && self.settings && self.input.is_none() {
            self.settings_step(delta.signum());
        } else if self.live && !self.help && self.input.is_none() {
            self.move_by(delta);
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.input.is_some() {
            self.editor.insert(text);
        }
    }

    pub fn trigger_retry(&mut self) {
        if self.live {
            self.retry();
        }
    }

    pub fn sign_in_browser(&mut self) {
        if self.live || self.busy {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.busy = true;
        self.browser_auth = true;
        self.status = "Opening browser window for YouTube Music sign-in...".into();
        let c = Arc::new(AtomicBool::new(false));
        self.cancel = Some(c.clone());
        self.request(Request::LoginBrowser(c));
    }

    pub fn sign_in_oauth(&mut self) {
        if self.live || self.busy {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.busy = true;
        self.browser_auth = false;
        self.status = "Requesting device code...".into();
        let c = Arc::new(AtomicBool::new(false));
        self.cancel = Some(c.clone());
        self.request(Request::Login(c));
    }

    pub fn open_cookie_input(&mut self) {
        if !self.live && !self.busy {
            self.edit(Input::Cookie);
            self.status =
                "Paste Cookie header or Copy as cURL from music.youtube.com, then press Enter."
                    .into();
        }
    }

    pub fn open_client_input(&mut self) {
        if !self.live && !self.busy {
            self.edit(Input::Client);
            self.status = "Enter path to Google OAuth client JSON, then press Enter.".into();
        }
    }

    pub fn open_verify_url(&mut self) {
        if let Some((url, _)) = &self.code {
            if open::that_detached(url).is_err() {
                self.status = "Open the verification URL manually.".into();
            }
        }
    }

    pub fn cancel_auth(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
            self.code = None;
            self.status = "Cancelling...".into();
        }
    }

    /// Apply an incoming Linux MPRIS D-Bus command. Returns `true` if Quit was requested.
    pub fn apply_mpris(&mut self, cmd: MprisCmd) -> bool {
        if cmd == MprisCmd::Quit {
            return true;
        }
        if !self.live {
            return false;
        }
        match cmd {
            MprisCmd::Play => {
                if matches!(
                    self.sound.state,
                    State::Paused | State::Loading | State::Playing
                ) {
                    self.audio.set_paused(false);
                } else if !self.queue.tracks.is_empty() {
                    self.play(self.queue.current.unwrap_or(0));
                }
            }
            MprisCmd::Pause => self.audio.set_paused(true),
            MprisCmd::PlayPause => self.toggle_play(),
            MprisCmd::Stop => self.audio.stop(),
            MprisCmd::Next => self.step_track(1),
            MprisCmd::Previous => self.step_track(-1),
            MprisCmd::SeekSecs(delta) => self.audio.seek(delta),
            MprisCmd::SetPositionSecs(pos) => {
                if matches!(self.sound.state, State::Playing | State::Paused) {
                    self.audio.seek((pos - self.sound.elapsed).round() as i64);
                }
            }
            MprisCmd::SetVolume(pct) => {
                self.set_volume(pct);
            }
            MprisCmd::SetShuffle(on) => {
                if self.shuffle != on {
                    self.toggle_shuffle();
                }
            }
            MprisCmd::SetRepeat(rep) => {
                self.repeat = rep;
                self.save_state();
            }
            MprisCmd::Quit => return true,
        }
        false
    }

    fn retry(&mut self) {
        self.media_retry = self.media_retry.wrapping_add(1);
        if self.page == Page::Queue && !self.lyrics_open && !self.zen {
            if self.autoplay && self.now().is_some() {
                self.status = "Refreshing radio recommendations...".into();
                self.ensure_radio(true);
            }
            return;
        }
        if self.lyrics_open || self.zen || !self.catalog_failed {
            self.status = "Reloading...".into();
            return;
        }
        let source = match self.page {
            Page::Albums => Source::Albums(self.album_query.clone()),
            Page::Release => {
                let Some(a) = self.release.clone() else {
                    return;
                };
                Source::Release(a)
            }
            Page::Playlists => Source::Playlists,
            Page::Playlist => {
                let Some(p) = self.active_playlist.clone() else {
                    return;
                };
                Source::Playlist(p)
            }
            Page::Search => Source::Songs(self.query.clone()),
            Page::Library => Source::Library,
            Page::Queue => return,
        };
        let shelf_cursor = self.shelf_cursor;
        let playlist_cursor = self.playlist_cursor;
        self.browse(source);
        if self.page == Page::Release {
            self.shelf_cursor = shelf_cursor;
        } else if self.page == Page::Playlist {
            self.playlist_cursor = playlist_cursor;
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        use KeyCode::*;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == Char('c') {
            return true;
        }
        if let Some(mode) = self.input {
            match key.code {
                Esc => {
                    self.input = None;
                    self.history_idx = None;
                    self.editor.clear();
                }
                Tab | BackTab if mode == Input::Search => {
                    self.scope = if self.scope == Scope::Songs {
                        Scope::Albums
                    } else {
                        Scope::Songs
                    };
                }
                Up if mode == Input::Search => self.history_step(-1),
                Down if mode == Input::Search => self.history_step(1),
                Enter => {
                    self.input = None;
                    self.history_idx = None;
                    let text = self.editor.value.trim().to_owned();
                    self.editor.clear();
                    if !text.is_empty() {
                        match mode {
                            Input::Search if self.live => {
                                self.saved.record_search(&text);
                                self.save_state();
                                self.browse(match self.scope {
                                    Scope::Songs => Source::Songs(text),
                                    Scope::Albums => Source::Albums(Some(text)),
                                });
                            }
                            Input::Client if !self.live => {
                                self.busy = true;
                                self.status = "Importing client...".into();
                                self.request(Request::Import(text.trim_matches('"').to_owned()));
                            }
                            Input::Cookie if !self.live => {
                                self.busy = true;
                                self.browser_auth = false;
                                self.status = "Verifying YouTube Music cookie...".into();
                                self.request(Request::LoginCookie(text));
                            }
                            _ => (),
                        }
                    }
                }
                _ => {
                    self.history_idx = None;
                    self.editor.key(key);
                }
            }
            return false;
        }
        let code = match key.code {
            Char(c) => Char(c.to_ascii_lowercase()),
            other => other,
        };
        if code == Char('q') {
            return true;
        }
        if code == Char('m') {
            self.motion = !self.motion;
            self.status = if self.motion {
                "Motion enabled."
            } else {
                "Motion paused."
            }
            .into();
            self.save_state();
            return false;
        }
        if !self.live {
            match code {
                Enter if !self.busy => self.sign_in_browser(),
                Char('c') if !self.busy => self.open_cookie_input(),
                Char('o') if !self.busy => self.sign_in_oauth(),
                Char('i') if !self.busy => self.open_client_input(),
                Char('b') if self.code.is_some() => self.open_verify_url(),
                Esc => self.cancel_auth(),
                _ => (),
            }
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && code == Char('l') {
            self.logout();
            return false;
        }
        if code == Char('?') {
            self.toggle_help();
            return false;
        }
        if matches!(code, Char(',' | '6')) {
            self.toggle_settings();
            return false;
        }
        if self.help {
            if code == Esc {
                self.help = false;
            }
            return false;
        }
        if self.settings {
            match code {
                Esc | Backspace => self.settings = false,
                Up | Char('k') => self.settings_step(-1),
                Down | Char('j') => self.settings_step(1),
                PageUp => self.settings_step(-5),
                PageDown => self.settings_step(5),
                Home => self.settings_cursor = 0,
                End => self.settings_cursor = SETTING_ITEMS.len().saturating_sub(1),
                Left | Char('h') => self.adjust_setting(self.settings_cursor, -1),
                Right | Char('l') => self.adjust_setting(self.settings_cursor, 1),
                Enter | Char(' ') => self.adjust_setting(self.settings_cursor, 0),
                Char('+') | Char('=') => self.volume(5),
                Char('-') | Char('_') => self.volume(-5),
                Char('x') | Char('0') => self.toggle_mute(),
                _ => (),
            }
            return false;
        }
        if code == Char('z') {
            self.toggle_zen();
            return false;
        }
        if matches!(code, Char('y' | '5')) {
            self.toggle_lyrics();
            return false;
        }
        match code {
            Char('/') => self.edit(Input::Search),
            Char('l' | '1') => self.browse(Source::Library),
            Char('b' | '2') => self.browse(Source::Albums(None)),
            Char('g' | '3') => self.browse(Source::Playlists),
            Char('k' | '4') => self.open_queue(),
            Char('v') => self.cycle_art_mode(),
            Char('t') => self.cycle_lyric_mode(),
            Char('e') => self.cycle_code_lang(),
            Char('s') => self.toggle_shuffle(),
            Char('o') => self.cycle_repeat(),
            Char('u') => self.toggle_autoplay(),
            Char('h') => self.toggle_like(),
            Char('[') => self.nudge_lyric_offset(-250),
            Char(']') => self.nudge_lyric_offset(250),
            Char('\\') => self.nudge_lyric_offset(0),
            Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.volume(5),
            Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.volume(-5),
            Up => self.move_by(-1),
            Down => self.move_by(1),
            PageUp => self.move_by(-8),
            PageDown => self.move_by(8),
            Esc | Backspace if self.zen => {
                self.zen = false;
                self.lyric_scroll = 0;
            }
            Esc | Backspace if self.lyrics_open => {
                self.lyrics_open = false;
                self.lyric_scroll = 0;
            }
            Esc | Backspace if self.page == Page::Release => self.back_to_shelf(),
            Esc | Backspace if self.page == Page::Playlist => self.back_to_playlists(),
            Home if self.lyrics_open || self.zen => self.lyric_scroll = 0,
            Enter if self.lyrics_open || self.zen => {
                if self.now().is_none() && self.selected().is_some() {
                    self.activate();
                }
                self.lyric_scroll = 0;
            }
            Enter => self.activate(),
            Char('r') => self.retry(),
            Char('a') if !self.lyrics_open && !self.zen => {
                if self.page == Page::Queue && self.cursor >= self.queue.tracks.len() {
                    let r_idx = self.cursor - self.queue.tracks.len();
                    if r_idx < self.queue.radio.len() {
                        let t = self.queue.radio.remove(r_idx);
                        self.status = format!("Queued: {}", t.title);
                        self.queue.add(t);
                        self.move_by(0);
                        self.save_state();
                    }
                } else if let Some(t) = self.selected().cloned() {
                    self.status = format!("Queued: {}", t.title);
                    self.queue.add(t);
                    self.save_state();
                }
            }
            Char('d') if self.page == Page::Queue && !self.lyrics_open && !self.zen => {
                if self.cursor < self.queue.tracks.len() {
                    if self.queue.remove(self.cursor) {
                        self.move_by(0);
                        self.save_state();
                    }
                } else {
                    let r_idx = self.cursor - self.queue.tracks.len();
                    if r_idx < self.queue.radio.len() {
                        let dropped = self.queue.radio.remove(r_idx);
                        self.dismissed_ids.insert(dropped.video_id.clone());
                        self.dismissed_keys
                            .insert(core_song_key(&dropped.title, &dropped.artist));
                        self.note_artist_skip(&dropped.artist);
                        self.move_by(0);
                        self.status = format!("Dismissed: {}", dropped.title);
                        self.ensure_radio(false);
                    }
                }
            }
            Char('c') if self.page == Page::Queue && !self.lyrics_open && !self.zen => {
                let n = self.queue.clear_upcoming();
                if n > 0 {
                    self.move_by(0);
                    self.save_state();
                    self.status =
                        format!("Cleared {n} queued track{}.", if n == 1 { "" } else { "s" });
                }
            }
            Char('n') => self.skip(1),
            Char('p') => self.skip(-1),
            Char(' ') => self.toggle_play(),
            Left if self.page == Page::Albums && !self.lyrics_open && !self.zen => self.move_by(-1),
            Right if self.page == Page::Albums && !self.lyrics_open && !self.zen => self.move_by(1),
            Left => self.audio.seek(-self.seek_secs),
            Right => self.audio.seek(self.seek_secs),
            Char('+') | Char('=') => self.volume(5),
            Char('-') | Char('_') => self.volume(-5),
            Char('x') | Char('0') => self.toggle_mute(),
            _ => (),
        }
        false
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        self.save_state();
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ch(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }
    fn track(name: &str) -> Track {
        Track {
            title: name.into(),
            artist: "artist".into(),
            video_id: "abcdefghijk".into(),
            album: None,
            cover: None,
            duration_secs: None,
        }
    }
    #[test]
    fn locked_and_logged_out_cannot_browse_or_enqueue() {
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        for c in ['/', 'k', 'a', 'z', 's', 'o', 'h'] {
            d.key(ch(c));
        }
        assert!(d.input.is_none() && !d.zen && work.try_recv().is_err());
        d.receive(Reply::Restored(Ok(true)));
        assert!(matches!(
            work.recv().unwrap(),
            Request::Browse(_, Source::Library)
        ));
        d.receive(Reply::Rows(
            d.ticket(),
            Ok(Items::Tracks(vec![track("first")])),
        ));
        d.key(ch('a'));
        d.key(ch('k'));
        assert_eq!(d.rows()[0].title, "first");
        d.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        d.receive(Reply::Rows(
            d.ticket() - 1,
            Ok(Items::Tracks(vec![track("late")])),
        ));
        assert!(!d.live && d.rows().is_empty() && d.queue.tracks.is_empty());
    }
    #[test]
    fn search_keyflow_renders_only_current_results_and_selected_queue_row() {
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        d.receive(Reply::Restored(Ok(true)));
        let _ = work.recv().unwrap();
        let old = d.ticket();
        for c in "/malam".chars() {
            d.key(ch(c));
        }
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(work.recv().unwrap(), Request::Browse(_, Source::Songs(q)) if q == "malam")
        );
        d.receive(Reply::Rows(old, Ok(Items::Tracks(vec![track("Basi")]))));
        d.receive(Reply::Rows(
            d.ticket(),
            Ok(Items::Tracks(vec![
                track("Siaran Malam"),
                track("Jalur Malam"),
            ])),
        ));
        d.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        d.key(ch('A'));
        d.key(ch('K'));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| {
                crate::screen::draw(
                    f,
                    &d,
                    &crate::media::Media::new(),
                    &mut Vec::new(),
                    &mut DiscHit::default(),
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let text = buf.content.iter().map(|c| c.symbol()).collect::<String>();
        assert!(
            text.contains("Queue")
                && text.contains("Jalur Malam")
                && !text.contains("Siaran Malam")
                && !text.contains("Basi")
        );
        d.key(ch('d'));
        assert!(d.rows().is_empty());
    }
    #[test]
    fn selected_duplicate_stays_current_when_history_is_removed() {
        let mut q = Queue::default();
        q.start(&[track("a"), track("b"), track("c")], 1);
        q.add(track("b"));
        q.add(track("d"));
        assert_eq!(
            q.tracks
                .iter()
                .map(|t| t.title.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "b", "d", "c"]
        );
        assert!(!q.remove(1));
        assert!(q.remove(0));
        assert_eq!(q.current, Some(0));
        assert_eq!(q.tracks[0].title, "b");
    }
    #[test]
    fn modes_offsets_search_history_and_mpris_commands_work() {
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        d.receive(Reply::Restored(Ok(true)));
        let _ = work.recv().unwrap();
        d.receive(Reply::Rows(
            d.ticket(),
            Ok(Items::Tracks(vec![track("One")])),
        ));

        // Art mode, shuffle, repeat, zen
        assert_eq!(d.art_mode, ArtMode::Hd);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Braille);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Ascii);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Cassette);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Turntable);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Hd);
        assert_eq!(d.lyric_mode, LyricMode::Original);
        assert_eq!(d.code_lang, CodeLang::Rust);
        d.key(ch('t'));
        assert_eq!(d.lyric_mode, LyricMode::Coding);
        d.key(ch('e'));
        assert_eq!(d.code_lang, CodeLang::Python);
        d.key(ch('e'));
        assert_eq!(d.code_lang, CodeLang::JavaScript);
        d.key(ch('e'));
        assert_eq!(d.code_lang, CodeLang::Rust);
        d.key(ch('t'));
        assert_eq!(d.lyric_mode, LyricMode::Word);
        d.key(ch('t'));
        assert_eq!(d.lyric_mode, LyricMode::Original);
        d.key(ch('s'));
        assert!(d.shuffle);
        d.key(ch('o'));
        assert_eq!(d.repeat, Repeat::All);
        d.key(ch('o'));
        assert_eq!(d.repeat, Repeat::One);
        d.key(ch('z'));
        assert!(d.zen);
        d.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!d.zen);

        // Lyrics sync offset
        d.key(ch(']'));
        d.key(ch(']'));
        assert_eq!(d.lyric_offset_ms(), 500);
        d.key(ch('['));
        assert_eq!(d.lyric_offset_ms(), 250);
        d.key(ch('\\'));
        assert_eq!(d.lyric_offset_ms(), 0);

        // Search history recall
        for c in "/tulus".chars() {
            d.key(ch(c));
        }
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let _ = work.recv().unwrap();
        d.key(ch('/'));
        d.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(d.editor.value, "tulus");
        d.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // MPRIS commands
        assert!(!d.apply_mpris(MprisCmd::SetShuffle(false)));
        assert!(!d.shuffle);
        assert!(!d.apply_mpris(MprisCmd::SetRepeat(Repeat::Off)));
        assert_eq!(d.repeat, Repeat::Off);
        assert!(d.apply_mpris(MprisCmd::Quit));
    }

    #[test]
    fn vinyl_click_seeks_plus_minus_10s_pull_springs_back_and_spin_scrubs() {
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        d.receive(Reply::Restored(Ok(true)));
        let _ = work.recv().unwrap();
        d.queue.tracks.push(track("Vinyl Test"));
        d.queue.current = Some(0);
        d.sound.state = State::Playing;
        d.sound.elapsed = 60.0;
        d.sound.duration = 200.0;

        let hit = DiscHit {
            bounds: ratatui::layout::Rect::new(40, 5, 16, 12),
            cx: 42.0,
            cy: 11.0,
            cx2: None,
            pullable: true,
        };

        // 1. Simple left-click seeks +10s with positive spin kick.
        assert!(d.disc_down(50, 11, false, hit));
        assert!(d.disc_up());
        assert_eq!(d.vinyl_hud(), Some("+10s"));
        assert!(d.vinyl.spin_vel > 5.0);

        // 2. Right-click seeks -10s with negative spin kick.
        d.vinyl.spin_vel = 0.0;
        assert!(d.disc_down(50, 11, true, hit));
        assert_eq!(d.vinyl_hud(), Some("-10s"));
        assert!(d.vinyl.spin_vel < -5.0);

        // 3. Pull straight out of jacket, release -> elastic spring returns cleanly to (0, 0).
        assert!(d.disc_down(50, 11, false, hit));
        assert!(d.disc_drag(64, 11));
        assert!(d.vinyl_pose().pull_x > 10.0);
        assert!(d.is_disc_grabbed());
        assert!(d.disc_up());
        assert!(!d.is_disc_grabbed());
        let now = Instant::now();
        for _ in 0..80 {
            d.vinyl.step(0.03, false, true, now);
        }
        let pose = d.vinyl_pose();
        assert_eq!((pose.pull_x, pose.pull_y), (0.0, 0.0));

        // 4. Rotary drag on cassette reel scrubs track position forward and updates angle.
        let cass_hit = DiscHit {
            bounds: ratatui::layout::Rect::new(30, 5, 36, 12),
            cx: 40.0,
            cy: 11.0,
            cx2: Some(56.0),
            pullable: false,
        };
        let a0 = d.vinyl_pose().angle;
        assert!(d.disc_down(46, 11, false, cass_hit));
        assert!(d.disc_drag(44, 13));
        assert!(d.disc_drag(40, 14));
        assert!(d.disc_drag(36, 13));
        assert_ne!(d.vinyl_pose().angle, a0);
        let hud = d.vinyl_hud().unwrap_or("");
        assert!(hud.contains("1:00 →"), "expected scrub HUD, got {hud:?}");
        assert!(d.disc_up());
    }

    #[test]
    fn library_and_search_start_single_track_with_smart_radio_not_queue_dump() {
        let mk = |id: &str, title: &str, artist: &str| Track {
            video_id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: None,
            cover: None,
            duration_secs: Some(210),
        };
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        d.receive(Reply::Restored(Ok(true)));
        let _ = work.recv().unwrap(); // Library browse

        // Load 3 saved Library tracks and play track 0 ("Iris").
        d.receive(Reply::Rows(
            d.ticket(),
            Ok(Items::Tracks(vec![
                mk("seed_111111", "Iris", "The Goo Goo Dolls"),
                mk("saved_22222", "Saved Two", "Artist Two"),
                mk("saved_33333", "Saved Three", "Artist Three"),
            ])),
        ));
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Queue must hold ONLY the chosen song — NOT dump all saved Library tracks!
        assert_eq!(d.queue.tracks.len(), 1);
        assert_eq!(d.queue.upcoming_count(), 0);
        assert_eq!(d.now().unwrap().title, "Iris");

        // Immediate background radio request was triggered for the seed song.
        let mut radio_req = None;
        while let Ok(req) = work.try_recv() {
            if let Request::UpNext(rt, ep, vid) = req {
                radio_req = Some((rt, ep, vid));
            }
        }
        let (rt, ep, vid) = radio_req.expect("expected immediate UpNext prefetch");
        assert_eq!(vid, "seed_111111");

        // Pressing Next while radio is still loading queues pending advance and auto-plays on reply.
        d.shuffle = true; // Verify shuffle does NOT loop back into single-song history!
        d.key(ch('n'));
        assert!(d.pending_radio_advance);

        d.receive(Reply::UpNext(
            rt,
            ep,
            vid,
            Ok(vec![
                mk(
                    "dup_1111111",
                    "Iris (Official Music Video)",
                    "The Goo Goo Dolls",
                ),
                mk("same_artist", "Better Days", "The Goo Goo Dolls"),
                mk("rec_1111111", "Yellow", "Coldplay"),
                mk("rec_2222222", "Creep", "Radiohead"),
                mk("rec_3333333", "Wonderwall", "Oasis"),
                mk("rec_4444444", "The Reason", "Hoobastank"),
                mk("rec_5555555", "Yellow Live", "Coldplay"),
            ]),
        ));
        assert!(!d.pending_radio_advance);
        let playing_after_next = d.now().unwrap().clone();
        assert_ne!(playing_after_next.video_id, "seed_111111");
        assert_ne!(playing_after_next.video_id, "dup_1111111");
        assert!(d.current_from_radio);

        // Quick-skipping a radio track (<22s) pushes that artist back in `queue.radio`.
        d.shuffle = false;
        d.sound.elapsed = 8.0;
        let skipped_artist = primary_artist_key(&playing_after_next.artist);
        d.key(ch('n'));
        assert!(d.skipped_artists.get(&skipped_artist).copied().unwrap_or(0) >= 1);
        assert_ne!(primary_artist_key(&d.now().unwrap().artist), skipped_artist);

        // Manual `A` queue addition always plays BEFORE radio picks.
        let manual = mk("man_1111111", "Manually Queued", "Special Artist");
        d.queue.add(manual);
        assert_eq!(d.queue.upcoming_count(), 1);
        d.key(ch('n'));
        assert_eq!(d.now().unwrap().video_id, "man_1111111");
        assert_eq!(d.queue.upcoming_count(), 0);

        // Album (`Page::Release`) still loads full sequential album context.
        d.page = Page::Release;
        d.release = Some(Album {
            id: "MPREb_test".into(),
            title: "Test Album".into(),
            artist: "Band".into(),
            cover: None,
        });
        d.catalog = vec![
            mk("alb_1111111", "Track 1", "Band"),
            mk("alb_2222222", "Track 2", "Band"),
            mk("alb_3333333", "Track 3", "Band"),
        ];
        d.cursor = 0;
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(d.queue.tracks.len(), 3);
        assert_eq!(d.queue.upcoming_count(), 2);
        assert_eq!(d.queue.context_label.as_deref(), Some("Test Album"));
    }

    #[test]
    fn volume_keys_slider_fraction_mute_and_hud_work() {
        let mut d = Deck::new_for_test();
        d.live = true;
        assert_eq!(d.sound.volume, 80);
        assert!(!d.sound.muted);
        assert!(!d.vol_hud_active());

        d.key(ch('-'));
        assert_eq!(d.sound.volume, 75);
        assert!(d.vol_hud_active());

        d.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        assert_eq!(d.sound.volume, 80);

        d.key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(d.sound.volume, 75);

        d.key(ch('x'));
        assert!(d.sound.muted);
        assert_eq!(d.sound.volume, 75);

        // Raising volume automatically unmutes.
        d.key(ch('+'));
        assert!(!d.sound.muted);
        assert_eq!(d.sound.volume, 80);

        // '0' also toggles mute cleanly.
        d.key(ch('0'));
        assert!(d.sound.muted);
        d.set_volume_fraction(0.42);
        assert!(!d.sound.muted);
        assert_eq!(d.sound.volume, 42);
        d.set_volume_fraction(1.5);
        assert_eq!(d.sound.volume, 100);
        d.set_volume_fraction(-0.5);
        assert_eq!(d.sound.volume, 0);
    }

    #[test]
    fn gate_supports_direct_browser_cookie_masking_and_legacy_oauth() {
        let (tx, work) = mpsc::channel();
        let (_, rx) = mpsc::channel();
        let mut d = Deck::with_channels(tx, rx, Arc::default());
        d.receive(Reply::Restored(Ok(false)));
        assert!(!d.busy && !d.live);

        // Enter starts direct browser login (no JSON).
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(d.busy && d.browser_auth);
        let cancel = match work.recv().unwrap() {
            Request::LoginBrowser(c) => c,
            _ => panic!("expected Request::LoginBrowser on Enter"),
        };
        d.receive(Reply::AuthStatus("Sign in to Google...".into()));
        assert_eq!(d.status, "Sign in to Google...");
        d.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(cancel.load(Ordering::Relaxed));
        d.receive(Reply::Signed(Err(MusicError::Other("Sign-in cancelled."))));
        assert!(!d.busy && !d.browser_auth);

        // C opens masked cookie/cURL paste bar without leaking secret text to screen.
        d.key(ch('c'));
        assert_eq!(d.input, Some(Input::Cookie));
        d.paste("SAPISID=super_secret_token_value; SID=1");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 26)).unwrap();
        let mut hits = Vec::new();
        let mut disc = crate::sleeve::DiscHit::default();
        terminal
            .draw(|f| crate::screen::draw(f, &d, &crate::media::Media::new(), &mut hits, &mut disc))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("Cookie / cURL >"));
        assert!(!rendered.contains("super_secret_token_value"));
        d.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            work.recv().unwrap(),
            Request::LoginCookie(raw) if raw.contains("SAPISID=super_secret_token_value")
        ));
        d.receive(Reply::Signed(Err(MusicError::Other("failed"))));

        // O keeps legacy OAuth device flow reachable.
        d.key(ch('o'));
        assert!(d.busy && !d.browser_auth);
        assert!(matches!(work.recv().unwrap(), Request::Login(_)));
    }

    #[test]
    fn settings_panel_adjusts_prefs_clears_data_resets_defaults_and_renders_monochrome() {
        let mut d = Deck::new_for_test();
        d.live = true;
        d.session_kind = "Browser cookie (web.json)";
        d.saved.record_search("Nocturne");
        d.saved.set_offset("abcdefghijk", 500);
        d.queue.start_single(track("Keeper"));

        d.key(ch(','));
        assert!(d.settings);
        assert_eq!(d.settings_cursor, 0);
        d.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        d.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(d.seek_secs, 10);

        let sp_idx = SETTING_ITEMS
            .iter()
            .position(|&i| i == SettingItem::Sparkles)
            .unwrap();
        let fft_idx = SETTING_ITEMS
            .iter()
            .position(|&i| i == SettingItem::Spectrum)
            .unwrap();
        d.adjust_setting(sp_idx, 1);
        d.adjust_setting(fft_idx, 1);
        assert!(!d.sparkles && !d.fft_enabled);

        for (w, h) in [(112, 32), (44, 14)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            let mut hits = Vec::new();
            let mut disc = crate::sleeve::DiscHit::default();
            terminal
                .draw(|f| {
                    crate::screen::draw(f, &d, &crate::media::Media::new(), &mut hits, &mut disc)
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            for cell in &buf.content {
                if let ratatui::style::Color::Rgb(r, g, b) = cell.fg {
                    assert_eq!((r, g), (g, b), "non-monochrome fg in settings");
                }
                if let ratatui::style::Color::Rgb(r, g, b) = cell.bg {
                    assert_eq!((r, g), (g, b), "non-monochrome bg in settings");
                }
            }
            let text: String = buf.content.iter().map(|c| c.symbol()).collect();
            assert!(text.contains("Settings"));
            if w >= 94 {
                assert!(text.contains("Browser cookie (web.json)"));
            }
        }

        let ch_idx = SETTING_ITEMS
            .iter()
            .position(|&i| i == SettingItem::ClearHistory)
            .unwrap();
        d.click_setting(ch_idx, 0);
        assert_eq!(d.search_history_len(), 1);
        d.click_setting(ch_idx, 0);
        assert_eq!(d.search_history_len(), 0);

        let co_idx = SETTING_ITEMS
            .iter()
            .position(|&i| i == SettingItem::ClearOffsets)
            .unwrap();
        d.adjust_setting(co_idx, 0);
        assert_eq!(d.lyric_offsets_len(), 0);

        let rp_idx = SETTING_ITEMS
            .iter()
            .position(|&i| i == SettingItem::ResetPrefs)
            .unwrap();
        d.adjust_setting(rp_idx, 0);
        assert!(d.live && d.queue.tracks.len() == 1);
        assert_eq!(d.seek_secs, 5);
        assert!(d.sparkles && d.fft_enabled);

        d.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!d.settings);
    }
}
