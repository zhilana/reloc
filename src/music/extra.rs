//! Playlists, Like/Unlike rating, and YouTube Music Radio (Up Next) autoplay.
//! Every method remains strictly gated behind an active verified session.

use super::*;
use std::collections::HashMap;

impl Music {
    pub fn playlists(&mut self) -> Result<Vec<Playlist>> {
        let session = self.session.as_ref().ok_or(LOCKED)?;
        if session.is_web() {
            return self.web_playlists();
        }
        if session.is_data_api() {
            return self.data_playlists();
        }
        match self.web_playlists() {
            Ok(list) => Ok(list),
            Err(MusicError::Http {
                status: 400,
                issue: HttpIssue::InvalidArgument,
                ..
            }) => {
                self.session.as_mut().ok_or(LOCKED)?.set_data_api();
                self.data_playlists()
            }
            Err(e) => Err(e),
        }
    }

    pub fn playlist_tracks(&mut self, playlist: &Playlist) -> Result<Vec<Track>> {
        let session = self.session.as_ref().ok_or(LOCKED)?;
        if playlist.id.trim().is_empty() {
            return Ok(Vec::new());
        }
        if session.is_web() {
            let browse_id = if playlist.id.starts_with("VL") || playlist.id.starts_with("FE") {
                playlist.id.clone()
            } else {
                format!("VL{}", playlist.id)
            };
            return self.web_playlist_tracks(&browse_id);
        }
        if session.is_data_api() || !playlist.id.starts_with("VL") {
            let clean = playlist.id.strip_prefix("VL").unwrap_or(&playlist.id);
            return self.data_playlist_tracks(clean);
        }
        match self.web_playlist_tracks(&playlist.id) {
            Ok(tracks) => Ok(tracks),
            Err(MusicError::Http {
                status: 400,
                issue: HttpIssue::InvalidArgument,
                ..
            }) => {
                self.session.as_mut().ok_or(LOCKED)?.set_data_api();
                let clean = playlist.id.strip_prefix("VL").unwrap_or(&playlist.id);
                self.data_playlist_tracks(clean)
            }
            Err(e) => Err(e),
        }
    }

    /// Fetch YouTube Music Radio ("Up Next") candidates seeded by `video_id`.
    /// Uses `RDAMVM<id>` (audio-first mix) and merges `RD<id>` fallback for non-ATV uploads.
    pub fn up_next(&mut self, video_id: &str) -> Result<Vec<Track>> {
        let session = self.session.as_ref().ok_or(LOCKED)?;
        let is_web = session.is_web();
        let data_api = session.is_data_api();
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Ok(Vec::new());
        }
        let body = json!({
            "videoId": video_id,
            "playlistId": format!("RDAMVM{video_id}"),
            "isAudioOnly": true,
            "enablePersistentPlaylistPanel": true,
        });
        let page = if is_web {
            self.catalog("next", body.clone(), None)?
        } else if !data_api {
            match self.authorized(|wire, s| wire.ytm("next", body.clone(), s.ytm_auth(), None)) {
                Ok(v) => v,
                Err(MusicError::Http {
                    status: 400,
                    issue: HttpIssue::InvalidArgument,
                    ..
                }) => {
                    self.session.as_mut().ok_or(LOCKED)?.set_data_api();
                    self.authorized(|wire, _| wire.ytm("next", body.clone(), YtmAuth::None, None))?
                }
                Err(e) => return Err(e),
            }
        } else {
            self.authorized(|wire, _| wire.ytm("next", body.clone(), YtmAuth::None, None))?
        };
        let mut tracks = parse_up_next(&page, video_id);

