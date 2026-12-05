//! Real line-timed (not word-timed) and plain lyrics from LRCLIB.
//! Call `lookup` off the UI thread, only after verified sign-in, using a client
//! without account headers/cookies. Never invent timestamps for plain lyrics.

use crate::music::Track;
use reqwest::blocking::Client;
use reqwest::header::{RETRY_AFTER, USER_AGENT};
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyrics {
    Synced(Vec<Cue>),
    Plain(Vec<String>),
    Instrumental,
    Missing,
}

/// Returns no line before the first timestamp. No cursor state to reset on seek.
pub fn active(cues: &[Cue], pos_ms: u64) -> Option<usize> {
    cues.partition_point(|cue| cue.ms <= pos_ms).checked_sub(1)
}

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_SHEET: usize = 128 * 1024;
const MAX_LINES: usize = 2048;
const MAX_LINE: usize = 2048;
const MAX_FIELD: usize = 512;
const MAX_RESULTS: usize = 40;
const INVALID: &str = "Invalid response from lyrics service.";
const LARGE: &str = "Lyrics data is too large.";
const BUSY: &str = "Lyrics service is busy. Try again later.";
const OFFLINE: &str = "Unable to reach lyrics service.";
static RETRY_AT: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fetch_search(client: &Client, params: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    if now() < RETRY_AT.load(Ordering::Relaxed) {
        return Err(BUSY.into());
    }
    let response = client
        .get("https://lrclib.net/api/search")
        .header(
            USER_AGENT,
            concat!(
                "Reloc/",
                env!("CARGO_PKG_VERSION"),
                " (https://github.com/zhilana/reloc)"
            ),
        )
        .timeout(Duration::from_secs(10))
        .query(params)
        .send()
        .map_err(|_| OFFLINE)?;
    match response.status().as_u16() {
        200 => (),
        404 => return Ok(Vec::new()),
        429 | 503 => {
            let delay = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(30);
            RETRY_AT.fetch_max(
                now().saturating_add(delay).saturating_add(1),
                Ordering::Relaxed,
            );
            return Err(BUSY.into());
        }
        _ => return Err(OFFLINE.into()),
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_RESPONSE as u64)
    {
        return Err(LARGE.into());
    }
    let mut bytes = Vec::new();
    response
        .take((MAX_RESPONSE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| OFFLINE)?;
    if bytes.len() > MAX_RESPONSE {
        return Err(LARGE.into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let arr = value.as_array().ok_or(INVALID)?;
    if arr.len() > MAX_RESULTS {
        return Err(LARGE.into());
    }
    Ok(arr.clone())
}

/// Bounded two-stage LRCLIB search: structured match first, then free-text `q`
/// fallback for label uploads, collaborations, or decorated YouTube titles.
pub fn lookup(client: &Client, track: &Track, duration: Option<u32>) -> Result<Lyrics, String> {
    let Some(key) = MatchKey::new(
        &track.title,
        &track.artist,
        track.album.as_deref(),
        duration.filter(|&n| n > 0).or(track.duration_secs),
    ) else {
        return Ok(Lyrics::Missing);
    };

    // Stage 1: structured search using cleaned track_name + primary artist.
    let mut params = vec![("track_name", key.core_title.as_str())];
    if let Some(artist) = key.search_artist() {
        params.push(("artist_name", artist));
    }
    let rows = fetch_search(client, &params)?;
    let first = choose(&key, &rows)?;
    if matches!(first, Lyrics::Synced(_)) {
        return Ok(first);
    }

    // Stage 2: free-text `q` fallback when Stage 1 missed or only found non-synced text.
    let fallback_q = key.fallback_query();
    if !fallback_q.is_empty() {
        if let Ok(more) = fetch_search(client, &[("q", fallback_q.as_str())]) {
            let second = choose(&key, &more)?;
            if matches!(second, Lyrics::Synced(_)) || matches!(first, Lyrics::Missing) {
                if !matches!(second, Lyrics::Missing) {
                    return Ok(second);
                }
            }
        }
    }
    if !matches!(first, Lyrics::Missing) {
        return Ok(first);
    }

    // Stage 3: YouTube Music native lyrics fallback (`next` -> `MPLYt_...` `browse`).
    if let Ok(Some(native)) = fetch_ytm_lyrics(client, &track.video_id) {
        return Ok(native);
    }
    Ok(Lyrics::Missing)
}

fn fetch_ytm_lyrics(client: &Client, video_id: &str) -> Result<Option<Lyrics>, String> {
    if video_id.len() != 11
        || !video_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Ok(None);
    }
    let ctx = serde_json::json!({
        "client": {
            "clientName": "WEB_REMIX",
            "clientVersion": chrono::Utc::now().format("1.%Y%m%d.01.00").to_string(),
            "hl": "en",
        }
    });
    let post = |endpoint: &str, mut body: Value| -> Option<Value> {
        body["context"] = ctx.clone();
        let res = client
            .post(format!(
                "https://music.youtube.com/youtubei/v1/{endpoint}?alt=json"
            ))
            .header(USER_AGENT, concat!("Reloc/", env!("CARGO_PKG_VERSION")))
            .header("Origin", "https://music.youtube.com")
            .timeout(Duration::from_secs(8))
            .json(&body)
            .send()
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        res.take((MAX_RESPONSE + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_RESPONSE {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    };

    let Some(next) = post("next", serde_json::json!({"videoId": video_id})) else {
        return Ok(None);
    };
    let Some(browse_id) = find_lyrics_browse_id(&next) else {
        return Ok(None);
    };
    let Some(browse) = post("browse", serde_json::json!({"browseId": browse_id})) else {
        return Ok(None);
    };
    parse_ytm_lyrics_browse(&browse)
}

fn find_lyrics_browse_id(next: &Value) -> Option<String> {
    let tabs = next
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs")?
        .as_array()?;
    for tab in tabs {
        let Some(id) = tab
            .pointer("/tabRenderer/endpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
        else {
            continue;
        };
        if id.starts_with("MPLYt_") {
            return Some(id.to_owned());
        }
    }
    None
}

fn parse_ytm_lyrics_browse(browse: &Value) -> Result<Option<Lyrics>, String> {
    // Prefer genuine timed lyrics if YouTube Music supplies `timedLyricsData`.
    let mut cues = Vec::new();
    collect_ytm_timed(browse, &mut cues)?;
    if cues.iter().any(|c| !c.text.is_empty()) {
        cues.sort_by_key(|c| c.ms);
        return Ok(Some(Lyrics::Synced(cues)));
    }
    // Otherwise fall back to YouTube Music's plain description shelf (never fake timing).
    if let Some(raw) = find_ytm_plain_text(browse) {
        if raw.len() > MAX_SHEET {
            return Err(LARGE.into());
        }
        let mut lines = Vec::new();
        for line in raw.lines() {
            if lines.len() == MAX_LINES {
                return Err(LARGE.into());
            }
            lines.push(clean_line(line)?);
        }
        if lines.iter().any(|s| !s.is_empty()) {
            return Ok(Some(Lyrics::Plain(lines)));
        }
    }
    Ok(None)
}

fn collect_ytm_timed(v: &Value, out: &mut Vec<Cue>) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if let Some(arr) = map.get("timedLyricsData").and_then(Value::as_array) {
                for entry in arr {
                    if out.len() >= MAX_LINES {
                        return Err(LARGE.into());
                    }
                    let text = entry["lyricLine"].as_str().unwrap_or_default();
                    let ms = entry
                        .pointer("/cueRange/startTimeMilliseconds")
                        .and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse::<u64>().ok()));
                    if let Some(ms) = ms {
                        out.push(Cue {
                            ms,
                            text: clean_line(text)?,
                        });
                    }
                }
            }
            for val in map.values() {
                collect_ytm_timed(val, out)?;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_ytm_timed(item, out)?;
            }
        }
        _ => (),
    }
    Ok(())
}

fn find_ytm_plain_text(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(shelf) = map.get("musicDescriptionShelfRenderer") {
                if let Some(runs) = shelf.pointer("/description/runs").and_then(Value::as_array) {
                    let text: String = runs.iter().filter_map(|r| r["text"].as_str()).collect();
                    if !text.trim().is_empty() {
                        return Some(text);
                    }
                }
            }
            for val in map.values() {
                if let Some(found) = find_ytm_plain_text(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_ytm_plain_text),
        _ => None,
    }
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
        )
}

