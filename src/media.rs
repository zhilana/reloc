//! Cover and lyric I/O never runs on the terminal or account thread. Each worker
//! has one request in flight; navigation changes what is wanted next, not a backlog.
use crate::{
    deck::{Deck, Page},
    lyrics::{self, Lyrics},
    music::Track,
    sleeve::{self, Cover},
};
use reqwest::blocking::Client;
use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

type Data<T> = Result<T, String>;
type Load<J, T> = fn(&Client, &str, J) -> Data<T>;
struct Entry<T> {
    id: String,
    variant: bool,
    data: Data<T>,
}
struct Request<J> {
    epoch: u64,
    id: String,
    variant: bool,
    job: J,
}
struct Worker<J, T> {
    tx: Sender<Request<J>>,
    rx: Receiver<(u64, Entry<T>)>,
}
struct Lane<J, T> {
    load: Load<J, T>,
    worker: Option<Worker<J, T>>,
    busy: bool,
    epoch: u64,
    entries: VecDeque<Entry<T>>,
    capacity: usize,
}
impl<J: Send + 'static, T: Send + 'static> Lane<J, T> {
    fn new(capacity: usize, load: Load<J, T>) -> Self {
        Self {
            load,
            worker: None,
            busy: false,
            epoch: 0,
            entries: VecDeque::new(),
            capacity,
        }
    }
    fn poll(&mut self) {
        if !self.busy {
            return;
        }
        if let Some(w) = &self.worker {
            match w.rx.try_recv() {
                Ok((epoch, entry)) => {
                    self.busy = false;
                    if epoch == self.epoch {
                        if self.entries.len() == self.capacity {
                            self.entries.pop_front();
                        }
                        self.entries.push_back(entry);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.busy = false;
                    self.worker = None;
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
    }
    fn get(&self, id: &str, variant: bool) -> Option<&Data<T>> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.variant == variant && e.id == id)
            .map(|e| &e.data)
    }
    fn want(
        &mut self,
        client: &mut Option<Result<Client, ()>>,
        id: &str,
        variant: bool,
        job: impl FnOnce() -> J,
    ) {
        if self.busy || self.get(id, variant).is_some() {
            return;
        }
        let load = self.load;
        let w = self.worker.get_or_insert_with(|| {
            // Share ONE Arc-backed reqwest::blocking::Client across both media lanes
            // so we never spawn duplicate tokio runtimes or TLS root-cert stores.
            let shared = client
                .get_or_insert_with(|| {
                    Client::builder()
                        .connect_timeout(Duration::from_secs(4))
                        .timeout(Duration::from_secs(10))
                        .pool_max_idle_per_host(2)
                        .redirect(reqwest::redirect::Policy::none())
                        .user_agent(concat!("Reloc/", env!("CARGO_PKG_VERSION")))
                        .build()
                        .map_err(|_| ())
                })
                .clone();
            let (tx, work) = mpsc::channel::<Request<J>>();
            let (done, rx) = mpsc::channel();
            thread::spawn(move || {
                for r in work {
                    let data = match &shared {
                        Ok(c) => load(c, &r.id, r.job),
                        Err(()) => Err("Media client unavailable.".into()),
                    };
                    if done
                        .send((
                            r.epoch,
                            Entry {
                                id: r.id,
                                variant: r.variant,
                                data,
                            },
                        ))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            Worker { tx, rx }
        });
        self.busy =
            w.tx.send(Request {
                epoch: self.epoch,
                id: id.into(),
                variant,
                job: job(),
            })
            .is_ok();
    }
    fn reset(&mut self) {
        self.entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }
    fn retry(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
    }
}

pub struct Media {
    client: Option<Result<Client, ()>>,
    covers: Lane<(), Cover>,
    lyrics: Lane<(Track, Option<u32>), Lyrics>,
    epoch: u64,
    retry: u64,
}
impl Media {
    pub fn new() -> Self {
        Self {
            client: None,
            covers: Lane::new(16, |c, url, ()| sleeve::fetch(c, url)),
            lyrics: Lane::new(12, |c, _, (t, d)| lyrics::lookup(c, &t, d)),
            epoch: 0,
            retry: 0,
        }
    }
    pub fn cover(&self, url: Option<&str>) -> Option<&Data<Cover>> {
        self.covers.get(url?, false)
    }
    pub fn sheet(&self, d: &Deck) -> Option<&Data<Lyrics>> {
        let id = &d.lyric_track()?.video_id;
        let has_dur = d.lyric_duration().is_some();
        self.lyrics
            .get(id, has_dur)
            .or_else(|| has_dur.then(|| self.lyrics.get(id, false)).flatten())
    }
    pub fn sync(&mut self, d: &Deck, width: u16) {
        if self.epoch != d.epoch {
            self.epoch = d.epoch;
            self.covers.reset();
            self.lyrics.reset();
        }
        self.covers.poll();
        self.lyrics.poll();
        if !d.live || d.help {
            return;
        }
        if self.retry != d.media_retry {
            self.retry = d.media_retry;
            if let Some(url) = d.focus_cover() {
                self.covers.retry(url);
            }
            if let Some(t) = d.lyric_track() {
                self.lyrics.retry(&t.video_id);
            }
        }
        if let Some(url) = d.focus_cover() {
            self.covers.want(&mut self.client, url, false, || ());
        }
        if !d.lyrics_open && !d.zen && d.page == Page::Albums && !self.covers.busy {
            for i in d.album_window(width) {
                if let Some(url) = d.albums[i].cover.as_deref() {
                    self.covers.want(&mut self.client, url, false, || ());
                }
                if self.covers.busy {
                    break;
                }
            }
        }
        let target = if d.lyrics_open || d.zen {
            d.lyric_track()
        } else {
            d.now()
        };
        if let Some(t) = target {
            let dur = d.lyric_duration();
            let has_dur = dur.is_some();
            // Skip re-fetching with duration if we already got synced lyrics without it.
            let already_synced = has_dur
                && matches!(
                    self.lyrics.get(&t.video_id, false),
                    Some(Ok(Lyrics::Synced(_)))
                );
            if !already_synced {
                self.lyrics
                    .want(&mut self.client, &t.video_id, has_dur, || (t.clone(), dur));
            }
        }
    }
    #[cfg(test)]
    pub fn seed_sheet(&mut self, d: &Deck, sheet: Lyrics) {
        let t = d.lyric_track().unwrap();
        self.lyrics.entries.push_back(Entry {
            id: t.video_id.clone(),
            variant: d.lyric_duration().is_some(),
            data: Ok(sheet),
        });
    }
    #[cfg(test)]
    pub fn seed_cover(&mut self, url: &str, cover: Cover) {
        self.covers.entries.push_back(Entry {
            id: url.into(),
            variant: false,
            data: Ok(cover),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_session_cannot_repopulate_artwork_or_lyrics_after_logout() {
        let mut lane = Lane::<(), u8>::new(1, |_, _, _| Ok(0));
        let (tx, _jobs) = mpsc::channel();
        let (done, rx) = mpsc::channel();
        lane.worker = Some(Worker { tx, rx });
        lane.busy = true;
        let old = lane.epoch;
        lane.reset();
        done.send((
            old,
            Entry {
                id: "secret song".into(),
                variant: false,
                data: Ok(12),
            },
        ))
        .unwrap();
        lane.poll();
        assert!(lane.get("secret song", false).is_none());
        let mut client = None;
        lane.want(&mut client, "next song", false, || ());
        assert!(lane.busy);
    }
}