        // Fallback to general YouTube Mix (`RD<id>`) when `RDAMVM` yields sparse results.
        if tracks.len() < 6 {
            let fallback_body = json!({
                "videoId": video_id,
                "playlistId": format!("RD{video_id}"),
                "params": "wAEB",
                "isAudioOnly": true,
                "enablePersistentPlaylistPanel": true,
            });
            let extra_res = if is_web {
                self.catalog("next", fallback_body.clone(), None)
            } else {
                self.authorized(|wire, _| {
                    wire.ytm("next", fallback_body.clone(), YtmAuth::None, None)
                })
            };
            if let Ok(extra_page) = extra_res {
                let mut seen: HashSet<String> = tracks.iter().map(|t| t.video_id.clone()).collect();
                seen.insert(video_id.to_owned());
                for t in parse_up_next(&extra_page, video_id) {
                    if seen.insert(t.video_id.clone()) {
                        tracks.push(t);
                    }
                }
            }
        }
        Ok(tracks)
    }

    pub fn like_state(&mut self, video_id: &str) -> Result<bool> {
        let is_web = self.session.as_ref().ok_or(LOCKED)?.is_web();
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Ok(false);
        }
        if is_web {
            let resp = self.catalog("next", json!({"videoId": video_id}), None)?;
            return Ok(find_like_status(&resp) == Some("LIKE"));
        }
        let resp = self.authorized(|wire, s| {
            let access = s.oauth_access().ok_or(LOCKED)?;
            wire.data("videos/getRating", &[("id", video_id)], access)
        })?;
        Ok(resp["items"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|item| item["rating"].as_str())
            == Some("like"))
    }

    pub fn set_like(&mut self, video_id: &str, liked: bool) -> Result<()> {
        let is_web = self.session.as_ref().ok_or(LOCKED)?.is_web();
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Err(MusicError::Other("Invalid YouTube video ID."));
        }
        if is_web {
            let endpoint = if liked {
                "like/like"
            } else {
                "like/removelike"
            };
            let _ = self.catalog(endpoint, json!({"target": {"videoId": video_id}}), None)?;
            return Ok(());
        }
        let rating = if liked { "like" } else { "none" };
        self.authorized(|wire, s| {
            let access = s.oauth_access().ok_or(LOCKED)?;
            wire.data_post(
                "videos/rate",
                &[("id", video_id), ("rating", rating)],
                access,
            )
        })
    }

    fn data_playlists(&mut self) -> Result<Vec<Playlist>> {
        let mut out = Vec::new();
        let mut page = None::<String>;
        let mut seen = HashSet::new();
        for _ in 0..4 {
            let mut params = vec![
                ("part", "snippet,contentDetails"),
                ("mine", "true"),
                ("maxResults", "50"),
            ];
            if let Some(tok) = page.as_deref() {
                params.push(("pageToken", tok));
            }
            let data = self.authorized(|wire, s| {
                let access = s.oauth_access().ok_or(LOCKED)?;
                wire.data("playlists", &params, access)
            })?;
            if let Some(items) = data["items"].as_array() {
                for item in items {
                    if let Some(p) = parse_data_playlist(item) {
                        out.push(p);
                    }
                }
            }
            let Some(next) = data["nextPageToken"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if !seen.insert(next.to_owned()) {
                break;
            }
            page = Some(next.to_owned());
        }
        Ok(out)
    }

    fn data_playlist_tracks(&mut self, playlist_id: &str) -> Result<Vec<Track>> {
        let mut out = Vec::new();
        let mut page = None::<String>;
        let mut seen = HashSet::new();
        for _ in 0..5 {
            let mut params = vec![
                ("part", "snippet"),
                ("playlistId", playlist_id),
                ("maxResults", "50"),
            ];
            if let Some(tok) = page.as_deref() {
                params.push(("pageToken", tok));
            }
            let data = self.authorized(|wire, s| {
                let access = s.oauth_access().ok_or(LOCKED)?;
                wire.data("playlistItems", &params, access)
            })?;
            if let Some(items) = data["items"].as_array() {
                for item in items {
                    if let Some(t) = parse_data_playlist_item(item) {
                        out.push(t);
                    }
                }
            }
            let Some(next) = data["nextPageToken"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if !seen.insert(next.to_owned()) {
                break;
            }
            page = Some(next.to_owned());
        }
        Ok(out)
    }

    fn web_playlists(&mut self) -> Result<Vec<Playlist>> {
        let page = self.catalog(
            "browse",
            json!({"browseId": "FEmusic_liked_playlists"}),
            None,
        )?;
        let mut out = Vec::new();
        collect_web_playlists(&page, &mut out);
        let mut ids = HashSet::new();
        out.retain(|p| ids.insert(p.id.clone()));
        Ok(out)
    }

    fn web_playlist_tracks(&mut self, browse_id: &str) -> Result<Vec<Track>> {
        let page = self.catalog("browse", json!({"browseId": browse_id}), None)?;
        let mut tracks = Vec::new();
        let mut next = first_page(&page, &mut tracks)?;
        let mut seen = HashSet::new();
        while let Some(cursor) = next {
            if !seen.insert(cursor.token.clone()) {
                break;
            }
            let more = if cursor.legacy {
                self.catalog(
                    "browse",
                    json!({"browseId": browse_id}),
                    Some(&cursor.token),
                )?
            } else {
                self.catalog("browse", json!({"continuation": cursor.token}), None)?
            };
            next = continuation_page(&more, &mut tracks, None)?;
        }
        Ok(tracks)
    }
}

fn parse_data_playlist(item: &Value) -> Option<Playlist> {
    let id = item["id"].as_str()?.trim();
    let snippet = &item["snippet"];
    let title = display(snippet["title"].as_str()?);
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let count = item
        .pointer("/contentDetails/itemCount")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let cover = snippet["thumbnails"]
        .as_object()
        .and_then(|t| best_cover(t.values()));
    Some(Playlist {
        id: id.to_owned(),
        title,
        count,
        cover,
    })
}

fn parse_data_playlist_item(item: &Value) -> Option<Track> {
    let snippet = &item["snippet"];
    let id = snippet.pointer("/resourceId/videoId")?.as_str()?;
    let title = display(snippet["title"].as_str()?);
    if id.len() != 11
        || !id.bytes().all(id_char)
        || title.is_empty()
        || matches!(title.as_str(), "Deleted video" | "Private video")
    {
        return None;
    }
    let artist = snippet["videoOwnerChannelTitle"]
        .as_str()
        .or_else(|| snippet["channelTitle"].as_str())
        .map(display)
        .unwrap_or_default();
    let cover = snippet["thumbnails"]
        .as_object()
        .and_then(|t| best_cover(t.values()))
        .or_else(|| Some(video_thumbnail(id)));
    Some(Track {
        video_id: id.to_owned(),
        title,
        artist,
        album: None,
        cover,
        duration_secs: None,
    })
}

fn collect_web_playlists(v: &Value, out: &mut Vec<Playlist>) {
    match v {
        Value::Object(map) => {
            if let Some(card) = map.get("musicTwoRowItemRenderer") {
                if let Some(id) = browse_id(card).filter(|id| id.starts_with("VL")) {
                    let title = card
                        .pointer("/title/runs")
                        .and_then(Value::as_array)
                        .map(|r| run_text(r))
                        .unwrap_or_default();
                    if !title.is_empty() {
                        out.push(Playlist {
                            id: id.to_owned(),
                            title,
                            count: None,
                            cover: web_cover(card),
                        });
                    }
                }
            }
            if let Some(row) = map.get("musicResponsiveListItemRenderer") {
                if let Some(id) = browse_id(row).filter(|id| id.starts_with("VL")) {
                    let title = row
                        .pointer(
                            "/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs",
                        )
                        .and_then(Value::as_array)
                        .map(|r| run_text(r))
                        .unwrap_or_default();
                    if !title.is_empty() {
                        out.push(Playlist {
                            id: id.to_owned(),
                            title,
                            count: None,
                            cover: web_cover(row),
                        });
                    }
                }
            }
            for val in map.values() {
                collect_web_playlists(val, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_web_playlists(item, out);
            }
        }
        _ => (),
    }
}

fn find_like_status(v: &Value) -> Option<&str> {
    match v {
        Value::Object(map) => {
            if let Some(status) = map
                .get("likeButtonRenderer")
                .and_then(|lb| lb.get("likeStatus"))
                .and_then(Value::as_str)
            {
                return Some(status);
            }
            map.values().find_map(find_like_status)
        }
        Value::Array(arr) => arr.iter().find_map(find_like_status),
        _ => None,
    }
}

fn unwrap_panel_video(item: &Value) -> Option<&Value> {
    if let Some(row) = item.get("playlistPanelVideoRenderer") {
        return Some(row);
    }
    let wrap = item.get("playlistPanelVideoWrapperRenderer")?;
    let primary = wrap.pointer("/primaryRenderer/playlistPanelVideoRenderer");
    // Prefer an official album/square-art Audio Track Version counterpart if present.
    let atv = wrap
        .pointer("/counterpart")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter_map(|c| c.pointer("/counterpartRenderer/playlistPanelVideoRenderer"))
                .find(|r| {
                    r.pointer("/navigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
                        .and_then(Value::as_str)
                        == Some("MUSIC_VIDEO_TYPE_ATV")
                })
        });
    atv.or(primary)
}

fn is_album_run(run: &Value) -> bool {
    run.pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        .and_then(Value::as_str)
        == Some("MUSIC_PAGE_TYPE_ALBUM")
}

fn parse_up_next(page: &Value, seed_id: &str) -> Vec<Track> {
    let mut tracks = Vec::new();
    let Some(tabs) = page
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return tracks;
    };
    let Some(contents) = tabs
        .first()
        .and_then(|t| {
            t.pointer(
                "/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer/contents",
            )
        })
        .and_then(Value::as_array)
    else {
        return tracks;
    };
    let mut seen = HashSet::new();
    seen.insert(seed_id.to_owned());
    for item in contents {
        let Some(row) = unwrap_panel_video(item) else {
            continue;
        };
        let Some(id) = row["videoId"]
            .as_str()
            .filter(|id| id.len() == 11 && id.bytes().all(id_char))
        else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let title = row
            .pointer("/title/runs")
            .and_then(Value::as_array)
            .map(|r| run_text(r))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let artist = row
            .pointer("/shortBylineText/runs")
            .or_else(|| row.pointer("/longBylineText/runs"))
            .and_then(Value::as_array)
            .map(|runs| {
                let linked: Vec<String> = runs
                    .iter()
                    .filter(|r| is_artist(r))
                    .filter_map(|r| r["text"].as_str().map(display))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !linked.is_empty() {
                    linked.join(", ")
                } else {
                    runs.first()
                        .and_then(|r| r["text"].as_str())
                        .map(display)
                        .unwrap_or_default()
                }
            })
            .unwrap_or_default();
        let album = row
            .pointer("/longBylineText/runs")
            .and_then(Value::as_array)
            .and_then(|runs| {
                runs.iter()
                    .find(|r| is_album_run(r))
                    .and_then(|r| r["text"].as_str())
                    .map(display)
                    .filter(|s| !s.is_empty())
            });
        let duration_secs = row
            .pointer("/lengthText/runs/0/text")
            .and_then(Value::as_str)
            .and_then(clock_duration);
        let cover = row
            .pointer("/thumbnail/thumbnails")
            .and_then(Value::as_array)
            .and_then(|t| best_cover(t.iter()))
            .or_else(|| Some(video_thumbnail(id)));
        tracks.push(Track {
            video_id: id.to_owned(),
            title,
            artist,
            album,
            cover,
            duration_secs,
        });
    }
    tracks
}