fn normalized(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
        } else if !unsafe_char(c) {
            if space && !result.is_empty() {
                result.push(' ');
            }
            space = false;
            match c {
                '’' | '‘' => result.push('\''),
                '“' | '”' => result.push('"'),
                '‐' | '‑' | '–' | '—' | '−' => result.push('-'),
                _ => result.extend(c.to_lowercase()),
            }
        }
    }
    result
}

fn meta(s: &str) -> Option<String> {
    if s.len() > MAX_FIELD {
        return None;
    }
    let decoded = normalized(&crate::music::decode_entities(s));
    (!decoded.is_empty()).then_some(decoded)
}

fn is_noise_tag(label: &str) -> bool {
    let l = label.trim();
    if l.is_empty() {
        return true;
    }
    const EXACT: &[&str] = &[
        "official music video",
        "official video",
        "music video",
        "official audio",
        "official lyric video",
        "official lyrics video",
        "official lyrics",
        "official visualizer",
        "official visualiser",
        "official mv",
        "official m/v",
        "lyric video",
        "lyrics video",
        "lyrics",
        "lyric",
        "lirik",
        "lirik lagu",
        "video lirik",
        "audio",
        "full audio",
        "visualizer",
        "visualiser",
        "mv",
        "m/v",
        "hd",
        "4k",
        "hq",
        "explicit",
        "clean",
        "video",
        "official",
    ];
    if EXACT.iter().any(|tag| l.eq_ignore_ascii_case(tag)) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "official ",
        "prod.",
        "prod ",
        "dir.",
        "directed by",
        "color coded",
        "sub indo",
        "terjemahan",
        "lyric",
        "lirik",
        "mv ",
        "m/v ",
    ];
    PREFIXES.iter().any(|p| l.starts_with(p))
}

