use crate::{
    audio::{Audio, Snapshot, State},
    editor::Editor,
    mpris::MprisCmd,
    music::{Album, Music, MusicError, Playlist, Track},
    spectrum::{BANDS, Spectrum},
    state::{self, ArtMode, Repeat, SavedState},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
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
    Login(Arc<AtomicBool>),
    Import(String),
    Logout,
    Browse(u64, Source),
    UpNext(u64, String),
    LikeState(u64, String),
    SetLike(u64, String, bool),
}

enum Reply {
    Restored(Result<bool, MusicError>),
    Code(String, String),
    Signed(Result<(), MusicError>),
    Imported(Result<(), MusicError>),
    LoggedOut(Result<(), MusicError>),
    Rows(u64, Result<Items, MusicError>),
    UpNext(u64, Result<Vec<Track>, MusicError>),
    LikeState(u64, String, Result<bool, MusicError>),
    Liked(u64, String, bool, Result<(), MusicError>),
}

fn worker(latest: Arc<AtomicU64>) -> (Sender<Request>, Receiver<Reply>) {
    let (tx, work) = mpsc::channel();
    let (updates, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut music = Music::new();
        for req in work {
            let result = match req {
                Request::Restore => Reply::Restored(music.restore()),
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
                Request::UpNext(epoch, vid) => Reply::UpNext(epoch, music.up_next(&vid)),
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
    Search,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Scope {
    Songs,
    Albums,
}

/// Adapted from BitChord DesktopQueue: the playing row has an identity by position,
/// not video ID. Manual additions precede the rest of the source without reversing order.
#[derive(Default)]
pub struct Queue {
    pub tracks: Vec<Track>,
    pub current: Option<usize>,
    user_end: usize,
}
impl Queue {
    fn start(&mut self, tracks: &[Track], at: usize) {
        self.tracks = tracks.to_vec();
        self.current = Some(at);
        self.user_end = at + 1;
    }
    fn add(&mut self, track: Track) {
        let at = self.user_end.max(self.current.map_or(0, |i| i + 1));
        self.tracks.insert(at, track);
        self.user_end = at + 1;
    }
    fn append_radio(&mut self, incoming: Vec<Track>) -> Option<usize> {
        let mut existing: HashSet<String> =
            self.tracks.iter().map(|t| t.video_id.clone()).collect();
        let first_new = self.tracks.len();
        for t in incoming {
            if existing.insert(t.video_id.clone()) {
                self.tracks.push(t);
            }
        }
        (self.tracks.len() > first_new).then_some(first_new)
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
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    shuffle_seen: HashSet<usize>,
    shuffle_rng: u64,
    radio_pending: Option<String>,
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
    pub motion: bool,
    pub frame: usize,
}

impl Deck {
    pub fn new() -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let (work, replies) = worker(generation.clone());
        let saved = state::load();
        let mut deck = Self::with_channels_and_state(work, replies, generation, saved, true);
        deck.request(Request::Restore);
        deck
    }

    #[cfg(test)]
    fn with_channels(
        work: Sender<Request>,
        replies: Receiver<Reply>,
        generation: Arc<AtomicU64>,
    ) -> Self {
        Self::with_channels_and_state(work, replies, generation, SavedState::default(), false)
    }

    fn with_channels_and_state(
        work: Sender<Request>,
        replies: Receiver<Reply>,
        generation: Arc<AtomicU64>,
        saved: SavedState,
        persist: bool,
    ) -> Self {
        let mut audio = Audio::new();
        audio.set_volume(saved.volume);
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
            shuffle: saved.shuffle,
            repeat: saved.repeat,
            autoplay: saved.autoplay,
            shuffle_seen: HashSet::new(),
            shuffle_rng: seed,
            radio_pending: None,
            liked: HashMap::new(),
            like_probed: HashSet::new(),
            motion: saved.motion,
            saved,
            persist,
            history_idx: None,
            catalog_failed: false,
            epoch: 0,
            media_retry: 0,
            entered_at: 0,
            status: "Checking saved session...".into(),
            help: false,
            frame: 0,
        }
    }

    fn save_state(&mut self) {
        if !self.persist {
            return;
        }
        self.saved.volume = self.sound.volume;
        self.saved.motion = self.motion;
        self.saved.shuffle = self.shuffle;
        self.saved.repeat = self.repeat;
        self.saved.autoplay = self.autoplay;
        self.saved.art_mode = self.art_mode;
        if self.live {
            self.saved.queue = self.queue.tracks.clone();
            self.saved.queue_current = self.queue.current;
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
        if matches!(self.page, Page::Albums | Page::Playlists) {
            None
        } else {
            self.rows().get(self.cursor)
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
        self.zen = false;
        self.input = None;
        self.history_idx = None;
        self.editor.clear();
        self.code = None;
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
        self.radio_pending = None;
        self.liked.clear();
        self.like_probed.clear();
        self.shuffle_seen.clear();
        self.epoch = self.epoch.wrapping_add(1);
        self.queue = Queue::default();
        self.cursor = 0;
        self.next_ticket();
        self.audio.stop();
        self.spectrum.set_active(false);
        self.bands = None;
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
            self.queue.user_end = self.queue.current.map_or(0, |i| i + 1);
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
            Reply::Signed(result) => {
                self.busy = false;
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
                    |_| "OAuth client imported. Press Enter to sign in.".into(),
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
            Reply::UpNext(epoch, result) => {
                if !self.live || epoch != self.epoch {
                    return;
                }
                self.radio_pending = None;
                match result {
                    Ok(tracks) => {
                        if let Some(first_new) = self.queue.append_radio(tracks) {
                            self.save_state();
                            if self.sound.state == State::Ended {
                                self.play(first_new);
                            } else {
                                self.status = "Added Up Next radio tracks.".into();
                            }
                        }
                    }
                    Err(e) => {
                        if e.is_expired() {
                            self.lock();
                            self.status = e.to_string();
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
        let active_audio = self.live && self.motion && self.sound.state == State::Playing;
        self.spectrum.set_active(active_audio);
        self.bands = if active_audio {
            self.spectrum.sample()
        } else {
            None
        };
        if self.live && self.sound.state == State::Ended {
            self.on_track_ended();
        }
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

    fn advance(&mut self, from_eof: bool) {
        let len = self.queue.tracks.len();
        if len == 0 {
            return;
        }
        if self.shuffle && len > 1 {
            if let Some(cur) = self.queue.current {
                self.shuffle_seen.insert(cur);
            }
            let candidates: Vec<usize> = (0..len)
                .filter(|i| !self.shuffle_seen.contains(i))
                .collect();
            if !candidates.is_empty() {
                let pick = candidates[self.next_rand() % candidates.len()];
                self.play(pick);
                return;
            }
            if self.repeat == Repeat::All || !from_eof {
                self.shuffle_seen.clear();
                let cur = self.queue.current.unwrap_or(0);
                let mut pick = self.next_rand() % len;
                if pick == cur {
                    pick = (pick + 1) % len;
                }
                self.play(pick);
                return;
            }
        }

        let next = self.queue.current.map_or(0, |i| i + 1);
        if next < len {
            self.play(next);
        } else if self.repeat == Repeat::All {
            self.play(0);
        } else if self.autoplay {
            if let Some(vid) = self.now().map(|t| t.video_id.clone()) {
                if self.radio_pending.as_deref() != Some(vid.as_str()) {
                    self.radio_pending = Some(vid.clone());
                    self.status = "Loading Up Next radio...".into();
                    self.request(Request::UpNext(self.epoch, vid));
                }
            }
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
        if let Some(t) = self.queue.tracks.get(at) {
            let vid = t.video_id.clone();
            self.queue.current = Some(at);
            self.shuffle_seen.insert(at);
            self.lyric_scroll = 0;
            self.audio.play(&vid);
            self.sound = self.audio.snapshot();
            if self.page == Page::Queue {
                self.cursor = at;
            }
            self.probe_like(&vid);
            self.save_state();
        }
    }

    fn skip(&mut self, d: isize) {
        if d > 0 {
            self.advance(false);
        } else if let Some(at) = self.queue.current.and_then(|i| i.checked_add_signed(d)) {
            self.play(at);
        }
    }

    fn count(&self) -> usize {
        match self.page {
            Page::Albums => self.albums.len(),
            Page::Playlists => self.playlists.len(),
            _ => self.rows().len(),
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
        } else if !self.rows().is_empty() {
            if self.page != Page::Queue {
                self.shuffle_seen.clear();
                self.queue.start(&self.catalog, self.cursor);
            }
            self.play(self.cursor);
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
        self.help = false;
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
        self.browse(Source::Library);
    }

    pub fn open_albums(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.browse(Source::Albums(None));
    }

    pub fn open_playlists(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
        self.browse(Source::Playlists);
    }

    pub fn open_queue(&mut self) {
        if !self.live {
            return;
        }
        self.input = None;
        self.editor.clear();
        self.help = false;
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
        self.zen = !self.zen;
        self.lyric_scroll = 0;
        self.entered_at = self.frame;
    }

    pub fn cycle_art_mode(&mut self) {
        if !self.live {
            return;
        }
        self.art_mode = self.art_mode.next();
        self.status = self.art_mode.label().into();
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
        self.status = if self.autoplay {
            "Radio autoplay on.".into()
        } else {
            "Radio autoplay off.".into()
        };
        self.save_state();
    }

    pub fn toggle_like(&mut self) {
        if !self.live {
            return;
        }
        let Some(vid) = self.lyric_track().map(|t| t.video_id.clone()) else {
            return;
        };
        let next = !self.liked.get(&vid).copied().unwrap_or(false);
        self.liked.insert(vid.clone(), next);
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
        self.input = None;
        self.editor.clear();
        self.help = !self.help;
    }

    pub fn back(&mut self) {
        if !self.live {
            return;
        }
        if self.help {
            self.help = false;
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
        if !self.live || self.help || self.lyrics_open || self.zen || at >= self.count() {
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
            self.save_state();
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        if self.live && !self.help && self.input.is_none() {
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
                self.audio.set_volume(pct);
                self.sound = self.audio.snapshot();
                self.save_state();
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
                Char('i') if !self.busy => self.edit(Input::Client),
                Enter if !self.busy => {
                    self.busy = true;
                    self.status = "Requesting device code...".into();
                    let c = Arc::new(AtomicBool::new(false));
                    self.cancel = Some(c.clone());
                    self.request(Request::Login(c));
                }
                Char('b') if self.code.is_some() => {
                    if open::that_detached(&self.code.as_ref().unwrap().0).is_err() {
                        self.status = "Open the verification URL manually.".into();
                    }
                }
                Esc => {
                    if let Some(c) = &self.cancel {
                        c.store(true, Ordering::Relaxed);
                        self.code = None;
                        self.status = "Cancelling...".into();
                    }
                }
                _ => (),
            }
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && code == Char('l') {
            self.logout();
            return false;
        }
        if code == Char('?') {
            self.help = !self.help;
            return false;
        }
        if self.help {
            if code == Esc {
                self.help = false;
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
            Char('s') => self.toggle_shuffle(),
            Char('o') => self.cycle_repeat(),
            Char('u') => self.toggle_autoplay(),
            Char('h') => self.toggle_like(),
            Char('[') => self.nudge_lyric_offset(-250),
            Char(']') => self.nudge_lyric_offset(250),
            Char('\\') => self.nudge_lyric_offset(0),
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
                if let Some(t) = self.rows().get(self.cursor).cloned() {
                    self.status = format!("Queued: {}", t.title);
                    self.queue.add(t);
                    self.save_state();
                }
            }
            Char('d') if self.page == Page::Queue && !self.lyrics_open && !self.zen => {
                if self.queue.remove(self.cursor) {
                    self.move_by(0);
                    self.save_state();
                }
            }
            Char('n') => self.skip(1),
            Char('p') => self.skip(-1),
            Char(' ') => self.toggle_play(),
            Left if self.page == Page::Albums && !self.lyrics_open && !self.zen => self.move_by(-1),
            Right if self.page == Page::Albums && !self.lyrics_open && !self.zen => self.move_by(1),
            Left => self.audio.seek(-5),
            Right => self.audio.seek(5),
            Char('+') | Char('=') => self.volume(5),
            Char('-') => self.volume(-5),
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
            .draw(|f| crate::screen::draw(f, &d, &crate::media::Media::new(), &mut Vec::new()))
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
        assert_eq!(d.art_mode, ArtMode::Ascii);
        d.key(ch('v'));
        assert_eq!(d.art_mode, ArtMode::Braille);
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
}
