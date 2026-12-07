//! Public release discovery. Only `Music::authorized` can dispatch these requests;
//! the catalog is not an account probe or a substitute for the user's library.

use super::*;

const NEW_RELEASES: &str = "FEmusic_new_releases_albums";
const ALBUMS_FILTER: &str = "EgWKAQIYAWoMEA4QChADEAQQCRAF";
const SEARCH_LIMIT: usize = 100;

impl Music {
    pub fn albums(&mut self, query: Option<&str>) -> Result<Vec<Album>> {
        self.session.as_ref().ok_or(LOCKED)?;
        let query = query.map(str::trim);
        if query == Some("") {
            return Ok(Vec::new());
        }
        let mut releases = Vec::new();
        self.public_pages(
            if query.is_some() { "search" } else { "browse" },
            || match query {
                Some(q) => json!({"query":q, "params":ALBUMS_FILTER}),
                None => json!({"browseId":NEW_RELEASES}),
            },
            |page, more| {
                let next = release_page(page, more, &mut releases)?;
                if query.is_some() && releases.len() >= SEARCH_LIMIT {
                    releases.truncate(SEARCH_LIMIT);
                    Ok(None)
                } else {
                    Ok(next)
                }
            },
        )?;
        // A card shelf can feature the same release as a following results shelf.
        let mut ids = HashSet::new();
        releases.retain(|a| ids.insert(a.id.clone()));
        Ok(releases)
    }

    pub fn album_tracks(&mut self, album: &Album) -> Result<Vec<Track>> {
        self.session.as_ref().ok_or(LOCKED)?;
        if !release_id(&album.id) {
            return Err(MusicError::Other("Not a YouTube Music release ID."));
        }
        let mut tracks = Vec::new();
        let mut release = album.clone();
        self.public_pages(
            "browse",
            || json!({"browseId":album.id}),
            |page, more| {
                if more {
                    return continuation_page(page, &mut tracks, Some(&release));
                }
                if let Some(header) = album_header(page) {
                    if let Some(cover) = web_cover(header) {
                        release.cover = Some(cover);
                    }
                    let artist = if let Some(runs) = header
                        .pointer("/straplineTextOne/runs")
                        .and_then(Value::as_array)
                    {
                        run_text(runs)
                    } else {
                        header
                            .pointer("/subtitle/runs")
                            .and_then(Value::as_array)
                            .map(|runs| release_artist(runs))
                            .unwrap_or_default()
                    };
                    if !artist.is_empty() {
                        release.artist = artist;
                    }
                }
                track_shelves(section_list(page)?, &mut tracks, &release)
            },
        )?;
        Ok(tracks)
    }

    fn public_pages(
        &mut self,
        endpoint: &'static str,
        first: impl Fn() -> Value,
        mut parse: impl FnMut(&Value, bool) -> Result<Option<Cursor>>,
    ) -> Result<()> {
        let mut cursor = None::<Cursor>;
        let mut seen = HashSet::new();
        loop {
            let (body, next) = match cursor.as_ref() {
                Some(c) if c.legacy => (first(), Some(c.token.as_str())),
                Some(c) => (json!({"continuation":c.token}), None),
                None => (first(), None),
            };
            let page = self.authorized(|wire, _| wire.ytm(endpoint, body, YtmAuth::None, next))?;
            let Some(c) = parse(&page, cursor.is_some())? else {
                return Ok(());
            };
            if !opaque(&c.token) || !seen.insert(c.token.clone()) {
                return Err(PROTOCOL);
            }
            cursor = Some(c);
        }
    }
}

