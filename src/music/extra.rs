//! Playlists, Like/Unlike rating, and YouTube Music Radio (Up Next) autoplay.
//! Every method remains strictly gated behind an active verified session.

use super::*;

impl Music {
    pub fn playlists(&mut self) -> Result<Vec<Playlist>> {
        if self.session.as_ref().ok_or(LOCKED)?.data_api {
            return self.data_playlists();
        }
        match self.web_playlists() {
            Ok(list) => Ok(list),
            Err(MusicError::Http {
                status: 400,
                issue: HttpIssue::InvalidArgument,
                ..
            }) => {
                self.session.as_mut().ok_or(LOCKED)?.data_api = true;
                self.data_playlists()
            }
            Err(e) => Err(e),
        }
    }

    pub fn playlist_tracks(&mut self, playlist: &Playlist) -> Result<Vec<Track>> {
        let data_api = self.session.as_ref().ok_or(LOCKED)?.data_api;
        if playlist.id.trim().is_empty() {
            return Ok(Vec::new());
        }
        if data_api || !playlist.id.starts_with("VL") {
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
                self.session.as_mut().ok_or(LOCKED)?.data_api = true;
                let clean = playlist.id.strip_prefix("VL").unwrap_or(&playlist.id);
                self.data_playlist_tracks(clean)
            }
            Err(e) => Err(e),
        }
    }

    /// Fetch YouTube Music Radio ("Up Next") tracks seeded by `video_id`.
    pub fn up_next(&mut self, video_id: &str) -> Result<Vec<Track>> {
        self.session.as_ref().ok_or(LOCKED)?;
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Ok(Vec::new());
        }
        let body = json!({
            "videoId": video_id,
            "playlistId": format!("RDAMVM{video_id}"),
            "isAudioOnly": true,
        });
        let page = self.authorized(|wire, _| wire.ytm("next", body, None, None))?;
        Ok(parse_up_next(&page, video_id))
    }

    pub fn like_state(&mut self, video_id: &str) -> Result<bool> {
        self.session.as_ref().ok_or(LOCKED)?;
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Ok(false);
        }
        let resp = self.authorized(|wire, s| {
            wire.data("videos/getRating", &[("id", video_id)], &s.grant.access)
        })?;
        Ok(resp["items"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|item| item["rating"].as_str())
            == Some("like"))
    }

    pub fn set_like(&mut self, video_id: &str, liked: bool) -> Result<()> {
        self.session.as_ref().ok_or(LOCKED)?;
        if video_id.len() != 11 || !video_id.bytes().all(id_char) {
            return Err(MusicError::Other("Invalid YouTube video ID."));
        }
        let rating = if liked { "like" } else { "none" };
        self.authorized(|wire, s| {
            wire.data_post(
                "videos/rate",
                &[("id", video_id), ("rating", rating)],
                &s.grant.access,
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
            let data =
                self.authorized(|wire, s| wire.data("playlists", &params, &s.grant.access))?;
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
            let data =
                self.authorized(|wire, s| wire.data("playlistItems", &params, &s.grant.access))?;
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
        let Some(row) = item.get("playlistPanelVideoRenderer") else {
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
            album: None,
            cover,
            duration_secs,
        });
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn locked_session_rejects_playlists_likes_and_up_next() {
        let mut m = Music::new();
        assert!(m.playlists().unwrap_err().is_expired());
        assert!(m.up_next("abcdefghijk").unwrap_err().is_expired());
        assert!(m.like_state("abcdefghijk").unwrap_err().is_expired());
        assert!(m.set_like("abcdefghijk", true).unwrap_err().is_expired());
    }
}