fn is_feat_tag(label: &str) -> bool {
    let l = label.trim();
    l.starts_with("feat.")
        || l.starts_with("feat ")
        || l.starts_with("ft.")
        || l.starts_with("ft ")
        || l.starts_with("with ")
}

fn strip_video_noise(mut title: &str) -> &str {
    // Strip trailing pipe/slash promo segments like `Song Title | Official Music Video`.
    for sep in [" | ", " // "] {
        if let Some((left, right)) = title.split_once(sep) {
            if !left.trim().is_empty()
                && (is_noise_tag(right)
                    || right.contains("official")
                    || right.contains("mv")
                    || right.contains("video")
                    || right.contains("lirik")
                    || right.contains("lyric"))
            {
                title = left.trim_end();
            }
        }
    }
    loop {
        title = title.trim_end();
        let open = match title.as_bytes().last() {
            Some(b')') => '(',
            Some(b']') => '[',
            Some(b'}') => '{',
            _ => return title,
        };
        let Some(i) = title.rfind(open) else {
            return title;
        };
        let label = title[i + 1..title.len() - 1].trim();
        if !is_noise_tag(label) {
            return title;
        }
        title = &title[..i];
    }
}

fn strip_feat_and_remaster(mut title: &str) -> String {
    // Remove `(feat. ...)`, `[ft. ...]`, `(Remastered 2011)`, etc. for flexible matching.
    loop {
        title = title.trim_end();
        let open = match title.as_bytes().last() {
            Some(b')') => '(',
            Some(b']') => '[',
            _ => break,
        };
        let Some(i) = title.rfind(open) else { break };
        let label = title[i + 1..title.len() - 1].trim();
        if is_feat_tag(label)
            || is_noise_tag(label)
            || label.contains("remaster")
            || label.contains("album version")
            || label.contains("single version")
            || label.contains("radio edit")
        {
            title = &title[..i];
        } else {
            break;
        }
    }
    for marker in [" feat. ", " feat ", " ft. ", " ft "] {
        if let Some((head, _)) = title.split_once(marker) {
            if !head.trim().is_empty() {
                title = head.trim_end();
            }
        }
    }
    if let Some((head, tail)) = title.rsplit_once(" - ") {
        if !head.trim().is_empty()
            && (tail.contains("remaster")
                || tail.contains("radio edit")
                || tail.contains("single version")
                || tail.contains("album version")
                || is_noise_tag(tail))
        {
            title = head.trim_end();
        }
    }
    title.trim().to_owned()
}

