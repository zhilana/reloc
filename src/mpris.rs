//! Native Linux MPRIS2 D-Bus interface (`org.mpris.MediaPlayer2.reloc`).
//! Lets hardware media keys, `playerctl`, Waybar/Polybar, and desktop media
//! widgets inspect and control Reloc cleanly with zero impact on non-Linux hosts.

use crate::{audio::State, deck::Deck, state::Repeat};

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub enum MprisCmd {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SeekSecs(i64),
    SetPositionSecs(f64),
    SetVolume(i32),
    SetShuffle(bool),
    SetRepeat(Repeat),
    Quit,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub struct MprisState {
    pub status: &'static str,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: String,
    pub length_us: i64,
    pub position_us: i64,
    pub volume: f64,
    pub shuffle: bool,
    pub loop_status: &'static str,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_control: bool,
}

impl Default for MprisState {
    fn default() -> Self {
        Self {
            status: "Stopped",
            track_id: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            art_url: String::new(),
            length_us: 0,
            position_us: 0,
            volume: 0.8,
            shuffle: false,
            loop_status: "None",
            can_go_next: false,
            can_go_previous: false,
            can_control: false,
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl MprisState {
    pub fn from_deck(d: &Deck) -> Self {
        if !d.live {
            return Self::default();
        }
        let now = d.now();
        let status = match d.sound.state {
            State::Playing => "Playing",
            State::Paused | State::Loading => "Paused",
            _ => "Stopped",
        };
        let duration_secs = if d.sound.duration > 0. {
            d.sound.duration
        } else {
            now.and_then(|t| t.duration_secs)
                .map(f64::from)
                .unwrap_or(0.)
        };
        Self {
            status,
            track_id: now.map(|t| t.video_id.clone()).unwrap_or_default(),
            title: now.map(|t| t.title.clone()).unwrap_or_default(),
            artist: now.map(|t| t.artist.clone()).unwrap_or_default(),
            album: now.and_then(|t| t.album.clone()).unwrap_or_default(),
            art_url: now.and_then(|t| t.cover.clone()).unwrap_or_default(),
            length_us: (duration_secs * 1_000_000.0).round() as i64,
            position_us: (d.sound.elapsed.max(0.) * 1_000_000.0).round() as i64,
            volume: if d.sound.muted {
                0.0
            } else {
                (d.sound.volume.clamp(0, 100) as f64) / 100.0
            },
            shuffle: d.shuffle,
            loop_status: match d.repeat {
                Repeat::Off => "None",
                Repeat::All => "Playlist",
                Repeat::One => "Track",
            },
            can_go_next: !d.queue.tracks.is_empty(),
            can_go_previous: !d.queue.tracks.is_empty(),
            can_control: true,
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{
            Arc, RwLock,
            mpsc::{self, Receiver, Sender},
        },
        thread,
    };
    use zbus::{
        blocking::connection::Builder as ConnectionBuilder,
        interface,
        zvariant::{ObjectPath, OwnedValue, Value},
    };

    const PATH: &str = "/org/mpris/MediaPlayer2";
    const BUS_NAME: &str = "org.mpris.MediaPlayer2.reloc";

    struct RootIface {
        cmd: Sender<MprisCmd>,
    }

    #[interface(name = "org.mpris.MediaPlayer2")]
    impl RootIface {
        fn raise(&self) {}

        fn quit(&self) {
            let _ = self.cmd.send(MprisCmd::Quit);
        }

        #[zbus(property)]
        fn can_quit(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_raise(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn has_track_list(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn identity(&self) -> &'static str {
            "Reloc"
        }

        #[zbus(property)]
        fn desktop_entry(&self) -> &'static str {
            "reloc"
        }

        #[zbus(property)]
        fn supported_uri_schemes(&self) -> Vec<&'static str> {
            vec![]
        }

        #[zbus(property)]
        fn supported_mime_types(&self) -> Vec<&'static str> {
            vec![]
        }
    }

    struct PlayerIface {
        state: Arc<RwLock<MprisState>>,
        cmd: Sender<MprisCmd>,
    }

    fn build_metadata(s: &MprisState) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        if s.track_id.is_empty() {
            return m;
        }
        let clean: String = s
            .track_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        if let Ok(path) = ObjectPath::try_from(format!("/org/reloc/track/{clean}")) {
            if let Ok(v) = OwnedValue::try_from(Value::from(path)) {
                m.insert("mpris:trackid".into(), v);
            }
        }
        if !s.title.is_empty() {
            if let Ok(v) = OwnedValue::try_from(Value::from(s.title.as_str())) {
                m.insert("xesam:title".into(), v);
            }
        }
        if !s.artist.is_empty() {
            let artists = vec![s.artist.clone()];
            if let Ok(v) = OwnedValue::try_from(Value::from(artists)) {
                m.insert("xesam:artist".into(), v);
            }
        }
        if !s.album.is_empty() {
            if let Ok(v) = OwnedValue::try_from(Value::from(s.album.as_str())) {
                m.insert("xesam:album".into(), v);
            }
        }
        if !s.art_url.is_empty() {
            if let Ok(v) = OwnedValue::try_from(Value::from(s.art_url.as_str())) {
                m.insert("mpris:artUrl".into(), v);
            }
        }
        if s.length_us > 0 {
            if let Ok(v) = OwnedValue::try_from(Value::from(s.length_us)) {
                m.insert("mpris:length".into(), v);
            }
        }
        m
    }

    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl PlayerIface {
        fn next(&self) {
            let _ = self.cmd.send(MprisCmd::Next);
        }

        fn previous(&self) {
            let _ = self.cmd.send(MprisCmd::Previous);
        }

        fn pause(&self) {
            let _ = self.cmd.send(MprisCmd::Pause);
        }

        fn play_pause(&self) {
            let _ = self.cmd.send(MprisCmd::PlayPause);
        }

        fn stop(&self) {
            let _ = self.cmd.send(MprisCmd::Stop);
        }

        fn play(&self) {
            let _ = self.cmd.send(MprisCmd::Play);
        }

        fn seek(&self, offset: i64) {
            let _ = self.cmd.send(MprisCmd::SeekSecs(
                (offset as f64 / 1_000_000.0).round() as i64
            ));
        }

        fn set_position(&self, _track_id: ObjectPath<'_>, position: i64) {
            let _ = self.cmd.send(MprisCmd::SetPositionSecs(
                (position.max(0) as f64) / 1_000_000.0,
            ));
        }

        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.state
                .read()
                .map(|s| s.status.to_owned())
                .unwrap_or_else(|_| "Stopped".into())
        }

        #[zbus(property)]
        fn loop_status(&self) -> String {
            self.state
                .read()
                .map(|s| s.loop_status.to_owned())
                .unwrap_or_else(|_| "None".into())
        }

        #[zbus(property)]
        fn set_loop_status(&self, value: String) {
            let repeat = match value.as_str() {
                "Track" => Repeat::One,
                "Playlist" => Repeat::All,
                _ => Repeat::Off,
            };
            let _ = self.cmd.send(MprisCmd::SetRepeat(repeat));
        }

        #[zbus(property)]
        fn rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        fn shuffle(&self) -> bool {
            self.state.read().map(|s| s.shuffle).unwrap_or(false)
        }

        #[zbus(property)]
        fn set_shuffle(&self, value: bool) {
            let _ = self.cmd.send(MprisCmd::SetShuffle(value));
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            self.state
                .read()
                .map(|s| build_metadata(&s))
                .unwrap_or_default()
        }

        #[zbus(property)]
        fn volume(&self) -> f64 {
            self.state.read().map(|s| s.volume).unwrap_or(0.8)
        }

        #[zbus(property)]
        fn set_volume(&self, value: f64) {
            let pct = (value.clamp(0.0, 1.0) * 100.0).round() as i32;
            let _ = self.cmd.send(MprisCmd::SetVolume(pct));
        }

        #[zbus(property)]
        fn position(&self) -> i64 {
            self.state.read().map(|s| s.position_us).unwrap_or(0)
        }

        #[zbus(property)]
        fn minimum_rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        fn maximum_rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        fn can_go_next(&self) -> bool {
            self.state.read().map(|s| s.can_go_next).unwrap_or(false)
        }

        #[zbus(property)]
        fn can_go_previous(&self) -> bool {
            self.state
                .read()
                .map(|s| s.can_go_previous)
                .unwrap_or(false)
        }

        #[zbus(property)]
        fn can_play(&self) -> bool {
            self.state.read().map(|s| s.can_control).unwrap_or(false)
        }

        #[zbus(property)]
        fn can_pause(&self) -> bool {
            self.state.read().map(|s| s.can_control).unwrap_or(false)
        }

        #[zbus(property)]
        fn can_seek(&self) -> bool {
            self.state.read().map(|s| s.can_control).unwrap_or(false)
        }

        #[zbus(property)]
        fn can_control(&self) -> bool {
            true
        }
    }

    pub struct Mpris {
        started: bool,
        tx: Option<Sender<MprisState>>,
        rx: Option<Receiver<MprisCmd>>,
        last: MprisState,
    }

    impl Mpris {
        pub fn new() -> Self {
            Self {
                started: false,
                tx: None,
                rx: None,
                last: MprisState::default(),
            }
        }

        fn start(&mut self) {
            if self.started {
                return;
            }
            self.started = true;
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let (state_tx, state_rx) = mpsc::channel::<MprisState>();
            let shared = Arc::new(RwLock::new(MprisState::default()));
            let shared_bg = shared.clone();

            thread::spawn(move || {
                let conn = ConnectionBuilder::session()
                    .and_then(|b| b.name(BUS_NAME))
                    .and_then(|b| {
                        b.serve_at(
                            PATH,
                            RootIface {
                                cmd: cmd_tx.clone(),
                            },
                        )
                    })
                    .and_then(|b| {
                        b.serve_at(
                            PATH,
                            PlayerIface {
                                state: shared_bg.clone(),
                                cmd: cmd_tx,
                            },
                        )
                    })
                    .and_then(|b| b.build());
                let Ok(conn) = conn else {
                    return;
                };
                let iface_ref = conn.object_server().interface::<_, PlayerIface>(PATH).ok();
                let mut prev = MprisState::default();
                for next in state_rx {
                    let meta_changed = prev.track_id != next.track_id
                        || prev.title != next.title
                        || prev.artist != next.artist
                        || prev.album != next.album
                        || prev.art_url != next.art_url
                        || prev.length_us != next.length_us;
                    let status_changed = prev.status != next.status;
                    let vol_changed = (prev.volume - next.volume).abs() > 0.005;
                    let shuffle_changed = prev.shuffle != next.shuffle;
                    let loop_changed = prev.loop_status != next.loop_status;
                    if let Ok(mut w) = shared_bg.write() {
                        *w = next.clone();
                    }
                    if let Some(ir) = &iface_ref {
                        let em = ir.signal_emitter();
                        let iface = ir.get();
                        if status_changed {
                            let _ = zbus::block_on(iface.playback_status_changed(em));
                        }
                        if meta_changed {
                            let _ = zbus::block_on(iface.metadata_changed(em));
                        }
                        if vol_changed {
                            let _ = zbus::block_on(iface.volume_changed(em));
                        }
                        if shuffle_changed {
                            let _ = zbus::block_on(iface.shuffle_changed(em));
                        }
                        if loop_changed {
                            let _ = zbus::block_on(iface.loop_status_changed(em));
                        }
                    }
                    prev = next;
                }
            });

            self.tx = Some(state_tx);
            self.rx = Some(cmd_rx);
        }

        pub fn sync(&mut self, deck: &Deck) {
            if !self.started {
                if !deck.live {
                    return;
                }
                self.start();
            }
            let Some(_) = self.tx else {
                return;
            };
            // Compare borrowed fields first so steady frames allocate zero Strings.
            let (
                status,
                track_id,
                length_us,
                position_us,
                volume,
                shuffle,
                loop_status,
                can_go_next,
            ) = if !deck.live {
                ("Stopped", "", 0i64, 0i64, 0.8f64, false, "None", false)
            } else {
                let now = deck.now();
                let status = match deck.sound.state {
                    State::Playing => "Playing",
                    State::Paused | State::Loading => "Paused",
                    _ => "Stopped",
                };
                let dur_secs = if deck.sound.duration > 0. {
                    deck.sound.duration
                } else {
                    now.and_then(|t| t.duration_secs)
                        .map(f64::from)
                        .unwrap_or(0.)
                };
                let loop_status = match deck.repeat {
                    Repeat::Off => "None",
                    Repeat::All => "Playlist",
                    Repeat::One => "Track",
                };
                (
                    status,
                    now.map(|t| t.video_id.as_str()).unwrap_or(""),
                    (dur_secs * 1_000_000.0).round() as i64,
                    (deck.sound.elapsed.max(0.) * 1_000_000.0).round() as i64,
                    if deck.sound.muted {
                        0.0
                    } else {
                        (deck.sound.volume.clamp(0, 100) as f64) / 100.0
                    },
                    deck.shuffle,
                    loop_status,
                    !deck.queue.tracks.is_empty(),
                )
            };
            let pos_moved = (position_us - self.last.position_us).abs() >= 500_000;
            let other_changed = status != self.last.status
                || track_id != self.last.track_id
                || length_us != self.last.length_us
                || (volume - self.last.volume).abs() > 0.005
                || shuffle != self.last.shuffle
                || loop_status != self.last.loop_status
                || can_go_next != self.last.can_go_next
                || deck.live != self.last.can_control;
            if other_changed || pos_moved {
                let next = MprisState::from_deck(deck);
                if let Some(tx) = &self.tx {
                    if tx.send(next.clone()).is_err() {
                        self.tx = None;
                    }
                }
                self.last = next;
            }
        }

        pub fn try_recv(&self) -> Option<MprisCmd> {
            self.rx.as_ref()?.try_recv().ok()
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    pub struct Mpris;
    impl Mpris {
        pub fn new() -> Self {
            Self
        }
        pub fn sync(&mut self, _deck: &Deck) {}
        pub fn try_recv(&self) -> Option<MprisCmd> {
            None
        }
    }
}

pub use imp::Mpris;
