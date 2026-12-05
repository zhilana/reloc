//! Persistent user preferences, lyric sync offsets, search history, and queue.
//! Stored atomically beside Reloc settings; session data is cleared on sign-out.

use crate::music::Track;
use directories::BaseDirs;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const STATE_LIMIT: usize = 256 * 1024;
const MAX_HISTORY: usize = 30;
const MAX_OFFSETS: usize = 500;
const MAX_QUEUE: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Repeat off",
            Self::All => "Repeat queue",
            Self::One => "Repeat track",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "all" => Self::All,
            "one" => Self::One,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtMode {
    #[default]
    Hd,
    Braille,
    Ascii,
    Cassette,
    Turntable,
}

impl ArtMode {
    pub fn next(self) -> Self {
        match self {
            Self::Hd => Self::Braille,
            Self::Braille => Self::Ascii,
            Self::Ascii => Self::Cassette,
            Self::Cassette => Self::Turntable,
            Self::Turntable => Self::Hd,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hd => "Art: HD Mono",
            Self::Braille => "Art: Braille HD",
            Self::Ascii => "Art: ASCII HD",
            Self::Cassette => "Art: 3D Cassette",
            Self::Turntable => "Art: 3D Turntable",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Hd => "hd",
            Self::Braille => "braille",
            Self::Ascii => "ascii",
            Self::Cassette => "cassette",
            Self::Turntable => "turntable",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "braille" => Self::Braille,
            "ascii" => Self::Ascii,
            "cassette" => Self::Cassette,
            "turntable" => Self::Turntable,
            _ => Self::Hd,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LyricMode {
    #[default]
    Original,
    Coding,
    Word,
}

impl LyricMode {
    pub fn next(self) -> Self {
        match self {
            Self::Original => Self::Coding,
            Self::Coding => Self::Word,
            Self::Word => Self::Original,
        }
    }

    pub fn pill(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Coding => "Coding",
            Self::Word => "Word",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Lyrics: Original",
            Self::Coding => "Lyrics: Coding",
            Self::Word => "Lyrics: Word by word",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Coding => "coding",
            Self::Word => "word",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "coding" => Self::Coding,
            "word" => Self::Word,
            _ => Self::Original,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodeLang {
    #[default]
    Rust,
    Python,
    JavaScript,
}

impl CodeLang {
    pub fn next(self) -> Self {
        match self {
            Self::Rust => Self::Python,
            Self::Python => Self::JavaScript,
            Self::JavaScript => Self::Rust,
        }
    }

    pub fn pill(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::JavaScript => "JS",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Rust => "rs",
            Self::Python => "py",
            Self::JavaScript => "js",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Code language: Rust",
            Self::Python => "Code language: Python",
            Self::JavaScript => "Code language: JavaScript",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "js",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "python" | "py" => Self::Python,
            "js" | "javascript" => Self::JavaScript,
            _ => Self::Rust,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SavedState {
    pub volume: i32,
    pub motion: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    pub art_mode: ArtMode,
    pub lyric_mode: LyricMode,
    pub code_lang: CodeLang,
    pub search_history: Vec<String>,
    pub lyric_offsets: HashMap<String, i64>,
    pub queue: Vec<Track>,
    pub queue_current: Option<usize>,
}

impl Default for SavedState {
    fn default() -> Self {
        Self {
            volume: 80,
            motion: true,
            shuffle: false,
            repeat: Repeat::Off,
            autoplay: true,
            art_mode: ArtMode::Hd,
            lyric_mode: LyricMode::Original,
            code_lang: CodeLang::Rust,
            search_history: Vec::new(),
            lyric_offsets: HashMap::new(),
            queue: Vec::new(),
            queue_current: None,
        }
    }
}

impl SavedState {
    pub fn record_search(&mut self, query: &str) {
        let q = query.trim();
        if q.is_empty() {
            return;
        }
        self.search_history
            .retain(|old| !old.eq_ignore_ascii_case(q));
        self.search_history.insert(0, q.to_owned());
        self.search_history.truncate(MAX_HISTORY);
    }

    pub fn set_offset(&mut self, video_id: &str, ms: i64) {
        let clamped = ms.clamp(-30_000, 30_000);
        if clamped == 0 {
            self.lyric_offsets.remove(video_id);
        } else {
            if self.lyric_offsets.len() >= MAX_OFFSETS && !self.lyric_offsets.contains_key(video_id)
            {
                if let Some(first) = self.lyric_offsets.keys().next().cloned() {
                    self.lyric_offsets.remove(&first);
                }
            }
            self.lyric_offsets.insert(video_id.to_owned(), clamped);
        }
    }

    pub fn offset(&self, video_id: &str) -> i64 {
        self.lyric_offsets.get(video_id).copied().unwrap_or(0)
    }

    pub fn clear_session(&mut self) {
        self.queue.clear();
        self.queue_current = None;
        self.search_history.clear();
    }
}

fn state_path() -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .config_dir()
            .join("reloc")
            .join("state.json"),
    )
}

pub fn load() -> SavedState {
    let Some(path) = state_path() else {
        return SavedState::default();
    };
    load_from(&path)
}

pub fn save(state: &SavedState) {
    if let Some(path) = state_path() {
        let _ = save_to(&path, state);
    }
}

fn load_from(path: &Path) -> SavedState {
    let Ok(bytes) = fs::read(path) else {
        return SavedState::default();
    };
    if bytes.len() > STATE_LIMIT {
        return SavedState::default();
    }
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return SavedState::default();
    };
    let mut s = SavedState::default();
    if let Some(vol) = v["volume"].as_i64() {
        s.volume = (vol as i32).clamp(0, 100);
    }
    if let Some(m) = v["motion"].as_bool() {
        s.motion = m;
    }
    if let Some(sh) = v["shuffle"].as_bool() {
        s.shuffle = sh;
    }
    if let Some(r) = v["repeat"].as_str() {
        s.repeat = Repeat::from_str(r);
    }
    let schema = v["schema"].as_u64().unwrap_or(1);
    if let Some(ap) = v["autoplay"].as_bool() {
        // Re-enable smart Radio Up Next once when migrating from pre-v3 schema.
        s.autoplay = if schema < 3 { true } else { ap };
    }
    if let Some(am) = v["art_mode"].as_str() {
        let parsed = ArtMode::from_str(am);
        // Upgrade older v1 default ("ascii") once to the sharper HD Mono default.
        s.art_mode = if schema < 2 && parsed == ArtMode::Ascii {
            ArtMode::Hd
        } else {
            parsed
        };
    }
    if let Some(lm) = v["lyric_mode"].as_str() {
        s.lyric_mode = LyricMode::from_str(lm);
    }
    if let Some(cl) = v["code_lang"].as_str() {
        s.code_lang = CodeLang::from_str(cl);
    }
    if let Some(arr) = v["search_history"].as_array() {
        for item in arr.iter().take(MAX_HISTORY) {
            if let Some(q) = item.as_str().map(str::trim).filter(|q| !q.is_empty()) {
                s.search_history.push(q.to_owned());
            }
        }
    }
    if let Some(obj) = v["lyric_offsets"].as_object() {
        for (k, val) in obj.iter().take(MAX_OFFSETS) {
            if k.len() == 11 {
                if let Some(ms) = val.as_i64() {
                    s.lyric_offsets.insert(k.clone(), ms.clamp(-30_000, 30_000));
                }
            }
        }
    }
    if let Some(arr) = v["queue"].as_array() {
        for item in arr.iter().take(MAX_QUEUE) {
            let Some(video_id) = item["video_id"].as_str().filter(|id| id.len() == 11) else {
                continue;
            };
            let Some(title) = item["title"].as_str().filter(|t| !t.is_empty()) else {
                continue;
            };
            let title = crate::music::decode_entities(title);
            let artist = crate::music::decode_entities(item["artist"].as_str().unwrap_or_default());
            let album = item["album"].as_str().map(crate::music::decode_entities);
            let cover = item["cover"].as_str().map(str::to_owned);
            let duration_secs = item["duration_secs"].as_u64().map(|n| n as u32);
            s.queue.push(Track {
                video_id: video_id.to_owned(),
                title,
                artist,
                album,
                cover,
                duration_secs,
            });
        }
    }
    if let Some(cur) = v["queue_current"].as_u64() {
        let idx = cur as usize;
        if idx < s.queue.len() {
            if schema < 3 && s.queue.len() > 1 {
                // Drop legacy auto-dumped library/search queues once; keep last playing track.
                let active = s.queue.swap_remove(idx);
                s.queue.clear();
                s.queue.push(active);
                s.queue_current = Some(0);
            } else {
                s.queue_current = Some(idx);
            }
        }
    }
    s
}

fn save_to(path: &Path, state: &SavedState) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(dir)?;
    let queue: Vec<Value> = state
        .queue
        .iter()
        .take(MAX_QUEUE)
        .map(|t| {
            json!({
                "video_id": t.video_id,
                "title": t.title,
                "artist": t.artist,
                "album": t.album,
                "cover": t.cover,
                "duration_secs": t.duration_secs,
            })
        })
        .collect();
    let payload = json!({
        "schema": 3,
        "volume": state.volume.clamp(0, 100),
        "motion": state.motion,
        "shuffle": state.shuffle,
        "repeat": state.repeat.as_str(),
        "autoplay": state.autoplay,
        "art_mode": state.art_mode.as_str(),
        "lyric_mode": state.lyric_mode.as_str(),
        "code_lang": state.code_lang.as_str(),
        "search_history": state.search_history,
        "lyric_offsets": state.lyric_offsets,
        "queue": queue,
        "queue_current": state.queue_current,
    });
    let bytes = serde_json::to_vec_pretty(&payload)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
    }
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_preferences_offsets_history_and_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = SavedState::default();
        s.volume = 65;
        s.shuffle = true;
        s.repeat = Repeat::One;
        s.autoplay = false;
        s.art_mode = ArtMode::Braille;
        s.lyric_mode = LyricMode::Coding;
        s.code_lang = CodeLang::Python;
        s.record_search("Tulus");
        s.record_search("Hindia");
        s.record_search("tulus");
        s.set_offset("abcdefghijk", -750);
        s.queue.push(Track {
            video_id: "abcdefghijk".into(),
            title: "Nocturne".into(),
            artist: "Mono".into(),
            album: Some("Darkroom".into()),
            cover: None,
            duration_secs: Some(210),
        });
        s.queue_current = Some(0);
        save_to(&path, &s).unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.volume, 65);
        assert!(loaded.shuffle);
        assert_eq!(loaded.repeat, Repeat::One);
        assert!(!loaded.autoplay);
        assert_eq!(loaded.art_mode, ArtMode::Braille);
        assert_eq!(loaded.lyric_mode, LyricMode::Coding);
        assert_eq!(loaded.code_lang, CodeLang::Python);
        assert_eq!(loaded.search_history, ["tulus", "Hindia"]);
        assert_eq!(loaded.offset("abcdefghijk"), -750);
        assert_eq!(loaded.queue.len(), 1);
        assert_eq!(loaded.queue_current, Some(0));
    }
}