fn alnum_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn compact(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn split_artists(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let replaced = s
        .replace(" feat. ", "\x1f")
        .replace(" feat ", "\x1f")
        .replace(" ft. ", "\x1f")
        .replace(" ft ", "\x1f")
        .replace(" & ", "\x1f")
        .replace(" x ", "\x1f")
        .replace(" × ", "\x1f")
        .replace(", ", "\x1f")
        .replace(" / ", "\x1f");
    for part in replaced.split('\x1f') {
        let p = part.trim().trim_end_matches('-').trim();
        if !p.is_empty() {
            out.push(p.to_owned());
        }
    }
    if out.is_empty() && !s.trim().is_empty() {
        out.push(s.trim().to_owned());
    }
    out
}

fn clean_channel(channel: &str) -> (String, bool) {
    let c = channel.strip_suffix(" - topic").unwrap_or(channel).trim();
    let vevo = c.ends_with("vevo") && c.len() > 4;
    let mut c = if vevo {
        c.strip_suffix("vevo").unwrap_or(c).trim()
    } else {
        c
    };
    for suffix in [" official", " music", " tv", " channel"] {
        if let Some(stripped) = c.strip_suffix(suffix) {
            if stripped.trim().len() >= 2 {
                c = stripped.trim();
            }
        }
    }
    (c.to_owned(), vevo)
}

fn has_variant_word(s: &str, word: &str) -> bool {
    alnum_tokens(s).iter().any(|t| t == word)
}

struct MatchKey {
    title: String,
    core_title: String,
    alt_title: Option<String>,
    artists: Vec<String>,
    vevo: bool,
    album: Option<String>,
    duration: Option<u32>,
}

impl MatchKey {
    fn new(title: &str, artist: &str, album: Option<&str>, duration: Option<u32>) -> Option<Self> {
        let raw_title = meta(title)?;
        let raw_channel = meta(artist).unwrap_or_default();
        let (channel, vevo) = clean_channel(&raw_channel);

        let cleaned = strip_video_noise(&raw_title);
        if cleaned.is_empty() {
            return None;
        }

        let mut primary_title = cleaned.to_owned();
        let mut alt_title = None;
        let mut artists = Vec::new();

        // Split `Artist - Song Title` (common on both artist channels and label uploads like 88rising / Sony Music).
        if let Some((credit, song)) = cleaned.split_once(" - ") {
            let credit = credit.trim();
            let song = song.trim();
            if !credit.is_empty() && !song.is_empty() {
                let channel_matches_credit = !channel.is_empty()
                    && (credit == channel
                        || compact(credit) == compact(&channel)
                        || split_artists(credit)
                            .iter()
                            .any(|a| compact(a) == compact(&channel)));
                let looks_like_suffix = song.contains("remaster")
                    || song.contains("radio edit")
                    || song.contains("version")
                    || song.contains("live")
                    || song.contains("acoustic")
                    || song.contains("remix")
                    || song.starts_with("part ")
                    || song.starts_with("pt.");
                if channel_matches_credit || !looks_like_suffix {
                    alt_title = Some(cleaned.to_owned());
                    primary_title = song.to_owned();
                    artists.extend(split_artists(credit));
                }
            }
        }

        if !channel.is_empty() {
            for a in split_artists(&channel) {
                if !artists.iter().any(|existing| existing == &a) {
                    artists.push(a);
                }
            }
        }

        if primary_title.is_empty() {
            return None;
        }
        let core_title = strip_feat_and_remaster(&primary_title);
        let core_title = if core_title.is_empty() {
            primary_title.clone()
        } else {
            core_title
        };
        let album = album.filter(|s| !s.trim().is_empty()).and_then(meta);

        Some(Self {
            title: primary_title,
            core_title,
            alt_title,
            artists,
            vevo,
            album,
            duration: duration.filter(|&d| d > 0),
        })
    }

    fn search_artist(&self) -> Option<&str> {
        let first = self.artists.first()?;
        if self.vevo && !first.contains(' ') {
            None
        } else {
            Some(first.as_str())
        }
    }

    fn fallback_query(&self) -> String {
        match self.artists.first() {
            Some(a) if !self.vevo || a.contains(' ') => format!("{} {a}", self.core_title),
            _ => self.core_title.clone(),
        }
    }

    fn title_score(&self, row_title: &str) -> Option<i32> {
        let row_clean = strip_video_noise(row_title);
        let row_core = strip_feat_and_remaster(row_clean);
        let rc = compact(row_clean);
        let rcc = compact(&row_core);
        if rc.is_empty() {
            return None;
        }

        if row_clean == self.title || row_clean == self.core_title {
            return Some(100);
        }
        if row_core == self.core_title
            || rc == compact(&self.title)
            || rcc == compact(&self.core_title)
        {
            return Some(90);
        }
        if let Some(alt) = &self.alt_title {
            if row_clean == alt || rc == compact(alt) {
                return Some(85);
            }
        }

        // Handle LRCLIB entries where trackName itself includes `"Artist - Title"`.
        if let Some((_, right)) = row_clean.split_once(" - ") {
            let right_core = strip_feat_and_remaster(right);
            if compact(&right_core) == compact(&self.core_title) {
                return Some(82);
            }
        }

        // Token-based similarity (for minor punctuation/subtitle differences).
        let want: HashSet<String> = alnum_tokens(&self.core_title).into_iter().collect();
        let got: HashSet<String> = alnum_tokens(&row_core).into_iter().collect();
        if want.is_empty() || got.is_empty() {
            return None;
        }
        let overlap = want.intersection(&got).count();
        let denom = want.len().max(got.len());
        if overlap == want.len() && got.len() <= want.len() + 3 {
            Some(70)
        } else if denom >= 2 && overlap * 4 >= denom * 3 {
            Some(55)
        } else {
            None
        }
    }

    fn artist_score(&self, row_artist: &str) -> Option<i32> {
        if self.artists.is_empty() {
            return Some(20);
        }
        let row_parts = split_artists(row_artist);
        let row_compact = compact(row_artist);
        if row_compact.is_empty() {
            return None;
        }
        let mut best = None;
        for (idx, want) in self.artists.iter().enumerate() {
            let want_c = compact(want);
            if want_c.is_empty() {
                continue;
            }
            let primary_bonus = if idx == 0 { 10 } else { 0 };
            if row_artist == want || row_compact == want_c {
                best = best.max(Some(80 + primary_bonus));
            } else if row_parts
                .iter()
                .any(|rp| rp == want || compact(rp) == want_c)
            {
                best = best.max(Some(70 + primary_bonus));
            } else if (want_c.len() >= 3 && row_compact.contains(&want_c))
                || (row_compact.len() >= 3 && want_c.contains(&row_compact))
            {
                best = best.max(Some(50 + primary_bonus));
            }
        }
        best
    }

    fn score(&self, row: &Value) -> Option<(i32, i32)> {
        let row_title = meta(row["trackName"].as_str()?)?;
        let row_artist = meta(row["artistName"].as_str()?)?;

        let mut score = self.title_score(&row_title)?;
        score += self.artist_score(&row_artist)?;

        // Penalize unwanted recording variants (karaoke, nightcore, live, remix, sped up) unless requested.
        for bad in ["karaoke", "nightcore", "8d"] {
            if has_variant_word(&row_title, bad) && !has_variant_word(&self.title, bad) {
                return None;
            }
        }
        for variant in [
            "live",
            "remix",
            "acoustic",
            "instrumental",
            "slowed",
            "sped",
        ] {
            let want_v = has_variant_word(&self.title, variant);
            let got_v = has_variant_word(&row_title, variant);
            if want_v != got_v {
                score -= 30;
            }
        }

        // Duration match (soft tolerance for music videos with intros/outros).
        let dur_penalty = match self.duration {
            None => 0,
            Some(d) => match row["duration"].as_f64() {
                Some(secs) if secs > 0.0 => {
                    let delta = (secs - f64::from(d)).abs();
                    if delta <= 2.5 {
                        score += 60;
                        -(delta * 10.0) as i32
                    } else if delta <= 6.0 {
                        score += 45;
                        -(delta * 10.0) as i32
                    } else if delta <= 15.0 {
                        score += 25;
                        -(delta * 10.0) as i32
                    } else if delta <= 35.0 {
                        score += 5;
                        -(delta * 10.0) as i32
                    } else {
                        return None;
                    }
                }
                _ => -10,
            },
        };

        // Soft album bonus (never rejects compilations/singles/deluxe editions).
        if let (Some(want_album), Some(got_album)) =
            (&self.album, row["albumName"].as_str().and_then(meta))
        {
            if got_album == *want_album || compact(&got_album) == compact(want_album) {
                score += 20;
            }
        }

        Some((score, dur_penalty))
    }
}

fn extract_lyrics(row: &Value) -> Result<Option<(i32, Lyrics)>, String> {
    if let Some(lrc) = row["syncedLyrics"].as_str() {
        if let Some(cues) = parse_lrc(lrc)? {
            return Ok(Some((40, Lyrics::Synced(cues))));
        }
    }
    if let Some(plain) = row["plainLyrics"].as_str() {
        if plain.len() > MAX_SHEET {
            return Err(LARGE.into());
        }
        let mut lines = Vec::new();
        for line in plain.lines() {
            if lines.len() == MAX_LINES {
                return Err(LARGE.into());
            }
            lines.push(clean_line(line)?);
        }
        if lines.iter().any(|s| !s.is_empty()) {
            return Ok(Some((18, Lyrics::Plain(lines))));
        }
    }
    if row["instrumental"].as_bool() == Some(true) {
        return Ok(Some((10, Lyrics::Instrumental)));
    }
    Ok(None)
}

fn choose(key: &MatchKey, rows: &[Value]) -> Result<Lyrics, String> {
    if rows.len() > MAX_RESULTS {
        return Err(LARGE.into());
    }
    let mut best: Option<((i32, i32, i32), Lyrics)> = None;
    for row in rows {
        let Some((base_score, dur_tie)) = key.score(row) else {
            continue;
        };
        let Some((kind_bonus, sheet)) = extract_lyrics(row)? else {
            continue;
        };
        let rank = (base_score + kind_bonus, dur_tie, kind_bonus);
        if best.as_ref().is_none_or(|(b, _)| rank > *b) {
            best = Some((rank, sheet));
        }
    }
    Ok(best.map_or(Lyrics::Missing, |(_, sheet)| sheet))
}

fn clean_line(line: &str) -> Result<String, String> {
    if line.len() > MAX_LINE {
        return Err(LARGE.into());
    }
    let expanded = if line.contains('&') {
        crate::music::decode_entities(line)
    } else {
        line.to_owned()
    };
    Ok(expanded
        .trim()
        .chars()
        .filter_map(|c| {
            if c == '\t' || matches!(c, '\u{00a0}' | '\u{2007}' | '\u{202f}') {
                Some(' ')
            } else if unsafe_char(c) {
                None
            } else {
                match c {
                    '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{02bc}' | '\u{2032}'
                    | '\u{ff07}' => Some('\''),
                    '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' | '\u{ff02}' => {
                        Some('"')
                    }
                    _ => Some(c),
                }
            }
        })
        .collect())
}

// m:ss, m:ss.d, m:ss.dd, m:ss.ddd (no fractions of a millisecond).
fn timestamp(tag: &str) -> Option<u64> {
    let (minutes, second) = tag.split_once(':')?;
    let (seconds, frac) = match second.split_once('.') {
        Some((s, f)) if (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            (s, f.parse::<u64>().ok()? * 10u64.pow(3 - f.len() as u32))
        }
        Some(_) => return None,
        None => (second, 0),
    };
    if !minutes.bytes().all(|b| b.is_ascii_digit())
        || seconds.len() != 2
        || !seconds.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    minutes
        .parse::<u64>()
        .ok()?
        .checked_mul(60_000)?
        .checked_add(seconds * 1000 + frac)
}

fn parse_lrc(lrc: &str) -> Result<Option<Vec<Cue>>, String> {
    if lrc.len() > MAX_SHEET {
        return Err(LARGE.into());
    }
    let mut cues = Vec::new();
    let mut offset = 0i64;
    let mut expanded = 0usize;
    for line in lrc.lines() {
        let mut text = line.trim_start_matches('\u{feff}').trim();
        if let Some((name, value)) = text
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.split_once(':'))
        {
            if name.eq_ignore_ascii_case("offset") {
                if let Ok(n) = value.trim().parse() {
                    offset = n;
                }
                continue;
            }
        }
        let start = cues.len();
        while let Some((tag, rest)) = text.strip_prefix('[').and_then(|s| s.split_once(']')) {
            let Some(ms) = timestamp(tag) else { break };
            if cues.len() == MAX_LINES {
                return Err(LARGE.into());
            }
            cues.push(Cue {
                ms,
                text: String::new(),
            });
            text = rest.trim_start();
        }
        if cues.len() > start {
            let cleaned = clean_line(text)?;
            expanded += cleaned.len() * (cues.len() - start);
            if expanded > MAX_SHEET {
                return Err(LARGE.into());
            }
            let (last, earlier) = cues[start..].split_last_mut().unwrap();
            for cue in earlier {
                cue.text = cleaned.clone();
            }
            last.text = cleaned;
        }
    }
    if !cues.iter().any(|cue| !cue.text.is_empty()) {
        return Ok(None);
    }
    // A positive LRC offset advances every line, including those before the tag.
    cues.sort_by_key(|cue| cue.ms);
    if offset != 0 {
        for cue in &mut cues {
            cue.ms = if offset > 0 {
                cue.ms.saturating_sub(offset as u64)
            } else {
                cue.ms.saturating_add(offset.unsigned_abs())
            };
        }
    }
    Ok(Some(cues))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(title: &str, artist: &str, album: &str, duration: u32) -> Value {
        json!({
            "trackName": title,
            "artistName": artist,
            "albumName": album,
            "duration": duration,
            "plainLyrics": "Birú\n\n月\u{1b}\u{202e}"
        })
    }

    #[test]
    fn seek_uses_line_times_not_an_incrementing_cursor() {
        let cues = parse_lrc(
            "\u{feff}[ar:Orbit Kite]\n[00:09.003][00:02.5] a🌙\n[00:04.25] b\n[00:07]\n[offset:+100]",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            cues.iter()
                .map(|cue| (cue.ms, cue.text.as_str()))
                .collect::<Vec<_>>(),
            [(2400, "a🌙"), (4150, "b"), (6900, ""), (8903, "a🌙")]
        );
        assert_eq!(active(&cues, 2399), None);
        assert_eq!(active(&cues, 8903), Some(3));
        assert_eq!(active(&cues, 7000), Some(2));
        assert_eq!(active(&cues, 2400), Some(0));
        assert_eq!(
            parse_lrc("[offset:-100]\n[00:00.01]a").unwrap().unwrap()[0].ms,
            110
        );
    }

    #[test]
    fn duplicate_releases_pick_synced_lyrics_instead_of_returning_missing() {
        let key = MatchKey::new(
            "Hati-Hati di Jalan",
            "Tulus",
            Some("Manusia (Deluxe)"),
            Some(242),
        )
        .unwrap();
        let plain = record("Hati-Hati di Jalan", "Tulus", "Tulus", 242);
        let mut synced_a = record("Hati-Hati di Jalan", "Tulus", "Manusia", 242);
        synced_a["syncedLyrics"] = json!("[00:12.00]Perjalanan membawamu");
        let mut synced_b = record("Hati-Hati di Jalan", "Tulus", "", 242);
        synced_b["syncedLyrics"] = json!("[00:12.00]Perjalanan membawamu");
        let result = choose(&key, &[plain, synced_a, synced_b]).unwrap();
        assert_eq!(
            result,
            Lyrics::Synced(vec![Cue {
                ms: 12000,
                text: "Perjalanan membawamu".into()
            }])
        );
    }

    #[test]
    fn label_channel_and_vevo_and_collaborations_match_real_tracks() {
        // Label upload on 88rising (common in YouTube Data API v3)
        let key = MatchKey::new(
            "Joji - Glimpse of Us (Official Video)",
            "88rising",
            None,
            Some(234),
        )
        .unwrap();
        let mut right = record("Glimpse of Us", "Joji", "SMITHEREENS", 233);
        right["syncedLyrics"] = json!("[00:05.00]She'd take the world off my shoulders");
        let wrong = record("Glimpse of Us", "Totally Different Artist", "Cover", 234);
        assert_eq!(
            choose(&key, &[wrong, right]).unwrap(),
            Lyrics::Synced(vec![Cue {
                ms: 5000,
                text: "She'd take the world off my shoulders".into()
            }])
        );

        // VEVO channel with fused artist name
        let vevo = MatchKey::new(
            "Orbit Kite – Blue Clock (Official Music Video)",
            "OrbitKiteVEVO",
            Some("Rope"),
            Some(55),
        )
        .unwrap();
        let mut live = record("Blue Clock (Live)", "Orbit Kite", "Rope", 55);
        live["syncedLyrics"] = json!("[00:01.00]live");
        let mut studio = record("Blue Clock", "Orbit Kite", "Rope", 56);
        studio["syncedLyrics"] = json!("[00:01.50]α");
        assert_eq!(
            choose(&vevo, &[live, studio]).unwrap(),
            Lyrics::Synced(vec![Cue {
                ms: 1500,
                text: "α".into()
            }])
        );

        // Multi-artist collaboration order difference
        let collab =
            MatchKey::new("Die With A Smile", "Lady Gaga, Bruno Mars", None, Some(251)).unwrap();
        let mut duet = record("Die With A Smile", "Bruno Mars & Lady Gaga", "Single", 251);
        duet["syncedLyrics"] = json!("[00:09.00]Ooh");
        assert_eq!(
            choose(&collab, &[duet]).unwrap(),
            Lyrics::Synced(vec![Cue {
                ms: 9000,
                text: "Ooh".into()
            }])
        );
    }

    #[test]
    fn unusable_timing_falls_back_to_plain_not_invented_times() {
        let key = MatchKey::new("Blue Clock", "Orbit Kite", None, None).unwrap();
        let mut row = record("Blue Clock", "Orbit Kite", "Rope", 55);
        row["syncedLyrics"] = json!("[00:60]x\n[ar:test]\n[00:01]  ");
        assert_eq!(
            choose(&key, std::slice::from_ref(&row)).unwrap(),
            Lyrics::Plain(vec!["Birú".into(), "".into(), "月".into()])
        );
        row["plainLyrics"] = Value::Null;
        assert_eq!(choose(&key, &[row]).unwrap(), Lyrics::Missing);
    }

    #[test]
    fn repeated_tags_cannot_expand_sheet_without_bound() {
        let lrc = "[00:01]".repeat(100) + &"a".repeat(2000);
        assert_eq!(parse_lrc(&lrc).unwrap_err(), LARGE);
    }

    #[test]
    #[ignore = "requires live lrclib.net network access"]
    fn live_lrclib_resolves_real_youtube_and_ytm_tracks() {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let cases = [
            ("Hati-Hati di Jalan", "Tulus", Some("Manusia"), Some(242)),
            (
                "Hindia - Evaluasi (Official Music Video)",
                "Sun Eater",
                None,
                None,
            ),
            ("Joji - Glimpse of Us", "88rising", None, Some(234)),
            (
                "Blinding Lights",
                "The Weeknd - Topic",
                Some("After Hours (Deluxe)"),
                Some(200),
            ),
            ("Die With A Smile", "Lady Gaga, Bruno Mars", None, Some(251)),
            (
                "Bernadya - Satu Bulan (Official Lyric Video)",
                "Bernadya",
                None,
                None,
            ),
        ];
        for (title, artist, album, dur) in cases {
            let track = Track {
                video_id: "abcdefghijk".into(),
                title: title.into(),
                artist: artist.into(),
                album: album.map(str::to_owned),
                cover: None,
                duration_secs: dur,
            };
            let res = lookup(&client, &track, dur).unwrap();
            match &res {
                Lyrics::Synced(cues) => assert!(!cues.is_empty(), "{title} had empty synced cues"),
                other => panic!("expected Synced lyrics for {title} ({artist}), got {other:?}"),
            }
        }
    }
}