// Only the results tab (never the account's library/uploads search tabs). On
// today's two-column album pages the primary tab is header-only.
fn section_list(page: &Value) -> Result<&Value> {
    let c = &page["contents"];
    c.pointer("/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer")
        .or_else(|| {
            c.pointer(
                "/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer",
            )
        })
        .or_else(|| {
            c.pointer("/tabbedSearchResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
        })
        .or_else(|| c.get("sectionListRenderer"))
        .ok_or(PROTOCOL)
}

fn album_header(page: &Value) -> Option<&Value> {
    page.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .and_then(|items| items.iter().find_map(|item| item.get("musicResponsiveHeaderRenderer")))
        .or_else(|| page.pointer("/header/musicDetailHeaderRenderer"))
}

fn track_shelves(
    section: &Value,
    tracks: &mut Vec<Track>,
    album: &Album,
) -> Result<Option<Cursor>> {
    // Later carousels are alternate editions or recommendations, not tracks.
    let mut found = false;
    let mut next = None;
    for item in section["contents"].as_array().ok_or(PROTOCOL)? {
        if let Some(shelf) = item
            .get("musicShelfRenderer")
            .or_else(|| item.get("musicPlaylistShelfRenderer"))
        {
            found = true;
            next = shelf_page(shelf, tracks, Some(album))?.or(next);
        }
    }
    found.then_some(next).ok_or(PROTOCOL)
}

fn release_artist(runs: &[Value]) -> String {
    // Album cards use groups such as `Single • Artist A & Artist B • 2026`.
    // Some releases have no linked artist; only use a plain label in the known
    // artist position after a release type. Never treat the year as an artist.
    let mut after_type = false;
    for group in runs.split(|run| matches!(run["text"].as_str().map(str::trim), Some("•" | "·")))
    {
        if group.iter().any(is_artist) {
            return run_text(group);
        }
        let text = run_text(group);
        if after_type && !text.is_empty() && !text.bytes().all(|b| b.is_ascii_digit()) {
            return text;
        }
        after_type = matches!(
            text.as_str(),
            "Album" | "Single" | "EP" | "Compilation" | "Soundtrack"
        );
    }
    String::new()
}

fn release_item(item: &Value) -> Result<Option<Album>> {
    let Some(row) = item
        .get("musicTwoRowItemRenderer")
        .or_else(|| item.get("musicResponsiveListItemRenderer"))
        .or_else(|| item.get("musicCardShelfRenderer"))
    else {
        return Ok(None);
    };
    let columns = row["flexColumns"].as_array();
    let title = row
        .pointer("/title/runs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .or_else(|| columns?.first().map(column_runs))
        .unwrap_or_default();
    let Some(id) = browse_id(row)
        .or_else(|| title.iter().find_map(browse_id))
        .filter(|id| release_id(id))
    else {
        return Ok(None); // A song, playlist, artist, etc., never a guessed release.
    };
    let title = run_text(title);
    if title.is_empty() {
        return Err(PROTOCOL);
    }
    let artist = row
        .pointer("/subtitle/runs")
        .and_then(Value::as_array)
        .map(|runs| release_artist(runs))
        .or_else(|| {
            columns?
                .iter()
                .skip(1)
                .map(column_runs)
                .map(release_artist)
                .find(|s| !s.is_empty())
        })
        .unwrap_or_default();
    Ok(Some(Album {
        id: id.into(),
        title,
        artist,
        cover: web_cover(row),
    }))
}

fn release_items(items: &[Value], out: &mut Vec<Album>) -> Result<Option<Cursor>> {
    for item in items {
        if let Some(album) = release_item(item)? {
            out.push(album);
        }
    }
    Ok(item_cursor(items))
}

fn release_sections(section: &Value, out: &mut Vec<Album>) -> Result<Option<Cursor>> {
    let sections = section["contents"].as_array().ok_or(PROTOCOL)?;
    let mut recognized = sections.is_empty();
    let mut next = None;
    for item in sections {
        if let Some(inner) = item.get("itemSectionRenderer") {
            next = release_sections(inner, out)?.or(next);
        } else if let Some(card) = item.get("musicCardShelfRenderer") {
            if let Some(album) = release_item(item)? {
                out.push(album);
            }
            if let Some(items) = card["contents"].as_array() {
                next = release_items(items, out)?.or(next);
            }
        } else if let Some(shelf) = item
            .get("gridRenderer")
            .or_else(|| item.get("musicShelfRenderer"))
            .or_else(|| item.get("musicCarouselShelfRenderer"))
        {
            next = release_container(shelf, out)?.or(next);
        } else if item.get("musicResponsiveListItemRenderer").is_some()
            || item.get("musicTwoRowItemRenderer").is_some()
        {
            if let Some(album) = release_item(item)? {
                out.push(album);
            }
        } else if ![
            "messageRenderer",
            "musicNoResultsRenderer",
            "didYouMeanRenderer",
            "showingResultsForRenderer",
            "backgroundPromoRenderer",
            "continuationItemRenderer",
        ]
        .iter()
        .any(|&key| item.get(key).is_some())
        {
            continue;
        }
        recognized = true;
    }
    if !recognized {
        return Err(PROTOCOL);
    }
    Ok(next
        .or_else(|| item_cursor(sections))
        .or_else(|| legacy_cursor(section)))
}

fn release_container(container: &Value, out: &mut Vec<Album>) -> Result<Option<Cursor>> {
    let items = container
        .get("items")
        .or_else(|| container.get("contents"))
        .and_then(Value::as_array)
        .ok_or(PROTOCOL)?;
    Ok(release_items(items, out)?.or_else(|| legacy_cursor(container)))
}

fn release_page(value: &Value, more: bool, out: &mut Vec<Album>) -> Result<Option<Cursor>> {
    if !more {
        return release_sections(section_list(value)?, out);
    }
    let more = &value["continuationContents"];
    if let Some(section) = more.get("sectionListContinuation") {
        return release_sections(section, out);
    }
    if let Some(shelf) = more
        .get("gridContinuation")
        .or_else(|| more.get("musicShelfContinuation"))
    {
        return release_container(shelf, out);
    }
    release_items(append_items(value).ok_or(PROTOCOL)?, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(label: &str, id: &str) -> Value {
        json!({"text":label, "navigationEndpoint":{"browseEndpoint":{"browseId":id}}})
    }

    fn col(runs: Value) -> Value {
        json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}})
    }

    fn thumb() -> Value {
        json!({"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
            {"width":32,"url":"https://lh3.googleusercontent.com/small"},
            {"width":128,"url":"https://lh3.googleusercontent.com/cover"},
            {"width":256,"url":"http://lh3.googleusercontent.com/not-https"},
            {"width":320,"url":"https://notytimg.com/private"}
        ]}}})
    }

    fn album() -> Album {
        Album {
            id: "MPREb_release".into(),
            title: "Record".into(),
            artist: "Duo".into(),
            cover: Some("https://lh3.googleusercontent.com/cover".into()),
        }
    }

    #[test]
    fn locked_catalog_cannot_open_even_an_existing_or_invalid_selection() {
        let mut music = Music::new();
        assert!(music.albums(Some(" ")).unwrap_err().is_expired());
        assert!(music.album_tracks(&album()).unwrap_err().is_expired());
    }

    #[test]
    fn release_grid_and_search_shelf_resolve_only_the_album_endpoint() {
        let title = json!([link("Rec\u{001b}","MPREb_release"), {"text":"ord"}]);
        let by = json!([{"text":"Single"},{"text":" • "},link("Duo","UCduo"),{"text":" • "},{"text":"2024"}]);
        let grid = json!({"gridRenderer":{"items":[{"musicTwoRowItemRenderer":{
            "title":{"runs":title},"subtitle":{"runs":by},"thumbnailRenderer":thumb()
        }},{"musicTwoRowItemRenderer":{"title":{"runs":[link("Mix","VL123")]}}}],
        "continuations":[{"nextContinuationData":{"continuation":"grid-next"}}]}});
        let landing = json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
            "sectionListRenderer":{"contents":[grid]}
        }}}]}}});
        let mut albums = Vec::new();
        let cursor = release_page(&landing, false, &mut albums).unwrap().unwrap();
        assert!(cursor.legacy);
        assert_eq!(cursor.token, "grid-next");
        assert_eq!(albums, [album()]);
        let row = json!({"musicResponsiveListItemRenderer":{"navigationEndpoint":{"browseEndpoint":{"browseId":"MPREb_release"}},
            "flexColumns":[col(json!([{"text":"Record"}])),col(by.clone())],"thumbnail":thumb()}});
        let shelf = json!({"musicShelfRenderer":{"contents":[row]}});
        let tab = |shelf: Value| json!({"tabRenderer":{"content":{"sectionListRenderer":{"contents":[shelf]}}}});
        let search = json!({"contents":{"tabbedSearchResultsRenderer":{"tabs":[tab(shelf.clone()),tab(shelf)]}}});
        albums.clear();
        assert!(release_page(&search, false, &mut albums).unwrap().is_none());
        assert_eq!(albums, [album()]);
        let flat = json!({"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[row]}}]}}});
        albums.clear();
        assert!(release_page(&flat, false, &mut albums).unwrap().is_none());
        assert_eq!(albums, [album()]);
        let card = json!({"musicCardShelfRenderer":{"title":{"runs":title}, "subtitle":{"runs":by},"thumbnail":thumb()}});
        let cont = json!({"continuationContents":{"gridContinuation":{"items":[card]}}});
        assert!(release_page(&cont, true, &mut albums).unwrap().is_none());
        assert_eq!(albums, [album(), album()]);
    }

    #[test]
    fn album_track_shelves_keep_order_not_related_rows_and_accept_both_layouts() {
        let row = json!({"musicResponsiveListItemRenderer":{"flexColumns":[col(json!([{"text":"Song title"}])),
            col(json!([link("Singer", "UCsinger")]))], "playlistItemData":{"videoId":"abc_def-123"},
            "fixedColumns":[{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:09"}}}]}});
        let shelf = json!({"musicShelfRenderer":{"contents":[row,{"continuationItemRenderer":{"continuationEndpoint":{
            "continuationCommand":{"token":"more-tracks"}}}}]}});
        let section = json!({"sectionListRenderer":{"contents":[shelf,{"musicCarouselShelfRenderer":{"contents":[row]}}]}});
        let pages = [
            json!({"contents":{"twoColumnBrowseResultsRenderer":{"secondaryContents":section}}}),
            json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":section}}]}}}),
        ];
        for page in pages {
            let mut tracks = Vec::new();
            let cursor = track_shelves(section_list(&page).unwrap(), &mut tracks, &album())
                .unwrap()
                .unwrap();
            assert!(!cursor.legacy);
            assert_eq!(cursor.token, "more-tracks");
            assert_eq!(
                tracks,
                [Track {
                    video_id: "abc_def-123".into(),
                    title: "Song title".into(),
                    artist: "Singer".into(),
                    duration_secs: Some(189),
                    album: Some("Record".into()),
                    cover: album().cover
                }]
            );
        }
    }
}