/// Session signals used to re-rank YouTube Music Radio recommendations.
pub struct RadioContext<'a> {
    /// Video IDs to exclude (already played, queued, or dismissed).
    pub excluded_ids: &'a HashSet<String>,
    /// Normalized `(core_title, primary_artist)` keys to exclude alternate uploads / clones.
    pub excluded_keys: &'a HashSet<String>,
    /// User's saved Library video IDs (softly down-weighted for discovery freshness).
    pub saved_ids: &'a HashSet<String>,
    /// Artists recently quick-skipped (`< 20s`) or dismissed (`D`).
    pub skipped_artists: &'a HashMap<String, u8>,
    /// Artists liked or listened to past 70% in this session.
    pub affinity_artists: &'a HashMap<String, u8>,
    /// Deterministic jitter seed so repeat sessions feel fresh rather than robotic.
    pub rng_seed: u64,
    /// Maximum number of ranked recommendations to return.
    pub limit: usize,
}

fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut paren = 0u32;
    let mut bracket = 0u32;
    for ch in s.chars() {
        match ch {
            '(' => paren += 1,
            ')' if paren > 0 => paren -= 1,
            '[' => bracket += 1,
            ']' if bracket > 0 => bracket -= 1,
            _ if paren == 0 && bracket == 0 => out.push(ch),
            _ => (),
        }
    }
    out
}

