mod audio;
mod deck;
mod discord;
mod editor;
mod lyric_view;
mod lyrics;
mod media;
mod mpris;
mod music;
mod screen;
mod sleeve;
mod spectrum;
mod state;

use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
};
use deck::Deck;
use discord::DiscordRpc;
use media::Media;
use mpris::Mpris;
use ratatui::layout::Rect;
use screen::{Action, Hit};
use sleeve::DiscHit;
use std::{
    env,
    io::{self, IsTerminal},
    time::{Duration, Instant},
};

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        let _ = ratatui::try_restore();
    }
}

#[cfg(unix)]
mod signal {
    use std::{
        io,
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    static STOP: AtomicBool = AtomicBool::new(false);
    static RESIZED: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_stop(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }

    extern "C" fn handle_winch(_: libc::c_int) {
        RESIZED.store(true, Ordering::Relaxed);
    }

    pub fn install() {
        unsafe {
            let mut stop_act: libc::sigaction = std::mem::zeroed();
            stop_act.sa_sigaction = (handle_stop as *const ()).addr();
            libc::sigemptyset(&mut stop_act.sa_mask);
            stop_act.sa_flags = 0;
            for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
                libc::sigaction(sig, &stop_act, std::ptr::null_mut());
            }

            let mut winch_act: libc::sigaction = std::mem::zeroed();
            winch_act.sa_sigaction = (handle_winch as *const ()).addr();
            libc::sigemptyset(&mut winch_act.sa_mask);
            winch_act.sa_flags = 0;
            libc::sigaction(libc::SIGWINCH, &winch_act, std::ptr::null_mut());
        }
    }

    pub fn requested() -> bool {
        STOP.load(Ordering::Relaxed)
    }

    pub fn take_resized() -> bool {
        RESIZED.swap(false, Ordering::Relaxed)
    }

    pub enum Wait {
        Ready,
        Timeout,
        Resized,
        Closed,
    }

    /// Guard against crossterm 0.28's infinite-spin bug on PTY POLLHUP/EIO:
    /// inspect STDIN_FILENO via libc::poll before ever calling crossterm::event::poll.
    pub fn wait_input(timeout: Duration) -> Wait {
        if requested() {
            return Wait::Closed;
        }
        if take_resized() {
            return Wait::Resized;
        }
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if requested() {
            return Wait::Closed;
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                if take_resized() {
                    Wait::Resized
                } else {
                    Wait::Timeout
                }
            } else {
                Wait::Closed
            };
        }
        if rc == 0 {
            return if take_resized() {
                Wait::Resized
            } else {
                Wait::Timeout
            };
        }
        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Wait::Closed;
        }
        if pfd.revents & libc::POLLIN != 0 {
            Wait::Ready
        } else {
            Wait::Timeout
        }
    }
}

#[cfg(not(unix))]
mod signal {
    use std::time::Duration;

    pub enum Wait {
        Ready,
        Timeout,
        #[allow(dead_code)]
        Resized,
        Closed,
    }

    pub fn install() {}
    pub fn requested() -> bool {
        false
    }
    pub fn wait_input(timeout: Duration) -> Wait {
        match crossterm::event::poll(timeout) {
            Ok(true) => Wait::Ready,
            Ok(false) => Wait::Timeout,
            Err(_) => Wait::Closed,
        }
    }
}

fn vol_fraction(bar: Rect, col: u16) -> f64 {
    let span = bar.width.saturating_sub(1).max(1) as f64;
    (col.saturating_sub(bar.x) as f64 / span).clamp(0.0, 1.0)
}

fn over_volume(hits: &[Hit], col: u16, row: u16) -> bool {
    let pos = (col, row).into();
    hits.iter().rev().any(|h| {
        h.area.contains(pos)
            && matches!(
                h.action,
                Action::VolBar | Action::VolMute | Action::VolDown | Action::VolUp
            )
    })
}