fn norm_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

/// Canonical primary artist key for diversity spreading and skip feedback.
pub fn primary_artist_key(artist: &str) -> String {
    let mut a = artist.trim();
    for suffix in [" - Topic", " VEVO", "VEVO", " Official"] {
        if let Some(stripped) = a.strip_suffix(suffix) {
            a = stripped.trim();
        }
    }
    for sep in [",", " & ", " feat.", " ft.", " x ", " X ", " · ", " / "] {
        if let Some((head, _)) = a.split_once(sep) {
            if !head.trim().is_empty() {
                a = head.trim();
            }
        }
    }
    let clean = norm_words(a);
    clean
        .strip_prefix("the ")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(&clean)
        .to_owned()
}

/// Canonical song key that catches alternate uploads of the same track
/// (e.g. `"Iris (Official Music Video)"` vs `"Iris - Remastered"`).
pub fn core_song_key(title: &str, artist: &str) -> String {
    let base = strip_brackets(title);
    let mut head = base.as_str();
    for sep in [" - ", " — ", " | ", " feat.", " ft."] {
        if let Some((left, right)) = head.split_once(sep) {
            let rl = right.to_ascii_lowercase();
            let noise_tail = rl.contains("official")
                || rl.contains("remaster")
                || rl.contains("radio edit")
                || rl.contains("lyric")
                || rl.contains("audio")
                || rl.contains("video")
                || rl.contains("version")
                || rl.contains("live")
                || rl.contains("acoustic")
                || rl.contains("slowed")
                || rl.contains("sped up")
                || rl.contains("single")
                || sep.starts_with(" feat")
                || sep.starts_with(" ft");
            if noise_tail && !left.trim().is_empty() {
                head = left;
            }
        }
    }
    let t = norm_words(head);
    let a = primary_artist_key(artist);
    // Strip leading `"artist - song"` duplication common in official YouTube uploads.
    let t = if !a.is_empty() {
        t.strip_prefix(&format!("{a} "))
            .filter(|rest| rest.len() >= 2)
            .unwrap_or(&t)
            .to_owned()
    } else {
        t
    };
    format!("{a}::{t}")
}