fn handle_mouse(
    deck: &mut Deck,
    hits: &[Hit],
    disc_hit: DiscHit,
    vol_drag: &mut Option<Rect>,
    mouse: MouseEvent,
) -> bool {
    match mouse.kind {
        MouseEventKind::Moved => deck.disc_hover(mouse.column, mouse.row, disc_hit),
        MouseEventKind::Drag(MouseButton::Left) => {
            if let Some(bar) = *vol_drag {
                deck.set_volume_fraction(vol_fraction(bar, mouse.column));
                true
            } else {
                deck.disc_drag(mouse.column, mouse.row)
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if vol_drag.take().is_some() {
                true
            } else {
                deck.disc_up()
            }
        }
        MouseEventKind::Down(MouseButton::Right) => {
            deck.disc_down(mouse.column, mouse.row, true, disc_hit)
        }
        MouseEventKind::ScrollUp => {
            if over_volume(hits, mouse.column, mouse.row) {
                deck.volume(5);
            } else {
                deck.scroll(if deck.lyrics_open || deck.zen { -3 } else { -1 });
            }
            true
        }
        MouseEventKind::ScrollDown => {
            if over_volume(hits, mouse.column, mouse.row) {
                deck.volume(-5);
            } else {
                deck.scroll(if deck.lyrics_open || deck.zen { 3 } else { 1 });
            }
            true
        }
        MouseEventKind::Down(MouseButton::Left) => {
            *vol_drag = None;
            if deck.disc_down(mouse.column, mouse.row, false, disc_hit) {
                return true;
            }
            let pos = (mouse.column, mouse.row).into();
            let Some(hit) = hits.iter().rev().find(|h| h.area.contains(pos)) else {
                return false;
            };
            match hit.action {
                Action::Library => deck.open_library(),
                Action::Albums => deck.open_albums(),
                Action::Playlists => deck.open_playlists(),
                Action::Queue => deck.open_queue(),
                Action::Lyrics => deck.toggle_lyrics(),
                Action::Zen => deck.toggle_zen(),
                Action::Help => deck.toggle_help(),
                Action::Settings => deck.toggle_settings(),
                Action::Setting(idx, dir) => deck.click_setting(idx, dir),
                Action::Back => deck.back(),
                Action::Search(scope) => deck.open_search(scope),
                Action::Item(i) => deck.click_item(i),
                Action::SeekLyric(ms) => deck.seek_lyric(ms),
                Action::PlayPause => deck.toggle_play(),
                Action::Prev => deck.step_track(-1),
                Action::Next => deck.step_track(1),
                Action::SeekBar => {
                    let span = hit.area.width.saturating_sub(1).max(1) as f64;
                    let frac =
                        (mouse.column.saturating_sub(hit.area.x) as f64 / span).clamp(0., 1.);
                    deck.seek_fraction(frac);
                }
                Action::VolDown => deck.volume(-5),
                Action::VolUp => deck.volume(5),
                Action::VolMute => deck.toggle_mute(),
                Action::VolBar => {
                    *vol_drag = Some(hit.area);
                    deck.set_volume_fraction(vol_fraction(hit.area, mouse.column));
                }
                Action::ToggleLike => deck.toggle_like(),
                Action::ToggleShuffle => deck.toggle_shuffle(),
                Action::CycleRepeat => deck.cycle_repeat(),
                Action::ToggleAutoplay => deck.toggle_autoplay(),
                Action::SetLyricMode(mode) => deck.set_lyric_mode(mode),
                Action::CycleLyricMode => deck.cycle_lyric_mode(),
                Action::SetCodeLang(lang) => deck.set_code_lang(lang),
                Action::CycleCodeLang => deck.cycle_code_lang(),
                Action::Retry => deck.trigger_retry(),
                Action::SignInBrowser => deck.sign_in_browser(),
                Action::PasteCookie => deck.open_cookie_input(),
                Action::SignInOAuth => deck.sign_in_oauth(),
                Action::ImportClient => deck.open_client_input(),
                Action::OpenVerifyUrl => deck.open_verify_url(),
                Action::CancelAuth => deck.cancel_auth(),
            }
            true
        }
        _ => false,
    }
}

fn handle_cli() -> Result<bool, io::Error> {
    let mut args = env::args().skip(1);
    let Some(arg) = args.next() else {
        return Ok(false);
    };
    match arg.as_str() {
        "-h" | "--help" => {
            println!(
                "Reloc {} — Monochrome ASCII YouTube Music player\n\n\
                 Usage:\n  reloc            Open Reloc in your terminal\n  reloc --version  Show version\n  reloc --help     Show this help\n\n\
                 Shortcuts: / Search, 1 Library, 2 Albums, 3 Playlists, 4 Queue, 5/Y Lyrics, 6/, Settings, T Lyric style, E Code lang, Z Zen, V Art, S Shuffle, O Repeat, U Autoplay, H Like, + / - Volume, X / 0 Mute, [ / ] Sync offset, Q Quit.",
                env!("CARGO_PKG_VERSION")
            );
            Ok(true)
        }
        "-V" | "--version" => {
            println!("reloc {}", env!("CARGO_PKG_VERSION"));
            Ok(true)
        }
        other => Err(io::Error::other(format!(
            "Unknown argument: {other}. Run `reloc` with no arguments or `reloc --help`."
        ))),
    }
}

fn main() -> io::Result<()> {
    if handle_cli()? {
        return Ok(());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("Reloc requires an interactive terminal."));
    }
    signal::install();
    let mut terminal = ratatui::init();
    let _guard = TerminalGuard;
    let _ = execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste);

    let mut deck = Deck::new();
    let mut media = Media::new();
    let mut mpris = Mpris::new();
    let mut discord = DiscordRpc::new();
    let mut hits = Vec::new();
    let mut disc_hit = DiscHit::default();
    let mut vol_drag: Option<Rect> = None;
    let mut next = Instant::now();
    let mut dirty = true;

    loop {
        if signal::requested() {
            break;
        }
        let mut mpris_quit = false;
        while let Some(cmd) = mpris.try_recv() {
            dirty = true;
            if deck.apply_mpris(cmd) {
                mpris_quit = true;
                break;
            }
        }
        if mpris_quit {
            break;
        }
        if dirty || Instant::now() >= next {
            deck.update();
            mpris.sync(&deck);
            discord.sync(&deck);
            let width = terminal.size().map(|s| s.width).unwrap_or(80);
            media.sync(&deck, width);
            if terminal
                .draw(|f| screen::draw(f, &deck, &media, &mut hits, &mut disc_hit))
                .is_err()
            {
                break;
            }
            next = Instant::now() + Duration::from_millis(deck.tick_interval_ms());
            dirty = false;
        }
        let wait = next.saturating_duration_since(Instant::now());
        match signal::wait_input(wait) {
            signal::Wait::Closed => break,
            signal::Wait::Resized => dirty = true,
            signal::Wait::Timeout => (),
            signal::Wait::Ready => {
                let mut quit = false;
                while !signal::requested() {
                    match event::poll(Duration::ZERO) {
                        Ok(true) => match event::read() {
                            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                                if deck.key(key) {
                                    quit = true;
                                    break;
                                }
                                dirty = true;
                            }
                            Ok(Event::Mouse(mouse)) => {
                                if handle_mouse(&mut deck, &hits, disc_hit, &mut vol_drag, mouse) {
                                    dirty = true;
                                }
                            }
                            Ok(Event::Paste(text)) => {
                                deck.paste(&text);
                                dirty = true;
                            }
                            Ok(Event::Resize(..)) => dirty = true,
                            Ok(_) => (),
                            Err(_) => {
                                quit = true;
                                break;
                            }
                        },
                        Ok(false) => break,
                        Err(_) => {
                            quit = true;
                            break;
                        }
                    }
                    if matches!(signal::wait_input(Duration::ZERO), signal::Wait::Closed) {
                        quit = true;
                        break;
                    }
                }
                if quit {
                    break;
                }
            }
        }
    }
    drop(deck);
    drop(discord);
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    if ratatui::try_restore().is_err() {
        std::mem::forget(terminal);
    }
    Ok(())
}