fn hash_jitter(seed: u64, video_id: &str) -> f32 {
    let mut h = seed ^ 0x9e37_79b9_7f4a_7c15;
    for b in video_id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    let unit = ((h & 0xffff) as f32) / 32767.5 - 1.0; // -1.0..=1.0
    unit * 1.6
}

/// Multi-factor recommendation ranker on top of YouTube Music's collaborative-filtering
/// Radio candidates: deduplicates clones, filters low-quality re-uploads, encourages
/// discovery beyond already-saved Library tracks, adapts to quick skips & likes, and
/// spreads artists out via greedy MMR-style reranking.
pub fn rank_radio(candidates: Vec<Track>, seed: &Track, ctx: &RadioContext<'_>) -> Vec<Track> {
    const HARD_NOISE: [&str; 17] = [
        "karaoke",
        "backing track",
        "8d audio",
        "1 hour",
        "10 hour",
        "hour loop",
        "nightcore",
        "sped up",
        "slowed",
        "tiktok",
        "reaction",
        "tutorial",
        "guitar cover",
        "piano cover",
        "drum cover",
        "full album",
        "megamix",
    ];
    let seed_lower = seed.title.to_ascii_lowercase();
    let seed_artist = primary_artist_key(&seed.artist);
    let seed_key = core_song_key(&seed.title, &seed.artist);
    let seed_is_live = seed_lower.contains("live") || seed_lower.contains("concert");
    let seed_is_inst = seed_lower.contains("instrumental");
    let seed_is_long = seed.duration_secs.is_some_and(|d| d > 660);

    let mut seen_ids = ctx.excluded_ids.clone();
    seen_ids.insert(seed.video_id.clone());
    let mut seen_keys = ctx.excluded_keys.clone();
    seen_keys.insert(seed_key);

    struct Scored {
        track: Track,
        artist_key: String,
        base_score: f32,
    }

    let mut pool = Vec::with_capacity(candidates.len());
    let total = candidates.len().max(1) as f32;
    for (idx, track) in candidates.into_iter().enumerate() {
        if !seen_ids.insert(track.video_id.clone()) {
            continue;
        }
        let song_key = core_song_key(&track.title, &track.artist);
        if !seen_keys.insert(song_key) {
            continue;
        }
        let tl = track.title.to_ascii_lowercase();
        let artist_key = primary_artist_key(&track.artist);

        // Preserve YouTube Music's relevance rank as our backbone (top picks score ~20 -> ~4).
        let mut score = 20.0 * (1.0 - (idx as f32 / (total * 1.15))).max(0.15);

        // Penalize karaoke / slowed / 1-hour / reaction noise unless seed asks for that vibe.
        for kw in HARD_NOISE {
            if tl.contains(kw) && !seed_lower.contains(kw) {
                score -= 22.0;
            }
        }
        if tl.contains("instrumental") && !seed_is_inst {
            score -= 12.0;
        }
        if !seed_is_live
            && (tl.contains("(live")
                || tl.contains("[live")
                || tl.contains("live at ")
                || tl.contains("live in "))
        {
            score -= 5.0;
        }
        if tl.contains("lyric video") || tl.contains("(lyrics)") || tl.contains("[lyrics]") {
            score -= 2.5;
        }

        // Prefer clean official studio tracks / square YTM cover art.
        if track.album.is_some() {
            score += 2.2;
        }
        if track
            .cover
            .as_deref()
            .is_some_and(|u| u.contains("lh3.googleusercontent.com"))
        {
            score += 1.5;
        }

        // Keep track lengths sane unless seed itself is an extended piece.
        if let Some(secs) = track.duration_secs {
            if secs < 45 {
                score -= 10.0;
            } else if secs > 720 && !seed_is_long {
                score -= 14.0;
            }
        }

        // Encourage fresh discovery rather than only cycling tracks already in Library.
        if ctx.saved_ids.contains(&track.video_id) {
            score -= 4.8;
        }

        // Real-time session feedback: avoid quick-skipped artists, subtly favor liked vibe.
        if !artist_key.is_empty() {
            if let Some(&skips) = ctx.skipped_artists.get(&artist_key) {
                score -= f32::from(skips.min(4)) * 11.5;
            }
            if let Some(&hits) = ctx.affinity_artists.get(&artist_key) {
                score += f32::from(hits.min(3)) * 1.8;
            }
        }

        score += hash_jitter(ctx.rng_seed, &track.video_id);
        pool.push(Scored {
            track,
            artist_key,
            base_score: score,
        });
    }

    // Greedy diversity spreading: prevent repeating the seed artist on slot #1 or
    // clustering the same artist back-to-back in the Up Next sequence.
    let target = if ctx.limit == 0 { 28 } else { ctx.limit }.min(pool.len());
    let mut recent_artists: Vec<String> = Vec::with_capacity(target + 1);
    if !seed_artist.is_empty() {
        recent_artists.push(seed_artist);
    }
    let mut out = Vec::with_capacity(target);
    let mut artist_counts: HashMap<String, usize> = HashMap::new();

    for _ in 0..target {
        let mut best_i = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, cand) in pool.iter().enumerate() {
            let mut v = cand.base_score;
            if !cand.artist_key.is_empty() {
                for (dist, prev) in recent_artists.iter().rev().take(4).enumerate() {
                    if prev == &cand.artist_key {
                        v -= match dist {
                            0 => 15.0,
                            1 => 8.5,
                            2 => 4.5,
                            _ => 2.0,
                        };
                        break;
                    }
                }
                if let Some(&cnt) = artist_counts.get(&cand.artist_key) {
                    v -= (cnt as f32) * 3.5;
                }
            }
            if v > best_val {
                best_val = v;
                best_i = i;
            }
        }
        let chosen = pool.swap_remove(best_i);
        if !chosen.artist_key.is_empty() {
            *artist_counts.entry(chosen.artist_key.clone()).or_insert(0) += 1;
            recent_artists.push(chosen.artist_key);
        }
        out.push(chosen.track);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn up_next_skips_seed_and_parses_radio_tracks() {
        let page = json!({
            "contents": {"singleColumnMusicWatchNextResultsRenderer": {"tabbedRenderer": {
                "watchNextTabbedResultsRenderer": {"tabs": [{"tabRenderer": {"content": {
                    "musicQueueRenderer": {"content": {"playlistPanelRenderer": {"contents": [
                        {"playlistPanelVideoRenderer": {
                            "videoId": "seed_123456",
                            "title": {"runs": [{"text": "Seed Song"}]},
                            "shortBylineText": {"runs": [{"text": "Artist A"}]},
                            "lengthText": {"runs": [{"text": "3:10"}]}
                        }},
                        {"playlistPanelVideoRenderer": {
                            "videoId": "next_123456",
                            "title": {"runs": [{"text": "Next Track"}]},
                            "shortBylineText": {"runs": [{"text": "Artist B"}]},
                            "lengthText": {"runs": [{"text": "4:05"}]}
                        }}
                    ]}}}
                }}}]}
            }}}
        });
        let tracks = parse_up_next(&page, "seed_123456");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].video_id, "next_123456");
        assert_eq!(tracks[0].title, "Next Track");
        assert_eq!(tracks[0].artist, "Artist B");
        assert_eq!(tracks[0].duration_secs, Some(245));
    }

    #[test]
    fn rank_radio_dedups_clones_filters_noise_spreads_artists_and_learns_skips() {
        let mk = |id: &str, title: &str, artist: &str, dur: u32| Track {
            video_id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: None,
            cover: None,
            duration_secs: Some(dur),
        };
        let seed = mk("NdYWuo9OFAw", "Iris", "The Goo Goo Dolls", 290);
        let cands = vec![
            mk(
                "dup11111111",
                "Iris (Official Music Video)",
                "The Goo Goo Dolls",
                292,
            ),
            mk("same1111111", "Better Days", "The Goo Goo Dolls", 245),
            mk(
                "noise111111",
                "Creep (Slowed + Reverb 1 Hour Loop)",
                "Radiohead",
                3600,
            ),
            mk("skip1111111", "Wonderwall", "Oasis", 258),
            mk("fresh111111", "Yellow", "Coldplay", 269),
            mk("saved111111", "Kiss Me", "Sixpence None The Richer", 208),
            mk("fresh222222", "The Reason", "Hoobastank", 232),
        ];
        let excluded_ids = HashSet::new();
        let excluded_keys = HashSet::new();
        let mut saved_ids = HashSet::new();
        saved_ids.insert("saved111111".into());
        let mut skipped = HashMap::new();
        skipped.insert(primary_artist_key("Oasis"), 2);
        let affinity = HashMap::new();
        let ranked = rank_radio(
            cands,
            &seed,
            &RadioContext {
                excluded_ids: &excluded_ids,
                excluded_keys: &excluded_keys,
                saved_ids: &saved_ids,
                skipped_artists: &skipped,
                affinity_artists: &affinity,
                rng_seed: 42,
                limit: 10,
            },
        );
        // Alternate upload of seed song is stripped completely.
        assert!(ranked.iter().all(|t| t.video_id != "dup11111111"));
        // Slot #1 avoids immediately repeating the seed artist, skipped artist, or noise.
        assert_eq!(ranked[0].artist, "Coldplay");
        // Fresh undiscovered track beats already-saved library track.
        let pos_yellow = ranked
            .iter()
            .position(|t| t.video_id == "fresh111111")
            .unwrap();
        let pos_saved = ranked
            .iter()
            .position(|t| t.video_id == "saved111111")
            .unwrap();
        assert!(pos_yellow < pos_saved);
        // Slowed 1-hour loop sinks behind real songs.
        assert_eq!(ranked.last().unwrap().video_id, "noise111111");
    }

    #[test]
    fn locked_session_rejects_playlists_likes_and_up_next() {
        let mut m = Music::new();
        assert!(m.playlists().unwrap_err().is_expired());
        assert!(m.up_next("abcdefghijk").unwrap_err().is_expired());
        assert!(m.like_state("abcdefghijk").unwrap_err().is_expired());
        assert!(m.set_like("abcdefghijk", true).unwrap_err().is_expired());
    }
}
