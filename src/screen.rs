use crate::{
    audio::State,
    deck::{Deck, Input, Page, SETTING_ITEMS, Scope},
    lyrics::{self, Cue, Lyrics},
    media::Media,
    sleeve,
    state::{CodeLang, LyricMode, Repeat},
};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// Pure darkroom monochrome palette: obsidian, charcoal, ash, silver, white.
const VOID: Color = Color::Rgb(6, 6, 6);
const SURFACE: Color = Color::Rgb(12, 12, 12);
const WELL: Color = Color::Rgb(20, 20, 20);
const HALO: Color = Color::Rgb(34, 34, 34);
const HAIRLINE: Color = Color::Rgb(36, 36, 36);
const EDGE_HI: Color = Color::Rgb(168, 168, 168);
const ASH: Color = Color::Rgb(78, 78, 78);
const DIM: Color = Color::Rgb(132, 132, 132);
const SILVER: Color = Color::Rgb(192, 192, 192);
const INK: Color = Color::Rgb(238, 238, 238);
const WHITE: Color = Color::Rgb(255, 255, 255);
const SEL_BG: Color = Color::Rgb(236, 236, 236);

const SPINNER: [char; 4] = ['|', '/', '-', '\\'];
const EQ_BARS: [&str; 6] = ["..", ".:", ":#", ":=", ".:", ".."];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Library,
    Albums,
    Playlists,
    Queue,
    Lyrics,
    Zen,
    Help,
    Settings,
    Setting(usize, i8),
    Back,
    Search(Option<Scope>),
    Item(usize),
    SeekLyric(u64),
    PlayPause,
    Prev,
    Next,
    SeekBar,
    VolDown,
    VolUp,
    VolMute,
    VolBar,
    ToggleLike,
    ToggleShuffle,
    CycleRepeat,
    ToggleAutoplay,
    SetLyricMode(LyricMode),
    CycleLyricMode,
    SetCodeLang(CodeLang),
    CycleCodeLang,
    Retry,
    SignInBrowser,
    PasteCookie,
    SignInOAuth,
    ImportClient,
    OpenVerifyUrl,
    CancelAuth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub area: Rect,
    pub action: Action,
}

pub(crate) fn push_hit(hits: &mut Vec<Hit>, area: Rect, action: Action) {
    if !area.is_empty() {
        hits.push(Hit { area, action });
    }
}

fn fg(c: Color) -> Style {
    Style::default().fg(c)
}

fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

fn pill_active() -> Style {
    bold(VOID).bg(WHITE)
}

fn pill_subtle() -> Style {
    fg(SILVER).bg(WELL)
}

fn hline(f: &mut Frame, area: Rect) {
    if area.is_empty() {
        return;
    }
    f.render_widget(
        Paragraph::new("─".repeat(area.width as usize)).style(fg(HAIRLINE).bg(VOID)),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

fn vline(f: &mut Frame, area: Rect) {
    if area.is_empty() {
        return;
    }
    let buf = f.buffer_mut();
    for y in area.y..area.bottom() {
        buf[(area.x, y)]
            .set_symbol("│")
            .set_fg(HAIRLINE)
            .set_bg(VOID);
    }
}

fn clock(seconds: f64) -> String {
    let s = seconds.max(0.) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn format_secs(secs: Option<u32>) -> String {
    match secs {
        Some(s) if s > 0 => format!("{}:{:02}", s / 60, s % 60),
        _ => "—".into(),
    }
}

pub(crate) fn clip(s: &str, max_cells: usize) -> String {
    if max_cells == 0 {
        return String::new();
    }
    if s.width() <= max_cells {
        return s.to_owned();
    }
    if max_cells <= 2 {
        return ".".repeat(max_cells);
    }
    let limit = max_cells - 1;
    let mut out = String::new();
    let mut used = 0;
    for g in s.graphemes(true) {
        let w = g.width();
        if used + w > limit {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('…');
    out
}

pub(crate) fn wrap_lines(text: &str, max_cells: usize) -> Vec<String> {
    if max_cells == 0 {
        return Vec::new();
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut width = 0usize;
    for word in trimmed.split_whitespace() {
        let ww = word.width();
        if width == 0 {
            if ww <= max_cells {
                current.push_str(word);
                width = ww;
            } else {
                for g in word.graphemes(true) {
                    let gw = g.width();
                    if width + gw > max_cells && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        width = 0;
                    }
                    current.push_str(g);
                    width += gw;
                }
            }
        } else if width + 1 + ww <= max_cells {
            current.push(' ');
            current.push_str(word);
            width += 1 + ww;
        } else {
            lines.push(std::mem::take(&mut current));
            if ww <= max_cells {
                current.push_str(word);
                width = ww;
            } else {
                width = 0;
                for g in word.graphemes(true) {
                    let gw = g.width();
                    if width + gw > max_cells && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        width = 0;
                    }
                    current.push_str(g);
                    width += gw;
                }
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Subtle per-grapheme monochrome light sweep on selection or active title.
fn kinetic_spans(
    text: &str,
    age: usize,
    frame: usize,
    motion: bool,
    inverted: bool,
    shimmer: bool,
) -> Vec<Span<'static>> {
    let gs: Vec<&str> = text.graphemes(true).collect();
    if gs.is_empty() {
        return Vec::new();
    }
    if !motion {
        let style = if inverted {
            bold(VOID).bg(SEL_BG)
        } else {
            bold(INK)
        };
        return vec![Span::styled(text.to_owned(), style)];
    }
    let len = gs.len();
    let reveal_active = age <= len.min(20) + 5;
    let lead = age as isize * 2;
    let sheen = ((frame % 84) as isize) - 14;
    let mut spans = Vec::with_capacity(len);
    for (i, g) in gs.into_iter().enumerate() {
        let idx = i as isize;
        let style = if inverted {
            if reveal_active {
                let d = idx - lead;
                if d > 2 {
                    fg(Color::Rgb(118, 118, 118)).bg(SEL_BG)
                } else if d >= -1 {
                    bold(VOID).bg(WHITE)
                } else {
                    bold(VOID).bg(SEL_BG)
                }
            } else if shimmer && (idx - sheen).abs() <= 1 {
                bold(VOID).bg(WHITE)
            } else {
                bold(VOID).bg(SEL_BG)
            }
        } else if reveal_active {
            let d = idx - lead;
            if d > 2 {
                fg(DIM)
            } else if d >= -1 {
                bold(WHITE)
            } else {
                bold(INK)
            }
        } else if shimmer {
            let d = (idx - sheen).abs();
            if d == 0 {
                bold(WHITE)
            } else if d <= 2 {
                bold(INK)
            } else {
                fg(SILVER)
            }
        } else {
            bold(INK)
        };
        spans.push(Span::styled(g.to_owned(), style));
    }
    spans
}

/// Liquid per-grapheme Gaussian monochrome illumination for the active synced lyric line.
/// Driven strictly by real LRC timestamps and mpv elapsed time (+ user sync offset).
#[allow(clippy::too_many_arguments)]
fn active_lyric_spans(
    text: &str,
    char_offset: usize,
    total_chars: usize,
    elapsed_ms: u64,
    cue_ms: u64,
    next_ms: u64,
    energy: f32,
    motion: bool,
    playing: bool,
) -> Vec<Span<'static>> {
    let gs: Vec<&str> = text.graphemes(true).collect();
    if gs.is_empty() {
        return Vec::new();
    }
    if !motion || !playing {
        return vec![Span::styled(text.to_owned(), bold(WHITE))];
    }
    let total = total_chars.max(gs.len()).max(1) as f64;
    let since = elapsed_ms.saturating_sub(cue_ms) as f64;
    let span_ms = next_ms.saturating_sub(cue_ms).clamp(1100, 14000) as f64;
    let entry_frac = (since / 360.0).clamp(0.0, 1.0);
    // Ease-out cubic reveal sweep when a new lyric line enters.
    let entry_ease = 1.0 - (1.0 - entry_frac).powi(3);
    let entry_pos = entry_ease * (total + 3.5);
    let progress = (since / (span_ms * 0.88)).clamp(0.0, 1.0);
    let crest = progress * total;
    let glow_boost = f64::from(energy.clamp(0.0, 1.0)) * 12.0;

    let mut spans = Vec::with_capacity(gs.len());
    for (i, g) in gs.into_iter().enumerate() {
        let x = (char_offset + i) as f64;
        let style = if entry_frac < 1.0 && x > entry_pos {
            let trail = ((x - entry_pos) / 4.0).clamp(0.0, 1.0);
            let lum = (168.0 - trail * 64.0).round() as u8;
            fg(Color::Rgb(lum, lum, lum))
        } else if entry_frac < 1.0 && (x - entry_pos).abs() <= 1.6 {
            bold(WHITE).bg(HALO)
        } else {
            let d = x - crest;
            let gauss = (-d * d / 5.5).exp();
            if progress < 0.995 && d.abs() <= 2.3 {
                // Soft 3-step grayscale ambient halo around the live singing crest (no underline).
                let bg = if gauss > 0.72 {
                    let v = (42.0 + glow_boost).min(58.0).round() as u8;
                    Color::Rgb(v, v, v)
                } else if gauss > 0.42 {
                    HALO
                } else {
                    Color::Rgb(16, 16, 16)
                };
                bold(WHITE).bg(bg)
            } else if d < 0.0 {
                let lum = (238.0 + gauss * 17.0).min(255.0).round() as u8;
                bold(Color::Rgb(lum, lum, lum))
            } else {
                // Smooth cosine/Gaussian falloff ahead of the crest for high legibility.
                let lum = (164.0 + gauss * 91.0).min(255.0).round() as u8;
                bold(Color::Rgb(lum, lum, lum))
            }
        };
        spans.push(Span::styled(g.to_owned(), style));
    }
    spans
}

/// Breathing monochrome orbs for lyric intros and instrumental interludes.
pub(crate) fn interlude_orb_spans(
    frame: usize,
    until_next_ms: Option<u64>,
    energy: f32,
    motion: bool,
) -> Vec<Span<'static>> {
    let t = (frame % 4096) as f32 * 0.16;
    let countdown = until_next_ms.filter(|&ms| ms <= 3000 && ms > 0);
    let mut spans = Vec::with_capacity(5);
    for i in 0..3 {
        if i > 0 {
            spans.push(Span::styled("  ", fg(ASH)));
        }
        let wave = if motion {
            ((t - i as f32 * 0.85).sin() * 0.5 + 0.5).powi(2)
        } else if i == 1 {
            0.9
        } else {
            0.25
        };
        let lit_by_count = countdown.is_some_and(|ms| {
            let passed = 3000 - ms;
            passed >= (i as u64) * 900
        });
        let level = if lit_by_count {
            (0.85 + energy * 0.15).min(1.0)
        } else {
            (wave * 0.78 + energy * 0.28).clamp(0.0, 1.0)
        };
        let glyph = if level > 0.62 {
            "●"
        } else if level > 0.30 {
            "○"
        } else {
            "·"
        };
        let lum = (68.0 + level * 187.0).min(255.0).round() as u8;
        let st = if level > 0.68 {
            bold(Color::Rgb(lum, lum, lum))
        } else {
            fg(Color::Rgb(lum, lum, lum))
        };
        spans.push(Span::styled(glyph, st));
    }
    spans
}

/// Delicate centered monochrome progress hairline beneath the active synced lyric cue.
pub(crate) fn lyric_cue_hairline(
    width: usize,
    elapsed_ms: u64,
    cue_ms: u64,
    next_ms: u64,
    energy: f32,
) -> Line<'static> {
    let w = width.clamp(10, 34);
    let span_ms = next_ms.saturating_sub(cue_ms).clamp(1100, 14000) as f64;
    let p = (elapsed_ms.saturating_sub(cue_ms) as f64 / span_ms).clamp(0.0, 1.0);
    let pos = (p * (w.saturating_sub(1)) as f64).round() as usize;
    let bead_lum = (205.0 + energy * 50.0).min(255.0).round() as u8;
    let fill_lum = (118.0 + energy * 34.0).min(168.0).round() as u8;
    Line::from(vec![
        Span::styled(
            "─".repeat(pos),
            fg(Color::Rgb(fill_lum, fill_lum, fill_lum)),
        ),
        Span::styled("•", bold(Color::Rgb(bead_lum, bead_lum, bead_lum))),
        Span::styled(
            "─".repeat(w.saturating_sub(pos + 1)),
            fg(Color::Rgb(30, 30, 30)),
        ),
    ])
}

fn effective_lyric_ms(d: &Deck) -> u64 {
    let raw = (d.sound.elapsed * 1000.).round() as i64;
    (raw + d.lyric_offset_ms()).max(0) as u64
}

fn draw_header(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    f.render_widget(Block::default().style(Style::default().bg(VOID)), area);
    let mut x = area.x + 1;

    let brand = " RELOC ";
    let bw = (brand.width() as u16).min(area.width.saturating_sub(1));
    f.render_widget(
        Paragraph::new(brand).style(pill_active()),
        Rect::new(x, area.y, bw, 1),
    );
    x += bw + 2;

    if !d.live {
        let rem = area.right().saturating_sub(x + 1);
        if rem > 0 {
            f.render_widget(
                Paragraph::new(clip("YouTube Music", rem as usize)).style(fg(DIM).bg(VOID)),
                Rect::new(x, area.y, rem, 1),
            );
        }
        return;
    }

    let upcoming = d.queue.upcoming_count();
    let queue_lbl = if upcoming == 0 {
        "Queue".to_owned()
    } else {
        format!("Queue ({upcoming})")
    };
    let tabs: [(&str, bool, Action); 5] = [
        (
            "Library",
            !d.lyrics_open
                && !d.help
                && !d.settings
                && matches!(d.page, Page::Library | Page::Search),
            Action::Library,
        ),
        (
            "Albums",
            !d.lyrics_open
                && !d.help
                && !d.settings
                && matches!(d.page, Page::Albums | Page::Release),
            Action::Albums,
        ),
        (
            "Playlists",
            !d.lyrics_open
                && !d.help
                && !d.settings
                && matches!(d.page, Page::Playlists | Page::Playlist),
            Action::Playlists,
        ),
        (
            queue_lbl.as_str(),
            !d.lyrics_open && !d.help && !d.settings && d.page == Page::Queue,
            Action::Queue,
        ),
        (
            "Lyrics",
            d.lyrics_open && !d.help && !d.settings,
            Action::Lyrics,
        ),
    ];

    for (label, active, action) in tabs {
        let text = format!(" {label} ");
        let tw = text.width() as u16;
        if x + tw + 9 > area.right() {
            break;
        }
        let rect = Rect::new(x, area.y, tw, 1);
        let style = if active {
            bold(WHITE).bg(WELL)
        } else {
            fg(DIM).bg(VOID)
        };
        f.render_widget(Paragraph::new(text).style(style), rect);
        push_hit(hits, rect, action);
        x += tw + 1;
    }

    // Minimal `Zen` + `Settings` + `?` triggers on the far right.
    let help_w = 3u16;
    let set_label = if area.width >= 94 {
        " Settings "
    } else {
        " Set "
    };
    let set_w = set_label.width() as u16;
    let zen_w = 5u16;
    if area.right() > x + help_w + 1 {
        let hr = Rect::new(area.right() - help_w - 1, area.y, help_w, 1);
        let hstyle = if d.help {
            pill_active()
        } else {
            fg(ASH).bg(VOID)
        };
        f.render_widget(Paragraph::new(" ? ").style(hstyle), hr);
        push_hit(hits, hr, Action::Help);
        let mut right_edge = hr.x;

        if right_edge > x + set_w + 1 {
            let sr = Rect::new(right_edge - set_w - 1, area.y, set_w, 1);
            let sstyle = if d.settings {
                pill_active()
            } else {
                fg(ASH).bg(VOID)
            };
            f.render_widget(Paragraph::new(set_label).style(sstyle), sr);
            push_hit(hits, sr, Action::Settings);
            right_edge = sr.x;
        }

        if right_edge > x + zen_w + 1 {
            let zr = Rect::new(right_edge - zen_w - 1, area.y, zen_w, 1);
            f.render_widget(Paragraph::new(" Zen ").style(fg(ASH).bg(VOID)), zr);
            push_hit(hits, zr, Action::Zen);
        }
    }
}

fn draw_search_bar(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    if area.is_empty() {
        return;
    }
    let active = d.input == Some(Input::Search);
    let bg = if active { WELL } else { SURFACE };
    let bar = Rect::new(area.x, area.y, area.width, 1);
    f.render_widget(Block::default().style(Style::default().bg(bg)), bar);

    let show_scopes = bar.width >= 34;
    let right_reserved = if show_scopes { 17u16 } else { 1 };

    let prefix = "  /  ";
    let pw = prefix.width() as u16;
    let field_w = bar.width.saturating_sub(pw + right_reserved);

    let hit_field = Rect::new(bar.x, bar.y, bar.width.saturating_sub(right_reserved), 1);
    push_hit(hits, hit_field, Action::Search(None));

    f.render_widget(
        Paragraph::new(prefix).style(if active {
            bold(WHITE).bg(bg)
        } else {
            fg(DIM).bg(bg)
        }),
        Rect::new(bar.x, bar.y, pw.min(bar.width), 1),
    );

    if field_w > 0 {
        let field = Rect::new(bar.x + pw, bar.y, field_w, 1);
        if active {
            let (visible, caret) = d.editor.window(field_w);
            f.render_widget(
                Paragraph::new(clip(visible, field_w as usize)).style(bold(WHITE).bg(bg)),
                field,
            );
            f.set_cursor_position((field.x + caret.min(field_w.saturating_sub(1)), field.y));
        } else {
            let shown = match d.page {
                Page::Search if !d.query.is_empty() => Some(d.query.as_str()),
                Page::Albums => d.album_query.as_deref(),
                _ => None,
            };
            let (text, style) = match shown {
                Some(q) => (clip(q, field_w as usize), fg(INK).bg(bg)),
                None => (
                    clip("Search songs or albums...", field_w as usize),
                    fg(ASH).bg(bg),
                ),
            };
            f.render_widget(Paragraph::new(text).style(style), field);
        }
    }

    if show_scopes {
        let songs_active = if active {
            d.scope == Scope::Songs
        } else {
            !matches!(d.page, Page::Albums | Page::Release)
        };
        let sx = bar.right().saturating_sub(16);
        let songs_r = Rect::new(sx, bar.y, 7, 1);
        let albums_r = Rect::new(sx + 8, bar.y, 8, 1);
        f.render_widget(
            Paragraph::new(" Songs ").style(if songs_active {
                pill_active()
            } else {
                fg(DIM).bg(bg)
            }),
            songs_r,
        );
        f.render_widget(
            Paragraph::new(" Albums ").style(if !songs_active {
                pill_active()
            } else {
                fg(DIM).bg(bg)
            }),
            albums_r,
        );
        push_hit(hits, songs_r, Action::Search(Some(Scope::Songs)));
        push_hit(hits, albums_r, Action::Search(Some(Scope::Albums)));
    }

    if area.height >= 2 {
        hline(f, Rect::new(area.x, area.y + 1, area.width, 1));
    }
}

fn draw_gate(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    let show_logo = area.height >= 16 && area.width >= 50;
    let logo_h = if show_logo { 9 } else { 0 };
    let div_h = u16::from(show_logo);
    let sections = Layout::vertical([
        Constraint::Length(logo_h),
        Constraint::Length(div_h),
        Constraint::Min(6),
    ])
    .split(area);

    if show_logo {
        let logo_pad = Rect::new(
            sections[0].x,
            sections[0].y + 1,
            sections[0].width,
            sections[0].height.saturating_sub(2),
        );
        sleeve::draw_logo_3d(f, logo_pad, d.frame);
        hline(f, sections[1]);
    }

    let body = sections[2];
    let split = body.width >= 78 && body.height >= 10;
    let (stage_area, div_area, gate_area) = if split {
        let cols = Layout::horizontal([
            Constraint::Percentage(48),
            Constraint::Length(1),
            Constraint::Percentage(52),
        ])
        .split(body);
        (Some(cols[0]), Some(cols[1]), cols[2])
    } else {
        (None, None, body)
    };

    if let Some(sa) = stage_area {
        let pad = Rect::new(
            sa.x + 2,
            sa.y + 1,
            sa.width.saturating_sub(4),
            sa.height.saturating_sub(2),
        );
        sleeve::draw_turntable_3d(f, pad, d.frame, d.motion);
    }
    if let Some(da) = div_area {
        vline(f, da);
    }

    let pad_x = if gate_area.width >= 44 { 4 } else { 2 };
    let pad_y = if gate_area.height >= 14 { 2 } else { 1 };
    let pad = Rect::new(
        gate_area.x + pad_x,
        gate_area.y + pad_y,
        gate_area.width.saturating_sub(pad_x * 2),
        gate_area.height.saturating_sub(pad_y),
    );
    if pad.is_empty() {
        return;
    }

    let mut lines = Vec::new();
    let mut row_cursor = pad.y;
    if let Some((url, code)) = &d.code {
        lines.push(Line::styled("Google Device Verification", bold(WHITE)));
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("Code   ", fg(DIM)),
            Span::styled(format!(" {code} "), pill_active()),
        ]));
        lines.push(Line::default());
        lines.push(Line::styled(url.as_str(), fg(SILVER)));
        lines.push(Line::default());
        let btn_y = pad.y + lines.len() as u16;
        if btn_y < pad.bottom() {
            let open_w = 17u16.min(pad.width);
            push_hit(
                hits,
                Rect::new(pad.x, btn_y, open_w, 1),
                Action::OpenVerifyUrl,
            );
            if pad.width > 19 {
                let cancel_w = 12u16.min(pad.width - 19);
                push_hit(
                    hits,
                    Rect::new(pad.x + 19, btn_y, cancel_w, 1),
                    Action::CancelAuth,
                );
            }
        }
        lines.push(Line::from(vec![
            Span::styled(" B ", pill_subtle()),
            Span::styled(" Open browser   ", fg(SILVER)),
            Span::styled(" Esc ", pill_subtle()),
            Span::styled(" Cancel", fg(SILVER)),
        ]));
    } else {
        lines.push(Line::from(kinetic_spans(
            "Sign in to YouTube Music",
            d.frame,
            d.frame,
            d.motion,
            false,
            true,
        )));
        lines.push(Line::styled("Direct login — no JSON needed.", fg(DIM)));
        lines.push(Line::default());
        row_cursor = pad.y + 3;
        if !d.busy {
            let browser_label = match d.browser_name.as_deref() {
                Some(name) => format!("  Sign in with {name}"),
                None => "  Sign in with browser".into(),
            };
            if row_cursor < pad.bottom() {
                let hit_w = (7 + browser_label.width() as u16).min(pad.width);
                push_hit(
                    hits,
                    Rect::new(pad.x, row_cursor, hit_w, 1),
                    Action::SignInBrowser,
                );
            }
            lines.push(Line::from(vec![
                Span::styled(" Enter ", pill_active()),
                Span::styled(browser_label, bold(INK)),
            ]));
            lines.push(Line::default());
            let cookie_y = row_cursor + 2;
            if cookie_y < pad.bottom() {
                push_hit(
                    hits,
                    Rect::new(pad.x, cookie_y, pad.width.min(34), 1),
                    Action::PasteCookie,
                );
            }
            lines.push(Line::from(vec![
                Span::styled("   C   ", pill_subtle()),
                Span::styled("  Paste cookie / cURL", fg(SILVER)),
                Span::styled("  (manual / SSH)", fg(ASH)),
            ]));
            if pad.height >= 9 {
                lines.push(Line::default());
                let legacy_y = row_cursor + 4;
                if legacy_y < pad.bottom() {
                    push_hit(
                        hits,
                        Rect::new(pad.x, legacy_y, pad.width.min(18), 1),
                        Action::SignInOAuth,
                    );
                    if pad.width > 20 {
                        push_hit(
                            hits,
                            Rect::new(pad.x + 20, legacy_y, (pad.width - 20).min(17), 1),
                            Action::ImportClient,
                        );
                    }
                }
                lines.push(Line::from(vec![
                    Span::styled(" O ", pill_subtle()),
                    Span::styled(" OAuth device    ", fg(DIM)),
                    Span::styled(" I ", pill_subtle()),
                    Span::styled(" Import JSON", fg(DIM)),
                ]));
            }
            if pad.height >= 12 {
                lines.push(Line::default());
                let note = match d.browser_name.as_deref() {
                    Some(name) => format!("Opens an isolated {name} window (wiped after sign-in)."),
                    None => "No supported browser found — set RELOC_BROWSER or press C.".into(),
                };
                lines.push(Line::styled(note, fg(ASH)));
            }
        } else {
            let spin = SPINNER[d.frame % 4];
            let label = if d.browser_auth {
                let who = d.browser_name.as_deref().unwrap_or("browser");
                format!("{spin} Waiting for Google sign-in in {who}...")
            } else {
                format!("{spin} Connecting...")
            };
            lines.push(Line::styled(label, bold(SILVER)));
            if d.browser_auth {
                lines.push(Line::default());
                let cancel_y = row_cursor + 2;
                if cancel_y < pad.bottom() {
                    push_hit(
                        hits,
                        Rect::new(pad.x, cancel_y, pad.width.min(14), 1),
                        Action::CancelAuth,
                    );
                }
                lines.push(Line::from(vec![
                    Span::styled(" Esc ", pill_subtle()),
                    Span::styled(" Cancel", fg(SILVER)),
                ]));
            }
        }
    }
    let _ = row_cursor;
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), pad);
}

fn draw_stage(
    f: &mut Frame,
    area: Rect,
    free_bounds: Rect,
    d: &Deck,
    m: &Media,
    hits: &mut Vec<Hit>,
    disc_hit: &mut sleeve::DiscHit,
) {
    if area.width < 12 || area.height < 6 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let focused_track = d.selected().or_else(|| d.now());
    let cover_url = d.focus_cover();
    let cover_state = m.cover(cover_url);
    let playing = d.sound.state == State::Playing;
    let loading_audio = d.sound.state == State::Loading;

    let (primary, secondary) = if d.page == Page::Playlists && !d.lyrics_open && !d.zen {
        if let Some(p) = d.playlists.get(d.cursor) {
            (p.title.as_str(), "")
        } else {
            ("", "")
        }
    } else if d.page == Page::Release && !d.lyrics_open && !d.zen {
        if let Some(t) = d.selected() {
            (t.title.as_str(), t.artist.as_str())
        } else if let Some(rel) = &d.release {
            (rel.title.as_str(), rel.artist.as_str())
        } else {
            ("", "")
        }
    } else if d.lyrics_open || d.zen {
        if let Some(t) = d.lyric_track() {
            (t.title.as_str(), t.artist.as_str())
        } else {
            ("", "")
        }
    } else if let Some(t) = focused_track {
        (t.title.as_str(), t.artist.as_str())
    } else {
        ("", "")
    };

    let spec_h = if inner.height >= 15 { 3 } else { 0 };
    let gap_h = u16::from(spec_h > 0 && inner.height >= 17);
    let caption_h = if inner.height >= 11 {
        4
    } else if inner.height >= 7 {
        2
    } else {
        0
    };
    let chunks = Layout::vertical([
        Constraint::Min(4),
        Constraint::Length(1),
        Constraint::Length(caption_h),
        Constraint::Length(gap_h),
        Constraint::Length(spec_h),
    ])
    .split(inner);

    // Paint caption and spectrum before stage art so a grabbed/pulled vinyl floats
    // smoothly over everything inside `free_bounds` with its cast drop shadow.
    if caption_h > 0 {
        let w = chunks[2].width as usize;
        let mut lines = Vec::new();
        if !primary.is_empty() {
            let age = d.frame.saturating_sub(d.entered_at);
            lines.push(Line::from(kinetic_spans(
                &clip(primary, w),
                age,
                d.frame,
                d.motion,
                false,
                playing && (d.lyrics_open || d.zen || d.page != Page::Playlists),
            )));
        }
        if d.page == Page::Playlists && !d.lyrics_open && !d.zen {
            if let Some(cnt) = d.playlists.get(d.cursor).and_then(|p| p.count) {
                lines.push(Line::styled(format!("{cnt} tracks"), fg(DIM)));
            }
        } else if !secondary.is_empty() {
            lines.push(Line::styled(clip(secondary, w), fg(DIM)));
        }

        if caption_h >= 4 && (d.lyrics_open || d.zen || d.page != Page::Playlists) {
            lines.push(Line::default());
            let live_lyric = if !d.lyrics_open && !d.zen {
                if let Some(Ok(Lyrics::Synced(cues))) = m.sheet(d) {
                    let pos_ms = effective_lyric_ms(d);
                    lyrics::active(cues, pos_ms)
                        .and_then(|i| cues.get(i))
                        .filter(|c| !c.text.is_empty())
                        .map(|c| clip(&c.text, w))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(line) = live_lyric {
                lines.push(Line::styled(line, fg(SILVER)));
            } else if let Some(alb) = d
                .lyric_track()
                .filter(|_| d.lyrics_open || d.zen)
                .or(focused_track)
                .and_then(|t| t.album.as_deref())
            {
                lines.push(Line::styled(clip(alb, w), fg(ASH)));
            } else if matches!(cover_state, Some(Err(_))) {
                lines.push(Line::styled("Artwork unavailable · R to retry", fg(ASH)));
                push_hit(hits, chunks[2], Action::Retry);
            }
        }
        f.render_widget(
            Paragraph::new(lines).alignment(Alignment::Center),
            chunks[2],
        );
    }

    if spec_h > 0 {
        sleeve::draw_spectrum_3d(
            f,
            chunks[4],
            d.frame,
            playing,
            loading_audio,
            d.bands.as_ref(),
        );
    }

    let cover_ok = match cover_state {
        Some(Ok(c)) => Some(c),
        _ => None,
    };
    let hit = sleeve::draw_stage_art_interactive(
        f,
        chunks[0],
        free_bounds,
        cover_ok,
        d.art_mode,
        d.vinyl_pose(),
        primary,
    );
    *disc_hit = hit;

    // Show quiet transient interaction badge only while hovering, grabbing, or seeking.
    let cue_line = if let Some(hud) = d.vinyl_hud() {
        let style = if d.is_disc_grabbed() {
            bold(WHITE).bg(WELL)
        } else {
            bold(SILVER).bg(VOID)
        };
        Some((format!(" {hud} "), style))
    } else if d.is_disc_hovering() {
        let msg = if hit.pullable {
            "Click +10s · Right -10s · Drag pull / spin"
        } else {
            "Click +10s · Right -10s · Drag to spin"
        };
        Some((msg.to_owned(), fg(ASH)))
    } else {
        None
    };
    if let Some((text, style)) = cue_line {
        let w = chunks[1].width as usize;
        f.render_widget(
            Paragraph::new(Line::styled(clip(&text, w), style)).alignment(Alignment::Center),
            chunks[1],
        );
    }
}

fn draw_playlists(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    let count_s = if d.playlists.is_empty() {
        String::new()
    } else {
        format!("{}", d.playlists.len())
    };
    let cw = count_s.width() as u16;
    f.render_widget(Paragraph::new("Playlists").style(bold(INK)), head);
    if cw > 0 && head.width > cw + 2 {
        f.render_widget(
            Paragraph::new(count_s)
                .alignment(Alignment::Right)
                .style(fg(ASH)),
            Rect::new(head.right() - cw, head.y, cw, 1),
        );
    }
    if inner.height < 3 {
        return;
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));
    let list_area = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);

    if d.loading {
        let spin = SPINNER[d.frame % 4];
        f.render_widget(
            Paragraph::new(format!("\n{spin} Loading playlists...")).style(fg(DIM)),
            list_area,
        );
        return;
    }
    if d.catalog_failed && d.playlists.is_empty() {
        let msg = vec![
            Line::default(),
            Line::styled("Could not load playlists.", bold(WHITE)),
            Line::styled("Press R to try again.", fg(DIM)),
        ];
        f.render_widget(Paragraph::new(msg), list_area);
        push_hit(hits, list_area, Action::Retry);
        return;
    }
    if d.playlists.is_empty() {
        f.render_widget(
            Paragraph::new("\nNo playlists found on this account.").style(fg(DIM)),
            list_area,
        );
        return;
    }

    let n = list_area.height as usize;
    let start = d
        .cursor
        .saturating_sub(n / 2)
        .min(d.playlists.len().saturating_sub(n));
    let age = d.frame.saturating_sub(d.entered_at);

    for (i, row_rect) in list_area.rows().enumerate() {
        let at = start + i;
        let Some(pl) = d.playlists.get(at) else { break };
        let sel = at == d.cursor;
        let row_bg = if sel { SEL_BG } else { VOID };
        let row_style = if sel {
            bold(VOID).bg(SEL_BG)
        } else {
            fg(SILVER).bg(VOID)
        };
        let prefix = format!(" {:02}  ", at + 1);
        let right = pl
            .count
            .map(|c| format!(" {c} tracks "))
            .unwrap_or_default();
        let rw = right.width();
        let tw = (row_rect.width as usize).saturating_sub(prefix.width() + rw + 1);
        let title_str = clip(&pl.title, tw);
        let pad = tw.saturating_sub(title_str.width());

        let mut spans = vec![Span::styled(
            prefix,
            if sel {
                bold(VOID).bg(SEL_BG)
            } else {
                fg(ASH).bg(VOID)
            },
        )];
        if sel {
            spans.extend(kinetic_spans(
                &title_str, age, d.frame, d.motion, true, false,
            ));
        } else {
            spans.push(Span::styled(title_str, fg(INK).bg(VOID)));
        }
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
        }
        if !right.is_empty() {
            spans.push(Span::styled(
                right,
                if sel {
                    fg(Color::Rgb(58, 58, 58)).bg(SEL_BG)
                } else {
                    fg(ASH).bg(VOID)
                },
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)).style(row_style), row_rect);
        push_hit(hits, row_rect, Action::Item(at));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_queue_row(
    f: &mut Frame,
    row_rect: Rect,
    d: &Deck,
    track: &crate::music::Track,
    cursor_idx: usize,
    lead: String,
    is_current: bool,
    dimmed: bool,
    age: usize,
    hits: &mut Vec<Hit>,
) {
    let sel = cursor_idx == d.cursor;
    let row_bg = if sel { SEL_BG } else { VOID };
    let row_style = if sel {
        bold(VOID).bg(SEL_BG)
    } else {
        fg(if dimmed { DIM } else { SILVER }).bg(VOID)
    };
    let liked_mark = if d.is_liked(&track.video_id) == Some(true) {
        "♥ "
    } else {
        ""
    };
    let dur = format_secs(track.duration_secs);
    let show_dur = row_rect.width >= 36;
    let dur_w = if show_dur { 7usize } else { 0 };
    let prefix = format!(" {lead}  ");
    let prefix_w = prefix.width() + liked_mark.width();
    let content_w = (row_rect.width as usize).saturating_sub(prefix_w + dur_w + 1);

    let show_artist = content_w >= 26 && !track.artist.is_empty();
    let (title_w, artist_w) = if show_artist {
        let tw = (content_w * 58 / 100).max(10);
        let aw = content_w.saturating_sub(tw + 3);
        (tw, aw)
    } else {
        (content_w, 0)
    };

    let title_str = clip(&track.title, title_w);
    let title_pad = title_w.saturating_sub(title_str.width());

    let mut spans = vec![Span::styled(
        prefix,
        if sel {
            bold(VOID).bg(SEL_BG)
        } else if is_current {
            bold(WHITE).bg(VOID)
        } else {
            fg(ASH).bg(VOID)
        },
    )];
    if !liked_mark.is_empty() {
        spans.push(Span::styled(
            liked_mark,
            if sel {
                bold(VOID).bg(SEL_BG)
            } else {
                bold(WHITE).bg(VOID)
            },
        ));
    }
    if sel {
        spans.extend(kinetic_spans(
            &title_str,
            age,
            d.frame,
            d.motion,
            true,
            is_current && d.sound.state == State::Playing,
        ));
    } else if is_current {
        spans.push(Span::styled(title_str, bold(WHITE).bg(VOID)));
    } else if dimmed {
        spans.push(Span::styled(title_str, fg(SILVER).bg(VOID)));
    } else {
        spans.push(Span::styled(title_str, fg(INK).bg(VOID)));
    }
    if title_pad > 0 {
        spans.push(Span::styled(
            " ".repeat(title_pad),
            Style::default().bg(row_bg),
        ));
    }
    if show_artist && artist_w > 0 {
        let artist_str = clip(&track.artist, artist_w);
        let artist_pad = artist_w.saturating_sub(artist_str.width());
        spans.push(Span::styled(
            " · ",
            if sel {
                fg(Color::Rgb(84, 84, 84)).bg(SEL_BG)
            } else {
                fg(ASH).bg(VOID)
            },
        ));
        spans.push(Span::styled(
            artist_str,
            if sel {
                fg(Color::Rgb(54, 54, 54)).bg(SEL_BG)
            } else {
                fg(if dimmed { ASH } else { DIM }).bg(VOID)
            },
        ));
        if artist_pad > 0 {
            spans.push(Span::styled(
                " ".repeat(artist_pad),
                Style::default().bg(row_bg),
            ));
        }
    }
    if show_dur {
        spans.push(Span::styled(
            format!(" {dur:>5} "),
            if sel {
                fg(Color::Rgb(62, 62, 62)).bg(SEL_BG)
            } else {
                fg(ASH).bg(VOID)
            },
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(row_style), row_rect);
    push_hit(hits, row_rect, Action::Item(cursor_idx));
}

fn draw_queue(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    let upcoming = d.queue.upcoming_count();
    let badge = match (upcoming, d.autoplay, d.radio_loading) {
        (0, true, true) => "Radio · loading".to_owned(),
        (0, true, false) if !d.queue.radio.is_empty() => "Radio · auto".to_owned(),
        (0, false, _) => "Radio off".to_owned(),
        (n, true, _) if n > 0 => format!("{n} queued · Radio"),
        (n, false, _) if n > 0 => format!("{n} queued"),
        _ => String::new(),
    };
    let bw = badge.width() as u16;
    f.render_widget(Paragraph::new("Queue").style(bold(INK)), head);
    if bw > 0 && head.width > bw + 2 {
        f.render_widget(
            Paragraph::new(badge)
                .alignment(Alignment::Right)
                .style(fg(ASH)),
            Rect::new(head.right() - bw, head.y, bw, 1),
        );
    }
    if inner.height < 3 {
        return;
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));
    let list_area = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);

    if d.queue.tracks.is_empty() && d.queue.radio.is_empty() {
        f.render_widget(
            Paragraph::new("\nQueue is empty. Play a song for smart Radio, or press A to queue.")
                .style(fg(DIM))
                .wrap(Wrap { trim: false }),
            list_area,
        );
        return;
    }

    enum QRow<'a> {
        Blank,
        Section(String),
        Note(String),
        Track {
            idx: usize,
            track: &'a crate::music::Track,
            lead: String,
            is_current: bool,
            dimmed: bool,
        },
    }

    let mut items: Vec<QRow<'_>> = Vec::new();
    let mut selected_visual_row = 0usize;
    let cur = d.queue.current;
    let len = d.queue.tracks.len();
    let user_end = d.queue.user_end.min(len);

    // 1. Played history (before `current`)
    if let Some(c) = cur {
        if c > 0 {
            items.push(QRow::Section("History".into()));
            for i in 0..c {
                if i == d.cursor {
                    selected_visual_row = items.len();
                }
                items.push(QRow::Track {
                    idx: i,
                    track: &d.queue.tracks[i],
                    lead: format!("{:02}", i + 1),
                    is_current: false,
                    dimmed: true,
                });
            }
        }
        // 2. Currently playing track
        if let Some(t) = d.queue.tracks.get(c) {
            if c > 0 {
                items.push(QRow::Blank);
                items.push(QRow::Section("Now Playing".into()));
            }
            if c == d.cursor {
                selected_visual_row = items.len();
            }
            let lead = if d.sound.state == State::Playing {
                EQ_BARS[(d.frame / 2) % EQ_BARS.len()].to_owned()
            } else if d.sound.state == State::Paused {
                "||".into()
            } else {
                " >".into()
            };
            items.push(QRow::Track {
                idx: c,
                track: t,
                lead,
                is_current: true,
                dimmed: false,
            });
        }
    }

    // 3. Manually queued tracks (`A`)
    let man_start = cur.map_or(0, |c| c + 1);
    if man_start < user_end {
        if cur.is_some() {
            items.push(QRow::Blank);
            items.push(QRow::Section("Up Next · Your Queue".into()));
        }
        for (n, i) in (man_start..user_end).enumerate() {
            if i == d.cursor {
                selected_visual_row = items.len();
            }
            items.push(QRow::Track {
                idx: i,
                track: &d.queue.tracks[i],
                lead: format!("{:02}", n + 1),
                is_current: false,
                dimmed: false,
            });
        }
    }

    // 4. Album / Playlist context tracks (ONLY when playing from a Release or Playlist)
    let ctx_start = user_end.max(man_start);
    if ctx_start < len {
        let lbl = match &d.queue.context_label {
            Some(name) if !name.is_empty() => format!("Next from {name}"),
            _ => "Up Next".into(),
        };
        if !items.is_empty() {
            items.push(QRow::Blank);
        }
        items.push(QRow::Section(lbl));
        for (n, i) in (ctx_start..len).enumerate() {
            if i == d.cursor {
                selected_visual_row = items.len();
            }
            items.push(QRow::Track {
                idx: i,
                track: &d.queue.tracks[i],
                lead: format!("{:02}", n + 1),
                is_current: false,
                dimmed: false,
            });
        }
    }

    // 5. Smart Radio ("Up Next") recommendations — clearly separated from manual queue!
    if d.autoplay && d.now().is_some() {
        let radio_heading = match &d.queue.radio_seed_title {
            Some(seed) if !seed.is_empty() => format!("Up Next · Radio for {seed}"),
            _ => "Up Next · Radio".into(),
        };
        if !items.is_empty() {
            items.push(QRow::Blank);
        }
        items.push(QRow::Section(radio_heading));
        if d.queue.radio.is_empty() {
            if d.radio_loading {
                let spin = SPINNER[d.frame % 4];
                items.push(QRow::Note(format!(" {spin} Finding similar tracks...")));
            } else {
                items.push(QRow::Note(" Press R to load recommendations".into()));
            }
        } else {
            for (ri, t) in d.queue.radio.iter().enumerate() {
                let idx = len + ri;
                if idx == d.cursor {
                    selected_visual_row = items.len();
                }
                items.push(QRow::Track {
                    idx,
                    track: t,
                    lead: " ~".into(),
                    is_current: false,
                    dimmed: true,
                });
            }
        }
    } else if !d.autoplay && d.now().is_some() && upcoming == 0 {
        if !items.is_empty() {
            items.push(QRow::Blank);
        }
        items.push(QRow::Section("Up Next".into()));
        items.push(QRow::Note(
            " Radio off · press U for smart recommendations".into(),
        ));
    }

    let view_h = list_area.height as usize;
    let start = selected_visual_row
        .saturating_sub(view_h / 2)
        .min(items.len().saturating_sub(view_h));
    let age = d.frame.saturating_sub(d.entered_at);

    for (vy, row_rect) in list_area.rows().enumerate() {
        let Some(row) = items.get(start + vy) else {
            break;
        };
        match row {
            QRow::Blank => (),
            QRow::Section(label) => {
                let w = row_rect.width as usize;
                let text = clip(&format!(" {label}"), w.saturating_sub(4));
                let rule_n = w.saturating_sub(text.width() + 2);
                let line = Line::from(vec![
                    Span::styled(text, fg(ASH).bg(VOID)),
                    Span::styled(" ", Style::default().bg(VOID)),
                    Span::styled("─".repeat(rule_n), fg(Color::Rgb(26, 26, 26)).bg(VOID)),
                ]);
                f.render_widget(Paragraph::new(line), row_rect);
            }
            QRow::Note(msg) => {
                f.render_widget(
                    Paragraph::new(clip(msg, row_rect.width as usize)).style(fg(ASH).bg(VOID)),
                    row_rect,
                );
            }
            QRow::Track {
                idx,
                track,
                lead,
                is_current,
                dimmed,
            } => {
                draw_queue_row(
                    f,
                    row_rect,
                    d,
                    track,
                    *idx,
                    lead.clone(),
                    *is_current,
                    *dimmed,
                    age,
                    hits,
                );
            }
        }
    }
}

fn draw_track_list(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let data = d.rows();
    let head = Rect::new(inner.x, inner.y, inner.width, 1);

    if d.page == Page::Release || d.page == Page::Playlist {
        let back = if d.page == Page::Release {
            "← Albums"
        } else {
            "← Playlists"
        };
        let bw = (back.width() as u16).min(head.width);
        let br = Rect::new(head.x, head.y, bw, 1);
        f.render_widget(Paragraph::new(back).style(fg(SILVER)), br);
        push_hit(hits, br, Action::Back);
        let label = if d.page == Page::Release {
            d.release.as_ref().map(|rel| {
                if rel.artist.is_empty() {
                    rel.title.clone()
                } else {
                    format!("{} · {}", rel.title, rel.artist)
                }
            })
        } else {
            d.active_playlist.as_ref().map(|p| p.title.clone())
        };
        if let Some(info) = label {
            let rem = head.width.saturating_sub(bw + 3);
            if rem > 0 {
                f.render_widget(
                    Paragraph::new(clip(&info, rem as usize)).style(bold(WHITE)),
                    Rect::new(head.x + bw + 3, head.y, rem, 1),
                );
            }
        }
    } else {
        let heading = match d.page {
            Page::Library => "Library".to_owned(),
            Page::Search if !d.query.is_empty() => {
                format!(
                    "Search · {}",
                    clip(&d.query, head.width.saturating_sub(16) as usize)
                )
            }
            Page::Search => "Search".to_owned(),
            Page::Queue => "Queue".to_owned(),
            Page::Albums | Page::Release => "Albums".to_owned(),
            Page::Playlists | Page::Playlist => "Playlists".to_owned(),
        };
        let count_s = if data.is_empty() {
            String::new()
        } else {
            format!("{}", data.len())
        };
        let cw = count_s.width() as u16;
        f.render_widget(
            Paragraph::new(clip(&heading, head.width.saturating_sub(cw + 2) as usize))
                .style(bold(INK)),
            head,
        );
        if cw > 0 && head.width > cw + 2 {
            f.render_widget(
                Paragraph::new(count_s)
                    .alignment(Alignment::Right)
                    .style(fg(ASH)),
                Rect::new(head.right() - cw, head.y, cw, 1),
            );
        }
    }

    if inner.height < 3 {
        return;
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));
    let list_area = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);

    if d.loading {
        let spin = SPINNER[d.frame % 4];
        f.render_widget(
            Paragraph::new(format!("\n{spin} Loading...")).style(fg(DIM)),
            list_area,
        );
        return;
    }

    if d.catalog_failed && data.is_empty() {
        let msg = vec![
            Line::default(),
            Line::styled("Could not load tracks.", bold(WHITE)),
            Line::styled("Press R to try again.", fg(DIM)),
        ];
        f.render_widget(Paragraph::new(msg), list_area);
        push_hit(hits, list_area, Action::Retry);
        return;
    }

    if data.is_empty() {
        let msg = match d.page {
            Page::Library => "Your library is empty. Press / to search.",
            Page::Search => "No matching songs found.",
            Page::Queue => "Queue is empty. Press A on any track to add it.",
            Page::Release => "No tracks available for this album.",
            Page::Playlist => "This playlist has no playable tracks.",
            Page::Albums => "No albums found.",
            Page::Playlists => "No playlists found.",
        };
        f.render_widget(
            Paragraph::new(format!("\n{msg}"))
                .style(fg(DIM))
                .wrap(Wrap { trim: false }),
            list_area,
        );
        return;
    }

    let n = list_area.height as usize;
    let start = d
        .cursor
        .saturating_sub(n / 2)
        .min(data.len().saturating_sub(n));
    let age = d.frame.saturating_sub(d.entered_at);
    let playing_id = d.now().map(|t| t.video_id.as_str());

    for (i, row_rect) in list_area.rows().enumerate() {
        let at = start + i;
        let Some(track) = data.get(at) else { break };
        let sel = at == d.cursor;
        let is_current = if d.page == Page::Queue {
            d.queue.current == Some(at)
        } else {
            playing_id == Some(track.video_id.as_str())
        };
        let row_bg = if sel { SEL_BG } else { VOID };
        let row_style = if sel {
            bold(VOID).bg(SEL_BG)
        } else {
            fg(SILVER).bg(VOID)
        };

        let lead = if is_current {
            if d.sound.state == State::Playing {
                EQ_BARS[(d.frame / 2) % EQ_BARS.len()].to_owned()
            } else if d.sound.state == State::Paused {
                "||".into()
            } else {
                format!("{:02}", at + 1)
            }
        } else {
            format!("{:02}", at + 1)
        };

        let liked_mark = if d.is_liked(&track.video_id) == Some(true) {
            "♥ "
        } else {
            ""
        };
        let dur = format_secs(track.duration_secs);
        let show_dur = row_rect.width >= 36;
        let dur_w = if show_dur { 7usize } else { 0 };
        let prefix = format!(" {lead}  ");
        let prefix_w = prefix.width() + liked_mark.width();
        let content_w = (row_rect.width as usize).saturating_sub(prefix_w + dur_w + 1);

        let show_artist = content_w >= 26 && !track.artist.is_empty();
        let (title_w, artist_w) = if show_artist {
            let tw = (content_w * 58 / 100).max(10);
            let aw = content_w.saturating_sub(tw + 3);
            (tw, aw)
        } else {
            (content_w, 0)
        };

        let title_str = clip(&track.title, title_w);
        let title_pad = title_w.saturating_sub(title_str.width());

        let mut spans = vec![Span::styled(
            prefix,
            if sel {
                bold(VOID).bg(SEL_BG)
            } else if is_current {
                bold(WHITE).bg(VOID)
            } else {
                fg(ASH).bg(VOID)
            },
        )];
        if !liked_mark.is_empty() {
            spans.push(Span::styled(
                liked_mark,
                if sel {
                    bold(VOID).bg(SEL_BG)
                } else {
                    bold(WHITE).bg(VOID)
                },
            ));
        }

        if sel {
            spans.extend(kinetic_spans(
                &title_str,
                age,
                d.frame,
                d.motion,
                true,
                is_current && d.sound.state == State::Playing,
            ));
        } else if is_current {
            spans.push(Span::styled(title_str, bold(WHITE).bg(VOID)));
        } else {
            spans.push(Span::styled(title_str, fg(INK).bg(VOID)));
        }

        if title_pad > 0 {
            spans.push(Span::styled(
                " ".repeat(title_pad),
                Style::default().bg(row_bg),
            ));
        }

        if show_artist && artist_w > 0 {
            let artist_str = clip(&track.artist, artist_w);
            let artist_pad = artist_w.saturating_sub(artist_str.width());
            spans.push(Span::styled(
                " · ",
                if sel {
                    fg(Color::Rgb(84, 84, 84)).bg(SEL_BG)
                } else {
                    fg(ASH).bg(VOID)
                },
            ));
            spans.push(Span::styled(
                artist_str,
                if sel {
                    fg(Color::Rgb(54, 54, 54)).bg(SEL_BG)
                } else {
                    fg(DIM).bg(VOID)
                },
            ));
            if artist_pad > 0 {
                spans.push(Span::styled(
                    " ".repeat(artist_pad),
                    Style::default().bg(row_bg),
                ));
            }
        }

        if show_dur {
            spans.push(Span::styled(
                format!(" {dur:>5} "),
                if sel {
                    fg(Color::Rgb(62, 62, 62)).bg(SEL_BG)
                } else {
                    fg(ASH).bg(VOID)
                },
            ));
        }

        f.render_widget(Paragraph::new(Line::from(spans)).style(row_style), row_rect);
        push_hit(hits, row_rect, Action::Item(at));
    }
}

fn draw_albums_shelf(f: &mut Frame, area: Rect, d: &Deck, m: &Media, hits: &mut Vec<Hit>) {
    if area.width < 12 || area.height < 6 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    let title = match &d.album_query {
        Some(q) => format!(
            "Albums · {}",
            clip(q, head.width.saturating_sub(18) as usize)
        ),
        None => "Albums".to_owned(),
    };
    f.render_widget(Paragraph::new(title).style(bold(INK)), head);
    if !d.albums.is_empty() && head.width >= 20 {
        let pos = format!("{} / {}", d.cursor + 1, d.albums.len());
        let pw = pos.width() as u16;
        f.render_widget(
            Paragraph::new(pos)
                .alignment(Alignment::Right)
                .style(fg(ASH)),
            Rect::new(head.right() - pw, head.y, pw, 1),
        );
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));

    let body = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    if body.is_empty() {
        return;
    }

    if d.loading {
        let spin = SPINNER[d.frame % 4];
        f.render_widget(
            Paragraph::new(format!("\n{spin} Loading albums...")).style(fg(DIM)),
            body,
        );
        return;
    }

    if d.catalog_failed && d.albums.is_empty() {
        let msg = vec![
            Line::default(),
            Line::styled("Could not load albums.", bold(WHITE)),
            Line::styled("Press R to try again.", fg(DIM)),
        ];
        f.render_widget(Paragraph::new(msg), body);
        push_hit(hits, body, Action::Retry);
        return;
    }

    if d.albums.is_empty() {
        f.render_widget(
            Paragraph::new("\nNo albums found. Press / then Tab to search albums.")
                .style(fg(DIM))
                .wrap(Wrap { trim: false }),
            body,
        );
        return;
    }

    let foot_h = if body.height >= 12 { 2 } else { 1 };
    let sections = Layout::vertical([Constraint::Min(6), Constraint::Length(foot_h)]).split(body);
    let shelf = sections[0];
    let window = d.album_window(area.width);
    let count = window.len().max(1);
    let constraints: Vec<Constraint> = (0..count)
        .map(|_| Constraint::Ratio(1, count as u32))
        .collect();
    let slots = Layout::horizontal(constraints).split(shelf);
    let age = d.frame.saturating_sub(d.entered_at);

    for (slot, idx) in slots.iter().zip(window.clone()) {
        let album = &d.albums[idx];
        let sel = idx == d.cursor;
        let card = if !sel && slot.height >= 12 {
            Rect::new(slot.x, slot.y + 1, slot.width, slot.height - 1)
        } else {
            *slot
        };
        let pad_x = u16::from(card.width > 12);
        let card_rect = Rect::new(
            card.x + pad_x,
            card.y,
            card.width.saturating_sub(pad_x * 2),
            card.height,
        );
        push_hit(hits, card_rect, Action::Item(idx));

        let ci = if sel {
            let cb = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Plain)
                .border_style(fg(EDGE_HI))
                .style(Style::default().bg(SURFACE));
            let inner = cb.inner(card_rect);
            f.render_widget(cb, card_rect);
            inner
        } else {
            Rect::new(
                card_rect.x + 1,
                card_rect.y + 1,
                card_rect.width.saturating_sub(2),
                card_rect.height.saturating_sub(2),
            )
        };
        if ci.is_empty() {
            continue;
        }

        let label_h = if ci.height >= 6 { 2 } else { 1 };
        let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(label_h)]).split(ci);
        let cover_state = m.cover(album.cover.as_deref());
        match cover_state {
            Some(Ok(cover)) => sleeve::draw_cover_mode(f, parts[0], cover, d.art_mode),
            Some(Err(_)) => sleeve::draw_sleeve_placeholder(f, parts[0], d.frame, false, sel),
            None => sleeve::draw_sleeve_placeholder(
                f,
                parts[0],
                d.frame,
                album.cover.is_some() && d.motion,
                sel,
            ),
        }

        let lw = parts[1].width as usize;
        let t_clip = clip(&album.title, lw);
        let bg = if sel { SURFACE } else { VOID };
        let mut caption = vec![if sel {
            Line::from(kinetic_spans(&t_clip, age, d.frame, d.motion, false, true))
        } else {
            Line::styled(t_clip, fg(SILVER))
        }];
        if label_h >= 2 {
            caption.push(Line::styled(
                clip(&album.artist, lw),
                fg(if sel { DIM } else { ASH }),
            ));
        }
        f.render_widget(
            Paragraph::new(caption)
                .alignment(Alignment::Center)
                .style(Style::default().bg(bg)),
            parts[1],
        );
    }

    if let Some(focused) = d.albums.get(d.cursor) {
        let sw = sections[1].width as usize;
        let total = d.albums.len().min(18);
        let pos = if d.albums.len() > 18 {
            d.cursor * 17 / d.albums.len().saturating_sub(1).max(1)
        } else {
            d.cursor
        };
        let dots: String = (0..total)
            .map(|i| if i == pos { "● " } else { "· " })
            .collect();
        let line = if focused.artist.is_empty() {
            format!("{}   {}", dots.trim_end(), focused.title)
        } else {
            format!(
                "{}   {} · {}",
                dots.trim_end(),
                focused.title,
                focused.artist
            )
        };
        let row = Rect::new(
            sections[1].x,
            sections[1].y + u16::from(foot_h >= 2),
            sections[1].width,
            1,
        );
        f.render_widget(
            Paragraph::new(clip(&line, sw))
                .alignment(Alignment::Center)
                .style(fg(DIM)),
            row,
        );
    }
}

fn draw_lyrics_canvas(
    f: &mut Frame,
    area: Rect,
    d: &Deck,
    m: &Media,
    hits: &mut Vec<Hit>,
    show_back: bool,
) {
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let track = d.lyric_track();
    let sheet = m.sheet(d);
    let playing = d.sound.state == State::Playing;
    let offset = d.lyric_offset_ms();

    let top = Rect::new(inner.x, inner.y, inner.width, 1);
    let mut left_used = 0u16;
    if show_back {
        let back_lbl = "← Back";
        let bw = (back_lbl.width() as u16).min(top.width);
        let br = Rect::new(top.x, top.y, bw, 1);
        f.render_widget(Paragraph::new(back_lbl).style(fg(DIM)), br);
        push_hit(hits, br, Action::Back);
        left_used = bw + 2;
    }

    let base_tag = match sheet {
        Some(Ok(Lyrics::Synced(_))) if d.lyric_scroll != 0 => "Synced · Home to follow",
        Some(Ok(Lyrics::Synced(_))) => "Synced",
        Some(Ok(Lyrics::Plain(_))) => "Plain · no timing",
        Some(Ok(Lyrics::Instrumental)) => "Instrumental",
        Some(Ok(Lyrics::Missing)) => "Unavailable",
        Some(Err(_)) => "Error",
        None if track.is_some() => "Loading",
        None => "",
    };
    let tag = if offset != 0 && matches!(sheet, Some(Ok(Lyrics::Synced(_)))) {
        format!("{base_tag} · {:+.2}s", offset as f64 / 1000.0)
    } else {
        base_tag.to_owned()
    };
    let tw = tag.width() as u16;
    if tw > 0 && top.width > left_used + tw {
        f.render_widget(
            Paragraph::new(tag)
                .alignment(Alignment::Right)
                .style(fg(ASH)),
            Rect::new(top.right() - tw, top.y, tw, 1),
        );
    }

    // Minimal clickable lyric mode & coding language chips in the top bar.
    let mut cx = top.x + left_used;
    let right_limit = if tw > 0 {
        top.right().saturating_sub(tw + 2)
    } else {
        top.right()
    };
    let modes = [LyricMode::Original, LyricMode::Coding, LyricMode::Word];
    let full_modes_w: u16 = modes.iter().map(|m| m.pill().width() as u16 + 2).sum();
    if cx + full_modes_w <= right_limit {
        for mode in modes {
            let lbl = format!(" {} ", mode.pill());
            let mw = lbl.width() as u16;
            let r = Rect::new(cx, top.y, mw, 1);
            let st = if d.lyric_mode == mode {
                bold(WHITE).bg(WELL)
            } else {
                fg(ASH).bg(VOID)
            };
            f.render_widget(Paragraph::new(lbl).style(st), r);
            push_hit(hits, r, Action::SetLyricMode(mode));
            cx += mw;
        }
    } else {
        let lbl = format!(" {} ", d.lyric_mode.pill());
        let mw = lbl.width() as u16;
        if cx + mw <= right_limit {
            let r = Rect::new(cx, top.y, mw, 1);
            f.render_widget(Paragraph::new(lbl).style(bold(WHITE).bg(WELL)), r);
            push_hit(hits, r, Action::CycleLyricMode);
            cx += mw;
        }
    }

    if d.lyric_mode == LyricMode::Coding {
        let langs = [CodeLang::Rust, CodeLang::Python, CodeLang::JavaScript];
        let full_langs_w: u16 = 3 + langs
            .iter()
            .map(|l| l.pill().width() as u16 + 2)
            .sum::<u16>();
        if cx + full_langs_w <= right_limit {
            f.render_widget(
                Paragraph::new(" │ ").style(fg(HAIRLINE).bg(VOID)),
                Rect::new(cx, top.y, 3, 1),
            );
            cx += 3;
            for lang in langs {
                let lbl = format!(" {} ", lang.pill());
                let lw = lbl.width() as u16;
                let r = Rect::new(cx, top.y, lw, 1);
                let st = if d.code_lang == lang {
                    pill_active()
                } else {
                    fg(ASH).bg(VOID)
                };
                f.render_widget(Paragraph::new(lbl).style(st), r);
                push_hit(hits, r, Action::SetCodeLang(lang));
                cx += lw;
            }
        } else {
            let lbl = format!(" {} ", d.code_lang.pill());
            let lw = lbl.width() as u16;
            if cx + 1 + lw <= right_limit {
                let r = Rect::new(cx + 1, top.y, lw, 1);
                f.render_widget(Paragraph::new(lbl).style(pill_active()), r);
                push_hit(hits, r, Action::CycleCodeLang);
            }
        }
    }

    if inner.height < 3 {
        return;
    }
    if show_back || d.lyric_mode == LyricMode::Coding {
        hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));
    }
    let canvas = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);

    let Some(_) = track else {
        f.render_widget(
            Paragraph::new("\n\nSelect or play a track to view lyrics.")
                .alignment(Alignment::Center)
                .style(fg(DIM)),
            canvas,
        );
        return;
    };

    match sheet {
        None => {
            let dots = match (d.frame / 4) % 4 {
                0 => "●  ·  ·",
                1 => "·  ●  ·",
                2 => "·  ·  ●",
                _ => "·  ●  ·",
            };
            let lines = vec![
                Line::default(),
                Line::default(),
                Line::styled(dots, bold(WHITE)),
                Line::default(),
                Line::styled("Finding lyrics...", fg(DIM)),
            ];
            f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), canvas);
        }
        Some(Err(err)) => {
            let lines = vec![
                Line::default(),
                Line::default(),
                Line::styled(err.as_str(), bold(WHITE)),
                Line::default(),
                Line::styled("Press R to retry", fg(DIM)),
            ];
            f.render_widget(
                Paragraph::new(lines)
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                canvas,
            );
            push_hit(hits, canvas, Action::Retry);
        }
        Some(Ok(Lyrics::Missing)) => {
            let lines = vec![
                Line::default(),
                Line::default(),
                Line::styled("No lyrics available for this track.", fg(SILVER)),
            ];
            f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), canvas);
        }
        Some(Ok(Lyrics::Instrumental)) => {
            let v = Layout::vertical([Constraint::Min(4), Constraint::Length(2)]).split(canvas);
            sleeve::draw_record(f, v[0], if playing && d.motion { d.frame } else { 12 });
            f.render_widget(
                Paragraph::new(Line::styled("Instrumental", fg(DIM))).alignment(Alignment::Center),
                v[1],
            );
        }
        Some(Ok(Lyrics::Synced(cues))) => {
            let pos_ms = if d.now().is_some() {
                effective_lyric_ms(d)
            } else {
                0
            };
            match d.lyric_mode {
                LyricMode::Original => draw_synced_lyrics(f, canvas, d, cues, hits),
                LyricMode::Coding => {
                    crate::lyric_view::draw_coding_synced(f, canvas, d, cues, pos_ms, hits)
                }
                LyricMode::Word => {
                    crate::lyric_view::draw_word_synced(f, canvas, d, cues, pos_ms, hits)
                }
            }
        }
        Some(Ok(Lyrics::Plain(lines))) => match d.lyric_mode {
            LyricMode::Coding => crate::lyric_view::draw_coding_plain(f, canvas, d, lines),
            LyricMode::Original | LyricMode::Word => draw_plain_lyrics(f, canvas, d, lines),
        },
    }
}

fn draw_lyrics(
    f: &mut Frame,
    area: Rect,
    d: &Deck,
    m: &Media,
    hits: &mut Vec<Hit>,
    disc_hit: &mut sleeve::DiscHit,
) {
    let split = area.width >= 76;
    if split {
        let side = (area.width * 40 / 100).clamp(30, 50);
        let cols = Layout::horizontal([
            Constraint::Length(side),
            Constraint::Length(1),
            Constraint::Min(30),
        ])
        .split(area);
        // Draw lyrics and divider first so a pulled-out vinyl floats above both.
        draw_lyrics_canvas(f, cols[2], d, m, hits, true);
        vline(f, cols[1]);
        draw_stage(f, cols[0], area, d, m, hits, disc_hit);
    } else {
        draw_lyrics_canvas(f, area, d, m, hits, true);
    }
}

/// Distraction-free Zen fullscreen darkroom: oversized 3D cover + synced lyrics + thin seekbar.
fn draw_zen(
    f: &mut Frame,
    area: Rect,
    d: &Deck,
    m: &Media,
    hits: &mut Vec<Hit>,
    disc_hit: &mut sleeve::DiscHit,
) {
    let sections = Layout::vertical([
        Constraint::Min(8),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .split(area);

    let stage = sections[0];
    if stage.width >= 76 {
        let left_w = (stage.width * 46 / 100).clamp(34, 60);
        let cols = Layout::horizontal([
            Constraint::Length(left_w),
            Constraint::Length(1),
            Constraint::Min(30),
        ])
        .split(stage);
        draw_lyrics_canvas(f, cols[2], d, m, hits, false);
        vline(f, cols[1]);
        draw_stage(f, cols[0], stage, d, m, hits, disc_hit);
    } else {
        draw_stage(f, stage, stage, d, m, hits, disc_hit);
    }
    if d.sparkles {
        sleeve::draw_sparkles(f, stage, d.frame, VOID, d.audio_energy());
    }

    // Minimal floating seekbar + inline monochrome volume slider.
    let bar_zone = sections[1];
    let pad = Rect::new(
        bar_zone.x + 3.min(bar_zone.width / 4),
        bar_zone.y + 1,
        bar_zone.width.saturating_sub(6.min(bar_zone.width / 2)),
        1,
    );
    if !pad.is_empty() {
        let show_zen_vol = pad.width >= 58;
        let vol_w = if show_zen_vol { 15u16 } else { 0 };
        let seek_pad = Rect::new(
            pad.x,
            pad.y,
            pad.width
                .saturating_sub(if show_zen_vol { vol_w + 3 } else { 0 }),
            1,
        );
        let st = &d.sound;
        let left_t = format!("{:>4}", clock(st.elapsed));
        let right_t = format!("{:>4}", clock(st.duration));
        let lw = left_t.width() as u16;
        let rw = right_t.width() as u16;
        let track_w = seek_pad.width.saturating_sub(lw + rw + 4);
        f.render_widget(
            Paragraph::new(left_t).style(fg(DIM)),
            Rect::new(seek_pad.x, seek_pad.y, lw.min(seek_pad.width), 1),
        );
        if track_w >= 4 {
            let bar_rect = Rect::new(seek_pad.x + lw + 2, seek_pad.y, track_w, 1);
            let ratio = if st.duration > 0. {
                (st.elapsed / st.duration).clamp(0., 1.)
            } else {
                0.
            };
            let pos = (ratio * (track_w.saturating_sub(1)) as f64).round() as usize;
            let line = Line::from(vec![
                Span::styled("━".repeat(pos), fg(WHITE)),
                Span::styled("●", bold(WHITE)),
                Span::styled(
                    "─".repeat((track_w as usize).saturating_sub(pos + 1)),
                    fg(HAIRLINE),
                ),
            ]);
            f.render_widget(Paragraph::new(line), bar_rect);
            push_hit(hits, bar_rect, Action::SeekBar);
        }
        if seek_pad.width > lw + rw {
            f.render_widget(
                Paragraph::new(right_t)
                    .alignment(Alignment::Right)
                    .style(fg(ASH)),
                Rect::new(seek_pad.right() - rw, seek_pad.y, rw, 1),
            );
        }
        if show_zen_vol {
            let vol_rect = Rect::new(pad.right() - vol_w, pad.y, vol_w, 1);
            draw_volume_widget(f, vol_rect, d, VOID, hits);
        }
    }

    if d.vol_hud_active() {
        draw_volume_hud(f, stage, d);
    }

    let hint = if !d.status.is_empty() {
        d.status.as_str()
    } else if d.lyric_mode == LyricMode::Coding {
        "Esc exit zen  ·  T lyric style  ·  E code lang  ·  + / - vol  ·  X mute"
    } else {
        "Esc exit zen  ·  Space play  ·  T lyric style  ·  + / - vol  ·  X mute"
    };
    f.render_widget(
        Paragraph::new(clip(hint, sections[2].width.saturating_sub(4) as usize))
            .alignment(Alignment::Center)
            .style(fg(ASH)),
        sections[2],
    );
}

fn draw_synced_lyrics(f: &mut Frame, area: Rect, d: &Deck, cues: &[Cue], hits: &mut Vec<Hit>) {
    if cues.is_empty() {
        return;
    }
    let is_now_playing = d.now().is_some();
    let pos_ms = if is_now_playing {
        effective_lyric_ms(d)
    } else {
        0
    };
    let active_idx = if is_now_playing {
        lyrics::active(cues, pos_ms)
    } else {
        None
    };
    let duration_ms = (d.sound.duration * 1000.).max(0.) as u64;
    let playing = is_now_playing && d.sound.state == State::Playing;
    let energy = d.audio_energy();
    let max_text_w = (area.width as usize).saturating_sub(6).max(8);

    enum RowKind {
        Blank,
        Notice(String),
        IntroOrbs(Option<u64>),
        CueLine {
            ci: usize,
            text: String,
            char_offset: usize,
            total_chars: usize,
            interlude: bool,
        },
        CueProgress {
            ci: usize,
            width: usize,
        },
    }

    let mut rows = Vec::new();
    let mut active_row_center: Option<usize> = None;
    let mut prev_row_center: Option<usize> = None;

    if is_now_playing && active_idx.is_none() {
        let until_first = cues.first().map(|c| c.ms.saturating_sub(pos_ms));
        active_row_center = Some(0);
        rows.push(RowKind::IntroOrbs(until_first));
        rows.push(RowKind::Blank);
    } else if !is_now_playing {
        rows.push(RowKind::Notice(
            "Press Enter or Space to play and sync".into(),
        ));
        rows.push(RowKind::Blank);
    }

    for (ci, cue) in cues.iter().enumerate() {
        let is_active = active_idx == Some(ci);
        if area.height >= 14 && is_active && !rows.is_empty() {
            rows.push(RowKind::Blank);
        }
        let wrapped = wrap_lines(&cue.text, max_text_w);
        let first_row = rows.len();
        let is_interlude = wrapped.is_empty() || (wrapped.len() == 1 && wrapped[0].is_empty());
        let mut widest = 12usize;
        if is_interlude {
            rows.push(RowKind::CueLine {
                ci,
                text: String::new(),
                char_offset: 0,
                total_chars: 0,
                interlude: true,
            });
        } else {
            let total_chars: usize = wrapped.iter().map(|l| l.graphemes(true).count()).sum();
            let mut offset = 0usize;
            for line in wrapped {
                let gcount = line.graphemes(true).count();
                widest = widest.max(line.width());
                rows.push(RowKind::CueLine {
                    ci,
                    text: line,
                    char_offset: offset,
                    total_chars,
                    interlude: false,
                });
                offset += gcount;
            }
        }
        if active_idx.is_some_and(|a| ci + 1 == a) {
            prev_row_center = Some(first_row);
        }
        if is_active {
            active_row_center = Some(first_row);
            if area.height >= 14 {
                if !is_interlude && playing && d.motion {
                    rows.push(RowKind::CueProgress { ci, width: widest });
                } else {
                    rows.push(RowKind::Blank);
                }
            }
        }
    }

    let view_h = area.height as usize;
    let since_active_ms = active_idx
        .and_then(|a| cues.get(a))
        .map(|c| pos_ms.saturating_sub(c.ms))
        .unwrap_or(u64::MAX);
    let active_progress = active_idx
        .and_then(|a| {
            let cue = cues.get(a)?;
            let next_ms = cues
                .get(a + 1)
                .map(|c| c.ms)
                .unwrap_or_else(|| duration_ms.max(cue.ms + 4500));
            let span = next_ms.saturating_sub(cue.ms).clamp(1100, 14000) as f64;
            Some((pos_ms.saturating_sub(cue.ms) as f64 / span).clamp(0.0, 1.0))
        })
        .unwrap_or(0.0);

    // Gentle 1-row arrival glide during the first 110ms when stepping across cues.
    let mut target_anchor = active_row_center.unwrap_or(0);
    if d.motion && playing && d.lyric_scroll == 0 && since_active_ms < 110 {
        if let Some(prev) = prev_row_center {
            if target_anchor > prev + 1 {
                target_anchor -= 1;
            }
        }
    }
    let anchor = target_anchor as isize + d.lyric_scroll;
    let center_row = anchor.clamp(0, rows.len().saturating_sub(1) as isize) as usize;
    let start = center_row
        .saturating_sub(view_h / 2)
        .min(rows.len().saturating_sub(view_h));

    for (vy, rect) in area.rows().enumerate() {
        let Some(entry) = rows.get(start + vy) else {
            break;
        };
        match entry {
            RowKind::Blank => (),
            RowKind::Notice(msg) => {
                f.render_widget(
                    Paragraph::new(Line::styled(msg.as_str(), fg(ASH)))
                        .alignment(Alignment::Center),
                    rect,
                );
            }
            RowKind::IntroOrbs(until) => {
                let orbs = interlude_orb_spans(d.frame, *until, energy, d.motion && playing);
                f.render_widget(
                    Paragraph::new(Line::from(orbs)).alignment(Alignment::Center),
                    rect,
                );
            }
            RowKind::CueProgress { ci, width } => {
                let cue = &cues[*ci];
                let next_ms = cues
                    .get(ci + 1)
                    .map(|c| c.ms)
                    .unwrap_or_else(|| duration_ms.max(cue.ms + 4500));
                let bar = lyric_cue_hairline(*width, pos_ms, cue.ms, next_ms, energy);
                f.render_widget(Paragraph::new(bar).alignment(Alignment::Center), rect);
            }
            RowKind::CueLine {
                ci,
                text,
                char_offset,
                total_chars,
                interlude,
            } => {
                let ci = *ci;
                let cue = &cues[ci];
                push_hit(hits, rect, Action::SeekLyric(cue.ms));

                if active_idx == Some(ci) {
                    let next_ms = cues
                        .get(ci + 1)
                        .map(|c| c.ms)
                        .unwrap_or_else(|| duration_ms.max(cue.ms + 4500));
                    if *interlude {
                        let until = Some(next_ms.saturating_sub(pos_ms));
                        let orbs = interlude_orb_spans(d.frame, until, energy, d.motion && playing);
                        f.render_widget(
                            Paragraph::new(Line::from(orbs)).alignment(Alignment::Center),
                            rect,
                        );
                    } else {
                        let mut spans = Vec::new();
                        let flank = playing && d.motion && text.width() + 6 <= rect.width as usize;
                        let dot_lum = (84.0 + energy * 124.0).min(220.0).round() as u8;
                        let dot_style = fg(Color::Rgb(dot_lum, dot_lum, dot_lum));
                        if flank {
                            spans.push(Span::styled("·  ", dot_style));
                        }
                        spans.extend(active_lyric_spans(
                            text,
                            *char_offset,
                            *total_chars,
                            pos_ms,
                            cue.ms,
                            next_ms,
                            energy,
                            d.motion,
                            playing,
                        ));
                        if flank {
                            spans.push(Span::styled("  ·", dot_style));
                        }
                        f.render_widget(
                            Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
                            rect,
                        );
                    }
                } else {
                    let color = if !is_now_playing {
                        SILVER
                    } else if let Some(a) = active_idx {
                        if ci + 1 == a && d.motion && playing && since_active_ms < 700 {
                            // Smooth outgoing line fade dissolve (218 -> 126).
                            let t = (since_active_ms as f64 / 700.0).clamp(0.0, 1.0);
                            let ease = t * t * (3.0 - 2.0 * t);
                            let lum = (218.0 - ease * 92.0).round() as u8;
                            Color::Rgb(lum, lum, lum)
                        } else if ci == a + 1 && d.motion && playing && active_progress > 0.78 {
                            // Gentle anticipation brighten right before next vocal enters.
                            let t = ((active_progress - 0.78) / 0.22).clamp(0.0, 1.0);
                            let lum = (138.0 + t * 48.0).round() as u8;
                            Color::Rgb(lum, lum, lum)
                        } else {
                            match a.abs_diff(ci) {
                                1 if ci < a => Color::Rgb(126, 126, 126),
                                1 => Color::Rgb(142, 142, 142),
                                2 => Color::Rgb(88, 88, 88),
                                3 => Color::Rgb(58, 58, 58),
                                _ => Color::Rgb(42, 42, 42),
                            }
                        }
                    } else {
                        match ci {
                            0 => Color::Rgb(176, 176, 176),
                            1 => Color::Rgb(114, 114, 114),
                            _ => Color::Rgb(62, 62, 62),
                        }
                    };
                    let shown = if *interlude {
                        "· · ·"
                    } else {
                        text.as_str()
                    };
                    f.render_widget(
                        Paragraph::new(Line::styled(shown, fg(color))).alignment(Alignment::Center),
                        rect,
                    );
                }
            }
        }
    }
}

fn draw_plain_lyrics(f: &mut Frame, area: Rect, d: &Deck, lines: &[String]) {
    let max_w = (area.width as usize).saturating_sub(4).max(8);
    let mut flat = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            flat.push(String::new());
        } else {
            flat.extend(wrap_lines(line, max_w));
        }
    }
    let view_h = area.height as usize;
    let max_start = flat.len().saturating_sub(view_h);
    let start = d.lyric_scroll.clamp(0, max_start as isize) as usize;
    let age = d.frame.saturating_sub(d.entered_at);

    for (vy, rect) in area.rows().enumerate() {
        let Some(text) = flat.get(start + vy) else {
            break;
        };
        if text.is_empty() {
            continue;
        }
        let style = if d.motion && age < vy + 5 {
            fg(DIM)
        } else {
            fg(SILVER)
        };
        f.render_widget(
            Paragraph::new(Line::styled(text.as_str(), style)).alignment(Alignment::Center),
            rect,
        );
    }
}

fn draw_transport(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    if area.height < 2 {
        return;
    }
    hline(f, Rect::new(area.x, area.y, area.width, 1));
    let dock = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    f.render_widget(Block::default().style(Style::default().bg(SURFACE)), dock);

    let st = &d.sound;
    let tr = d.now();
    let top = Rect::new(dock.x + 2, dock.y, dock.width.saturating_sub(4), 1);
    if top.is_empty() {
        return;
    }

    let icon = match st.state {
        State::Playing => "||",
        State::Loading => "..",
        State::Error => "!",
        _ => ">",
    };
    let badge = format!(" {icon} ");
    let bw = badge.width() as u16;
    let badge_rect = Rect::new(top.x, top.y, bw.min(top.width), 1);
    let badge_style = if st.state == State::Playing {
        pill_active()
    } else {
        pill_subtle()
    };
    f.render_widget(Paragraph::new(badge).style(badge_style), badge_rect);
    push_hit(hits, badge_rect, Action::PlayPause);

    let show_modes = top.width >= 76;
    let show_controls = top.width >= 54;
    let show_vol = top.width >= 34;
    let modes_w = if show_modes { 14u16 } else { 0 };
    let ctrl_w = if show_controls { 13u16 } else { 0 };
    let vol_w = if !show_vol {
        0
    } else if top.width >= 94 {
        20
    } else if top.width >= 68 {
        15
    } else {
        12
    };
    let right_w = modes_w + ctrl_w + vol_w;

    let info_x = top.x + bw + 2;
    let info_w = top.width.saturating_sub(bw + 2 + right_w);
    if info_w > 0 {
        let who = match tr {
            Some(t) if !t.artist.is_empty() => format!("{} · {}", t.title, t.artist),
            Some(t) => t.title.clone(),
            None => "Nothing playing".into(),
        };
        let clipped = clip(&who, info_w as usize);
        let spans = if tr.is_some() && st.state == State::Playing {
            kinetic_spans(&clipped, 99, d.frame, d.motion, false, true)
        } else {
            vec![Span::styled(
                clipped,
                if tr.is_some() { bold(INK) } else { fg(ASH) },
            )]
        };
        f.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(SURFACE)),
            Rect::new(info_x, top.y, info_w, 1),
        );
    }

    let mut rx = top.right().saturating_sub(right_w);
    if show_modes {
        let liked = tr.and_then(|t| d.is_liked(&t.video_id)) == Some(true);
        let heart_r = Rect::new(rx, top.y, 2, 1);
        let shuf_r = Rect::new(rx + 3, top.y, 2, 1);
        let rep_r = Rect::new(rx + 6, top.y, 3, 1);
        let auto_r = Rect::new(rx + 10, top.y, 2, 1);

        f.render_widget(
            Paragraph::new(if liked { "♥" } else { "♡" }).style(if liked {
                bold(WHITE).bg(SURFACE)
            } else {
                fg(ASH).bg(SURFACE)
            }),
            heart_r,
        );
        f.render_widget(
            Paragraph::new("⇄").style(if d.shuffle {
                bold(WHITE).bg(SURFACE)
            } else {
                fg(ASH).bg(SURFACE)
            }),
            shuf_r,
        );
        let rep_lbl = match d.repeat {
            Repeat::Off => "↻ ",
            Repeat::All => "↻ ",
            Repeat::One => "↻1",
        };
        f.render_widget(
            Paragraph::new(rep_lbl).style(if d.repeat != Repeat::Off {
                bold(WHITE).bg(SURFACE)
            } else {
                fg(ASH).bg(SURFACE)
            }),
            rep_r,
        );
        f.render_widget(
            Paragraph::new("∞").style(if d.autoplay {
                fg(SILVER).bg(SURFACE)
            } else {
                fg(ASH).bg(SURFACE)
            }),
            auto_r,
        );
        push_hit(hits, heart_r, Action::ToggleLike);
        push_hit(hits, shuf_r, Action::ToggleShuffle);
        push_hit(hits, rep_r, Action::CycleRepeat);
        push_hit(hits, auto_r, Action::ToggleAutoplay);
        rx += modes_w;
    }

    if show_controls {
        let prev_r = Rect::new(rx, top.y, 3, 1);
        let play_r = Rect::new(rx + 4, top.y, 4, 1);
        let next_r = Rect::new(rx + 9, top.y, 3, 1);
        let play_lbl = if st.state == State::Playing {
            " || "
        } else {
            " >  "
        };
        f.render_widget(Paragraph::new(" |<").style(fg(DIM).bg(SURFACE)), prev_r);
        f.render_widget(Paragraph::new(play_lbl).style(bold(WHITE).bg(WELL)), play_r);
        f.render_widget(Paragraph::new(">| ").style(fg(DIM).bg(SURFACE)), next_r);
        push_hit(hits, prev_r, Action::Prev);
        push_hit(hits, play_r, Action::PlayPause);
        push_hit(hits, next_r, Action::Next);
        rx += ctrl_w;
    }

    if show_vol {
        let vol_rect = Rect::new(rx, top.y, vol_w, 1);
        draw_volume_widget(f, vol_rect, d, SURFACE, hits);
    }

    if dock.height >= 2 {
        let bar_y = dock.y + 1;
        let left_t = format!("{:>4}", clock(st.elapsed));
        let right_t = format!("{:>4}", clock(st.duration));
        let lw = left_t.width() as u16;
        let rw = right_t.width() as u16;
        let track_w = top.width.saturating_sub(lw + rw + 4);

        f.render_widget(
            Paragraph::new(left_t).style(fg(DIM).bg(SURFACE)),
            Rect::new(top.x, bar_y, lw.min(top.width), 1),
        );
        if track_w >= 4 {
            let bar_rect = Rect::new(top.x + lw + 2, bar_y, track_w, 1);
            let ratio = if st.duration > 0. {
                (st.elapsed / st.duration).clamp(0., 1.)
            } else {
                0.
            };
            let pos = (ratio * (track_w.saturating_sub(1)) as f64).round() as usize;
            let done = "━".repeat(pos);
            let rest = "─".repeat((track_w as usize).saturating_sub(pos + 1));
            let line = Line::from(vec![
                Span::styled(done, fg(WHITE).bg(SURFACE)),
                Span::styled("●", bold(WHITE).bg(SURFACE)),
                Span::styled(rest, fg(HAIRLINE).bg(SURFACE)),
            ]);
            f.render_widget(Paragraph::new(line), bar_rect);
            push_hit(hits, bar_rect, Action::SeekBar);
        }
        if top.width > lw + rw {
            f.render_widget(
                Paragraph::new(right_t)
                    .alignment(Alignment::Right)
                    .style(fg(ASH).bg(SURFACE)),
                Rect::new(top.right() - rw, bar_y, rw, 1),
            );
        }
    }
}

fn draw_volume_bar_spans(
    volume: i32,
    muted: bool,
    width: usize,
    bg: Color,
    bright: bool,
) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    if muted {
        return vec![Span::styled("─".repeat(width), fg(HAIRLINE).bg(bg))];
    }
    let ratio = (volume.clamp(0, 100) as f64) / 100.0;
    let pos = (ratio * (width.saturating_sub(1)) as f64).round() as usize;
    let done = "━".repeat(pos);
    let rest = "─".repeat(width.saturating_sub(pos + 1));
    let done_style = if bright {
        bold(WHITE).bg(bg)
    } else {
        fg(SILVER).bg(bg)
    };
    let knob_style = if volume == 0 {
        fg(DIM).bg(bg)
    } else {
        bold(WHITE).bg(bg)
    };
    vec![
        Span::styled(done, done_style),
        Span::styled("●", knob_style),
        Span::styled(rest, fg(HAIRLINE).bg(bg)),
    ]
}

fn draw_volume_widget(f: &mut Frame, area: Rect, d: &Deck, bg: Color, hits: &mut Vec<Hit>) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let st = &d.sound;
    let muted = st.muted;
    let active = d.vol_hud_active();
    let lbl_style = if muted {
        fg(ASH).bg(bg)
    } else if active {
        bold(WHITE).bg(bg)
    } else {
        fg(SILVER).bg(bg)
    };
    let pct_text = if muted {
        "MUTE".to_owned()
    } else {
        format!("{:>3}%", st.volume.clamp(0, 100))
    };
    let pct_style = if muted {
        bold(DIM).bg(bg)
    } else if active {
        bold(WHITE).bg(bg)
    } else {
        fg(INK).bg(bg)
    };

    if area.width >= 20 {
        // Wide: `VOL - ━━━━━●─ +  80%`
        let lbl_r = Rect::new(area.x, area.y, 3, 1);
        let down_r = Rect::new(area.x + 4, area.y, 1, 1);
        let bar_w = area.width.saturating_sub(13);
        let bar_r = Rect::new(area.x + 6, area.y, bar_w, 1);
        let up_r = Rect::new(bar_r.right() + 1, area.y, 1, 1);
        let pct_r = Rect::new(area.right().saturating_sub(4), area.y, 4, 1);

        f.render_widget(Paragraph::new("VOL").style(lbl_style), lbl_r);
        f.render_widget(Paragraph::new("-").style(fg(DIM).bg(bg)), down_r);
        f.render_widget(
            Paragraph::new(Line::from(draw_volume_bar_spans(
                st.volume,
                muted,
                bar_w as usize,
                bg,
                active,
            ))),
            bar_r,
        );
        f.render_widget(Paragraph::new("+").style(fg(DIM).bg(bg)), up_r);
        f.render_widget(Paragraph::new(pct_text).style(pct_style), pct_r);

        push_hit(hits, lbl_r, Action::VolMute);
        push_hit(hits, down_r, Action::VolDown);
        push_hit(hits, bar_r, Action::VolBar);
        push_hit(hits, up_r, Action::VolUp);
        push_hit(hits, pct_r, Action::VolMute);
    } else if area.width >= 15 {
        // Medium / Zen: `VOL ━━━━●─  80%`
        let lbl_r = Rect::new(area.x, area.y, 3, 1);
        let bar_w = area.width.saturating_sub(9);
        let bar_r = Rect::new(area.x + 4, area.y, bar_w, 1);
        let pct_r = Rect::new(area.right().saturating_sub(4), area.y, 4, 1);

        f.render_widget(Paragraph::new("VOL").style(lbl_style), lbl_r);
        f.render_widget(
            Paragraph::new(Line::from(draw_volume_bar_spans(
                st.volume,
                muted,
                bar_w as usize,
                bg,
                active,
            ))),
            bar_r,
        );
        f.render_widget(Paragraph::new(pct_text).style(pct_style), pct_r);

        push_hit(hits, lbl_r, Action::VolMute);
        push_hit(hits, bar_r, Action::VolBar);
        push_hit(hits, pct_r, Action::VolMute);
    } else {
        // Compact: `- VOL  80% +`
        let down_r = Rect::new(area.x, area.y, 1, 1);
        let mid_r = Rect::new(area.x + 2, area.y, 8, 1);
        let up_r = Rect::new(area.x + 11, area.y, 1, 1);

        f.render_widget(Paragraph::new("-").style(fg(DIM).bg(bg)), down_r);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("VOL ", lbl_style),
                Span::styled(pct_text, pct_style),
            ])),
            mid_r,
        );
        f.render_widget(Paragraph::new("+").style(fg(DIM).bg(bg)), up_r);

        push_hit(hits, down_r, Action::VolDown);
        push_hit(hits, mid_r, Action::VolMute);
        push_hit(hits, up_r, Action::VolUp);
    }
}

fn draw_volume_hud(f: &mut Frame, anchor: Rect, d: &Deck) {
    if anchor.width < 26 || anchor.height < 4 {
        return;
    }
    let w = 28u16.min(anchor.width.saturating_sub(2));
    let h = 3u16;
    let x = anchor.right().saturating_sub(w + 1);
    let y = anchor.bottom().saturating_sub(h + 1);
    let rect = Rect::new(x, y, w, h);

    let st = &d.sound;
    let muted = st.muted;
    f.render_widget(Clear, rect);
    let border_col = if muted { ASH } else { SILVER };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(fg(border_col).bg(SURFACE))
        .style(Style::default().bg(SURFACE));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    if inner.width < 12 || inner.height == 0 {
        return;
    }
    let bar_w = inner.width.saturating_sub(12) as usize;
    let mut spans = Vec::with_capacity(6);
    spans.push(Span::styled(
        if muted { " MUTE " } else { " VOL  " },
        if muted {
            bold(DIM).bg(SURFACE)
        } else {
            bold(WHITE).bg(SURFACE)
        },
    ));
    spans.extend(draw_volume_bar_spans(
        st.volume, muted, bar_w, SURFACE, true,
    ));
    let readout = if muted {
        " MUTE ".to_owned()
    } else {
        format!(" {:>3}% ", st.volume.clamp(0, 100))
    };
    spans.push(Span::styled(
        readout,
        if muted {
            bold(DIM).bg(SURFACE)
        } else {
            bold(WHITE).bg(SURFACE)
        },
    ));
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(SURFACE)),
        inner,
    );
}

fn draw_help(f: &mut Frame, area: Rect, hits: &mut Vec<Hit>) {
    let inner = Rect::new(
        area.x + 3.min(area.width / 4),
        area.y + 1,
        area.width.saturating_sub(6.min(area.width / 2)),
        area.height.saturating_sub(1),
    );
    if inner.is_empty() {
        return;
    }

    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    f.render_widget(Paragraph::new("Shortcuts").style(bold(WHITE)), head);
    if inner.height < 3 {
        return;
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));

    let rows = [
        (
            "/  Tab  Up/Dn",
            "Search · switch Songs/Albums · recall search history",
        ),
        (
            "1–5   6 / ,",
            "Library · Albums · Playlists · Queue · Lyrics · Settings",
        ),
        (
            "Z   V",
            "Fullscreen Zen · cycle HD / Braille / ASCII / Cassette / Turntable",
        ),
        ("Space  N / P", "Play / pause · next / previous track"),
        (
            "S   O   U",
            "Shuffle · Repeat (Off / Queue / Track) · Radio autoplay",
        ),
        (
            "H  A / D / C",
            "Like · add / remove / clear queue (D dismisses radio)",
        ),
        (
            "Y   T   E",
            "Lyrics · cycle Original / Coding / Word · Rust / Python / JS",
        ),
        (
            "[ / ]   \\",
            "Adjust lyric sync ±0.25s · reset offset · Home snap",
        ),
        ("Left / Right", "Browse albums or seek (step in Settings)"),
        (
            "+ / -   X / 0",
            "Volume ±5% (or Shift+Up/Dn) · mute / unmute",
        ),
        ("R   M   Ctrl-L", "Reload media · toggle motion · sign out"),
        (
            "Mouse",
            "Drag/scroll volume bar · click VOL mute · vinyl +10s / drag scrub",
        ),
        ("?   Esc   Q", "Close help · go back · quit"),
    ];
    let text: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            Line::from(vec![
                Span::styled(format!("{k:16}"), bold(INK)),
                Span::styled(*v, fg(DIM)),
            ])
        })
        .collect();
    f.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }),
        Rect::new(
            inner.x,
            inner.y + 3,
            inner.width,
            inner.height.saturating_sub(3),
        ),
    );
    push_hit(hits, area, Action::Back);
}

fn draw_settings(f: &mut Frame, area: Rect, d: &Deck, hits: &mut Vec<Hit>) {
    let pad_x = 3.min(area.width / 8);
    let inner = Rect::new(
        area.x + pad_x,
        area.y + 1,
        area.width.saturating_sub(pad_x * 2),
        area.height.saturating_sub(1),
    );
    if inner.width < 16 || inner.height < 3 {
        return;
    }

    let head = Rect::new(inner.x, inner.y, inner.width, 1);
    f.render_widget(Paragraph::new("Settings").style(bold(WHITE)), head);
    if inner.width >= 24 {
        let close_lbl = " Esc close ";
        let cw = close_lbl.width() as u16;
        let cr = Rect::new(head.right() - cw, head.y, cw, 1);
        f.render_widget(Paragraph::new(close_lbl).style(fg(ASH).bg(VOID)), cr);
        push_hit(hits, cr, Action::Back);
    }
    hline(f, Rect::new(inner.x, inner.y + 1, inner.width, 1));

    let body = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    if body.is_empty() {
        return;
    }

    let split = body.width >= 88 && body.height >= 8;
    let (list_area, div_area, info_area) = if split {
        let info_w = (body.width * 34 / 100).clamp(28, 40);
        let cols = Layout::horizontal([
            Constraint::Min(44),
            Constraint::Length(1),
            Constraint::Length(info_w),
        ])
        .split(body);
        (cols[0], Some(cols[1]), Some(cols[2]))
    } else {
        (body, None, None)
    };

    enum Row {
        Spacer,
        Section(&'static str),
        Item(usize),
        Note(String),
    }
    let mut rows = Vec::with_capacity(SETTING_ITEMS.len() + 12);
    let mut last_section = "";
    let mut selected_row = 0usize;
    for (idx, item) in SETTING_ITEMS.iter().enumerate() {
        let sec = item.section();
        if sec != last_section {
            if !last_section.is_empty() {
                rows.push(Row::Spacer);
            }
            rows.push(Row::Section(sec));
            last_section = sec;
        }
        if idx == d.settings_cursor {
            selected_row = rows.len();
        }
        rows.push(Row::Item(idx));
    }
    if info_area.is_none() {
        rows.push(Row::Spacer);
        rows.push(Row::Note(format!("Session: {}", d.session_kind)));
        if let Some(dir) = crate::state::config_dir() {
            rows.push(Row::Note(format!("Config:  {}", dir.display())));
        }
    }

    let view_h = list_area.height as usize;
    let start = if rows.len() <= view_h {
        0
    } else {
        let anchor = selected_row.saturating_sub(1);
        anchor
            .saturating_sub(view_h / 2)
            .min(rows.len().saturating_sub(view_h))
    };

    let right_pad = u16::from(split) * 2;
    let row_w = list_area.width.saturating_sub(right_pad);
    for (offset, row) in rows.iter().skip(start).take(view_h).enumerate() {
        let y = list_area.y + offset as u16;
        let rect = Rect::new(list_area.x, y, row_w, 1);
        match row {
            Row::Spacer => (),
            Row::Section(name) => {
                f.render_widget(Paragraph::new(*name).style(bold(ASH).bg(VOID)), rect);
            }
            Row::Note(text) => {
                f.render_widget(
                    Paragraph::new(clip(text, row_w as usize)).style(fg(ASH).bg(VOID)),
                    rect,
                );
            }
            Row::Item(idx) => {
                let item = SETTING_ITEMS[*idx];
                let selected = *idx == d.settings_cursor;
                let val = d.setting_value(item);
                let bg = if selected { WELL } else { VOID };
                f.render_widget(Block::default().style(Style::default().bg(bg)), rect);

                let prefix = if selected { "▸ " } else { "  " };
                let val_block = if item.is_stepper() {
                    format!("< {val} >")
                } else {
                    format!("[ {val} ]")
                };
                let vw = (val_block.width() as u16).min(row_w.saturating_sub(6));
                let key_hint = if !split && row_w >= 58 && item.shortcut() != "—" {
                    format!("  {}", item.shortcut())
                } else {
                    String::new()
                };
                let kw = key_hint.width() as u16;
                let label_room = row_w.saturating_sub(vw + kw + 3) as usize;
                let label_text = format!("{prefix}{}", clip(item.label(), label_room));

                let label_style = if selected {
                    bold(WHITE).bg(bg)
                } else {
                    fg(INK).bg(bg)
                };
                f.render_widget(
                    Paragraph::new(label_text).style(label_style),
                    Rect::new(rect.x, y, row_w.saturating_sub(vw + kw), 1),
                );

                if kw > 0 {
                    f.render_widget(
                        Paragraph::new(key_hint).style(fg(ASH).bg(bg)),
                        Rect::new(rect.right().saturating_sub(vw + kw + 1), y, kw, 1),
                    );
                }

                let val_x = rect.right().saturating_sub(vw + 1);
                let val_r = Rect::new(val_x, y, vw, 1);
                if item.is_stepper() && vw >= 5 {
                    let arrow_style = if selected {
                        bold(WHITE).bg(bg)
                    } else {
                        fg(ASH).bg(bg)
                    };
                    let mid_style = if selected {
                        bold(VOID).bg(SEL_BG)
                    } else {
                        fg(SILVER).bg(bg)
                    };
                    let mid = clip(&format!(" {val} "), vw.saturating_sub(2) as usize);
                    f.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled("<", arrow_style),
                            Span::styled(mid, mid_style),
                            Span::styled(">", arrow_style),
                        ]))
                        .alignment(Alignment::Right),
                        val_r,
                    );
                    push_hit(hits, rect, Action::Setting(*idx, 0));
                    push_hit(hits, Rect::new(val_x, y, 2, 1), Action::Setting(*idx, -1));
                    push_hit(
                        hits,
                        Rect::new(val_r.right().saturating_sub(2), y, 2, 1),
                        Action::Setting(*idx, 1),
                    );
                } else {
                    let btn_style = if selected {
                        pill_active()
                    } else {
                        fg(DIM).bg(bg)
                    };
                    f.render_widget(
                        Paragraph::new(clip(&val_block, vw as usize))
                            .alignment(Alignment::Right)
                            .style(btn_style),
                        val_r,
                    );
                    push_hit(hits, rect, Action::Setting(*idx, 0));
                }
            }
        }
    }

    if let Some(da) = div_area {
        vline(f, da);
    }
    if let Some(ia) = info_area {
        let pad = Rect::new(ia.x + 2, ia.y, ia.width.saturating_sub(2), ia.height);
        if !pad.is_empty() {
            let item = SETTING_ITEMS[d.settings_cursor.min(SETTING_ITEMS.len() - 1)];
            let config_path = crate::state::config_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Unavailable".into());
            let lines = vec![
                Line::styled(item.section(), bold(ASH)),
                Line::styled(item.label(), bold(WHITE)),
                Line::default(),
                Line::styled(item.description(), fg(SILVER)),
                Line::default(),
                Line::from(vec![
                    Span::styled("Shortcut  ", fg(DIM)),
                    Span::styled(item.shortcut(), bold(INK)),
                ]),
                Line::default(),
                Line::styled("─".repeat(pad.width as usize), fg(HAIRLINE)),
                Line::default(),
                Line::styled("DIAGNOSTICS", bold(ASH)),
                Line::from(vec![
                    Span::styled("Session ", fg(DIM)),
                    Span::styled(d.session_kind, fg(SILVER)),
                ]),
                Line::from(vec![
                    Span::styled("Config  ", fg(DIM)),
                    Span::styled(config_path, fg(SILVER)),
                ]),
                Line::from(vec![
                    Span::styled("Saved   ", fg(DIM)),
                    Span::styled(
                        format!(
                            "{} searches · {} offsets",
                            d.search_history_len(),
                            d.lyric_offsets_len()
                        ),
                        fg(SILVER),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("Version ", fg(DIM)),
                    Span::styled(concat!("reloc ", env!("CARGO_PKG_VERSION")), fg(DIM)),
                ]),
            ];
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), pad);
        }
    }
}

fn draw_footer(f: &mut Frame, area: Rect, d: &Deck) {
    if area.is_empty() {
        return;
    }
    f.render_widget(Block::default().style(Style::default().bg(VOID)), area);
    let inner = Rect::new(area.x + 2, area.y, area.width.saturating_sub(4), 1);
    if inner.is_empty() {
        return;
    }

    let notice = if d.live && !d.sound.error.is_empty() {
        d.sound.error.as_str()
    } else {
        d.status.as_str()
    };
    let is_error = d.live && (!d.sound.error.is_empty() || d.catalog_failed);

    let hints = if d.input == Some(Input::Search) {
        "Enter search  ·  Up/Down history  ·  Tab switch type  ·  Esc cancel"
    } else if d.input == Some(Input::Client) {
        "Enter import  ·  Esc cancel"
    } else if d.input == Some(Input::Cookie) {
        "Paste cookie or Copy as cURL  ·  Enter verify  ·  Esc cancel"
    } else if !d.live && d.code.is_some() {
        "B open browser  ·  Esc cancel  ·  Q quit"
    } else if !d.live && d.browser_auth {
        "Complete sign-in in browser window  ·  Esc cancel  ·  Q quit"
    } else if !d.live {
        "Enter browser sign in  ·  C paste cookie  ·  O OAuth  ·  I JSON  ·  Q quit"
    } else if d.help {
        "Esc close  ·  Q quit"
    } else if d.settings {
        "Up/Down select  ·  Left/Right adjust  ·  Enter toggle/run  ·  , / Esc close"
    } else if d.lyrics_open && d.lyric_mode == LyricMode::Coding {
        "T lyric style  ·  E language (Rust/Py/JS)  ·  Click line seek  ·  [ / ] sync  ·  Esc back"
    } else if d.lyrics_open {
        "T lyric style  ·  Click line to seek  ·  [ / ] sync  ·  Z zen  ·  Esc close"
    } else if d.page == Page::Albums {
        "Left/Right browse  ·  Enter open  ·  V art  ·  / search"
    } else if d.page == Page::Queue {
        "Enter play  ·  A queue  ·  D dismiss  ·  C clear  ·  R refresh radio  ·  U autoplay"
    } else if d.page == Page::Playlists {
        "Up/Down select  ·  Enter open  ·  / search  ·  ? help"
    } else if matches!(d.page, Page::Release | Page::Playlist) {
        "Enter play  ·  A queue  ·  Esc back  ·  Y lyrics"
    } else {
        "/ search  ·  Space play  ·  + / - vol  ·  X mute  ·  Y lyrics  ·  ? help"
    };

    if !notice.is_empty() {
        let prefix = if is_error { "! " } else { "" };
        let msg = format!("{prefix}{notice}");
        let style = if is_error { bold(WHITE) } else { fg(DIM) };
        f.render_widget(
            Paragraph::new(clip(&msg, inner.width as usize)).style(style),
            inner,
        );
    } else {
        f.render_widget(
            Paragraph::new(clip(hints, inner.width as usize)).style(fg(ASH)),
            inner,
        );
    }
}

pub fn draw(
    f: &mut Frame,
    d: &Deck,
    m: &Media,
    hits: &mut Vec<Hit>,
    disc_hit: &mut sleeve::DiscHit,
) {
    hits.clear();
    *disc_hit = sleeve::DiscHit::default();
    let a = f.area();
    f.render_widget(Block::default().style(fg(INK).bg(VOID)), a);

    if a.width < 32 || a.height < 9 {
        f.render_widget(
            Paragraph::new(" RELOC\n Resize terminal to at least 32x9\n Q to quit")
                .style(fg(SILVER).bg(VOID)),
            a,
        );
        return;
    }

    if d.live && d.zen && !d.help && !d.settings {
        draw_zen(f, a, d, m, hits, disc_hit);
        return;
    }

    let search_h = if !d.live || d.help || d.settings {
        0
    } else if a.height >= 16 {
        2
    } else {
        1
    };

    let transport_h = if d.live && !d.help && (!d.settings || a.height >= 16) {
        if a.height >= 15 { 3 } else { 2 }
    } else {
        0
    };

    let gate_input_h = u16::from(!d.live && matches!(d.input, Some(Input::Client | Input::Cookie)));

    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(search_h),
        Constraint::Min(4),
        Constraint::Length(transport_h),
        Constraint::Length(1),
        Constraint::Length(gate_input_h),
    ])
    .split(a);

    draw_header(f, parts[0], d, hits);

    if search_h > 0 {
        draw_search_bar(f, parts[1], d, hits);
    }

    if !d.live {
        draw_gate(f, parts[2], d, hits);
    } else if d.help {
        draw_help(f, parts[2], hits);
    } else if d.settings {
        draw_settings(f, parts[2], d, hits);
    } else if d.lyrics_open {
        draw_lyrics(f, parts[2], d, m, hits, disc_hit);
    } else if d.page == Page::Albums {
        draw_albums_shelf(f, parts[2], d, m, hits);
    } else if parts[2].width >= 78 {
        let stage_w = (parts[2].width * 44 / 100).clamp(32, 56);
        let cols = Layout::horizontal([
            Constraint::Min(34),
            Constraint::Length(1),
            Constraint::Length(stage_w),
        ])
        .split(parts[2]);
        if d.page == Page::Playlists {
            draw_playlists(f, cols[0], d, hits);
        } else if d.page == Page::Queue {
            draw_queue(f, cols[0], d, hits);
        } else {
            draw_track_list(f, cols[0], d, hits);
        }
        vline(f, cols[1]);
        draw_stage(f, cols[2], parts[2], d, m, hits, disc_hit);
    } else if d.page == Page::Playlists {
        draw_playlists(f, parts[2], d, hits);
    } else if d.page == Page::Queue {
        draw_queue(f, parts[2], d, hits);
    } else {
        draw_track_list(f, parts[2], d, hits);
    }
    if d.sparkles && !d.settings {
        sleeve::draw_sparkles(f, parts[2], d.frame, VOID, d.audio_energy());
    }

    if d.live && !d.help && d.vol_hud_active() {
        draw_volume_hud(f, parts[2], d);
    }

    if transport_h > 0 {
        draw_transport(f, parts[3], d, hits);
    }

    draw_footer(f, parts[4], d);

    if gate_input_h > 0 {
        let r = parts[5];
        let is_cookie = d.input == Some(Input::Cookie);
        let label = if is_cookie {
            " Cookie / cURL > "
        } else {
            " OAuth JSON path > "
        };
        let lw = label.width() as u16;
        let room = r.width.saturating_sub(lw);
        f.render_widget(Clear, r);
        if is_cookie {
            // Never echo raw session cookies onto the terminal surface.
            let len = d.editor.value.len();
            let shown = if len == 0 {
                String::new()
            } else {
                let dots = "•".repeat(len.min(18));
                format!("{dots} ({len} bytes)")
            };
            let caret = shown.width() as u16;
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(label, pill_active()),
                    Span::styled(clip(&shown, room as usize), bold(WHITE).bg(WELL)),
                ]))
                .style(Style::default().bg(WELL)),
                r,
            );
            f.set_cursor_position((r.x + lw + caret.min(room.saturating_sub(1)), r.y));
        } else {
            let (visible, caret) = d.editor.window(room);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(label, pill_active()),
                    Span::styled(clip(visible, room as usize), bold(WHITE).bg(WELL)),
                ]))
                .style(Style::default().bg(WELL)),
                r,
            );
            f.set_cursor_position((r.x + lw + caret.min(room.saturating_sub(1)), r.y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        music::{Album, Playlist, Track},
        state::ArtMode,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn render_buf(w: u16, h: u16, d: &Deck, m: &Media) -> (ratatui::buffer::Buffer, Vec<Hit>) {
        let mut hits = Vec::new();
        let mut disc = sleeve::DiscHit::default();
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| draw(f, d, m, &mut hits, &mut disc))
            .unwrap();
        (terminal.backend().buffer().clone(), hits)
    }

    fn assert_pure_monochrome(buf: &ratatui::buffer::Buffer) {
        for cell in &buf.content {
            for color in [cell.fg, cell.bg] {
                if let Color::Rgb(r, g, b) = color {
                    assert_eq!((r, g), (g, b), "non-monochrome RGB({r},{g},{b})");
                }
            }
        }
    }

    fn assert_monochrome_outside(buf: &ratatui::buffer::Buffer, allowed: Rect) {
        let area = buf.area;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let cell = &buf[(x, y)];
                // Keep EVERY background pixel pure neutral black/gray (no blue/colored background).
                if let Color::Rgb(r, g, b) = cell.bg {
                    assert_eq!(
                        (r, g),
                        (g, b),
                        "non-neutral background at ({x},{y}): RGB({r},{g},{b}) '{}'",
                        cell.symbol()
                    );
                }
                let inside =
                    x >= allowed.x && x < allowed.right() && y >= allowed.y && y < allowed.bottom();
                if inside {
                    continue;
                }
                if let Color::Rgb(r, g, b) = cell.fg {
                    assert_eq!(
                        (r, g),
                        (g, b),
                        "non-monochrome pixel outside Coding pane at ({x},{y}): RGB({r},{g},{b}) '{}'",
                        cell.symbol()
                    );
                }
            }
        }
    }

    fn assert_has_syntax_color(buf: &ratatui::buffer::Buffer, pane: Rect) {
        let mut colored = 0usize;
        for y in pane.y..pane.bottom() {
            for x in pane.x..pane.right() {
                let cell = &buf[(x, y)];
                if let Color::Rgb(r, g, b) = cell.fg {
                    if r != g || g != b {
                        colored += 1;
                    }
                }
            }
        }
        assert!(
            colored >= 10,
            "expected Prettier syntax colors inside Coding pane, found only {colored} colored cells"
        );
    }

    fn text_of(buf: &ratatui::buffer::Buffer) -> String {
        buf.content.iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn gate_is_strictly_monochrome_and_renders_3d_logo() {
        let mut d = Deck::new_for_test();
        d.busy = false;
        let m = Media::new();
        let (buf, _) = render_buf(100, 30, &d, &m);
        assert_pure_monochrome(&buf);
        let txt = text_of(&buf);
        assert!(txt.contains("RELOC") && txt.contains("Sign in to YouTube Music"));
    }

    #[test]
    fn synced_lyrics_emit_seek_hits_and_plain_lyrics_never_fake_timing() {
        let mut d = Deck::new_for_test();
        d.live = true;
        d.busy = false;
        d.lyrics_open = true;
        d.queue.tracks.push(Track {
            video_id: "abcdefghijk".into(),
            title: "Midnight Groove".into(),
            artist: "Mono Trio".into(),
            album: Some("Darkroom".into()),
            cover: None,
            duration_secs: Some(180),
        });
        d.queue.current = Some(0);
        d.sound.state = State::Playing;
        d.sound.elapsed = 12.5;
        d.sound.duration = 180.0;

        let mut m = Media::new();
        m.seed_sheet(
            &d,
            Lyrics::Synced(vec![
                Cue {
                    ms: 4000,
                    text: "First verse line".into(),
                },
                Cue {
                    ms: 10000,
                    text: "Active chorus line".into(),
                },
                Cue {
                    ms: 20000,
                    text: "Upcoming line".into(),
                },
            ]),
        );
        let (buf, hits) = render_buf(110, 28, &d, &m);
        assert_pure_monochrome(&buf);
        let txt = text_of(&buf);
        assert!(txt.contains("Synced"));
        assert!(txt.contains("Active chorus line"));
        assert!(hits.iter().any(|h| h.action == Action::SeekLyric(10000)));

        let mut plain_media = Media::new();
        plain_media.seed_sheet(
            &d,
            Lyrics::Plain(vec!["Unmarked line one".into(), "Unmarked line two".into()]),
        );
        let (buf_plain, hits_plain) = render_buf(110, 28, &d, &plain_media);
        assert_pure_monochrome(&buf_plain);
        let plain_txt = text_of(&buf_plain);
        assert!(plain_txt.contains("Plain · no timing"));
        assert!(plain_txt.contains("Unmarked line one"));
        assert!(
            !hits_plain
                .iter()
                .any(|h| matches!(h.action, Action::SeekLyric(_)))
        );
    }

    #[test]
    fn albums_playlists_and_zen_render_cleanly_at_all_sizes() {
        let mut d = Deck::new_for_test();
        d.live = true;
        d.busy = false;
        d.page = Page::Albums;
        d.albums = vec![
            Album {
                id: "MPREb_1".into(),
                title: "Noir Sessions".into(),
                artist: "Mono".into(),
                cover: None,
            },
            Album {
                id: "MPREb_2".into(),
                title: "Silver Pressing".into(),
                artist: "Duo".into(),
                cover: None,
            },
        ];
        d.playlists = vec![Playlist {
            id: "PL123".into(),
            title: "Late Night".into(),
            count: Some(24),
            cover: None,
        }];
        let m = Media::new();
        for (w, h) in [(24, 7), (34, 12), (80, 24), (140, 38)] {
            let (buf, _) = render_buf(w, h, &d, &m);
            assert_pure_monochrome(&buf);
        }
        let (buf, hits) = render_buf(110, 30, &d, &m);
        let txt = text_of(&buf);
        assert!(txt.contains("Noir Sessions") && txt.contains("Songs") && txt.contains("Albums"));
        assert!(hits.iter().any(|h| h.action == Action::Item(0)));
        assert!(hits.iter().any(|h| matches!(h.action, Action::Search(_))));

        d.page = Page::Playlists;
        let (pbuf, _) = render_buf(110, 30, &d, &m);
        assert_pure_monochrome(&pbuf);
        assert!(text_of(&pbuf).contains("Late Night"));

        d.zen = true;
        let (zbuf, _) = render_buf(110, 30, &d, &m);
        assert_pure_monochrome(&zbuf);
    }

    #[test]
    fn renders_all_screens_with_real_ascii_and_braille_covers_in_monochrome() {
        use image::{DynamicImage, GrayImage, ImageFormat, Luma};
        use std::io::Cursor;

        fn synth_cover(seed: u32) -> sleeve::Cover {
            let img = GrayImage::from_fn(96, 96, |x, y| {
                let fx = x as f32 / 96. - 0.5;
                let fy = y as f32 / 96. - 0.5;
                let r = (fx * fx + fy * fy).sqrt();
                let v = match seed {
                    0 => {
                        let head = ((fx * 2.1).powi(2) + ((fy + 0.14) * 1.9).powi(2)).sqrt();
                        let shoulders = ((fx * 1.15).powi(2) + ((fy - 0.36) * 2.2).powi(2)).sqrt();
                        if head < 0.38 || shoulders < 0.48 {
                            let rim = (1. - (fx + 0.25).abs() * 2.4).clamp(0., 1.);
                            (22. + rim * 195.) as u8
                        } else {
                            ((1. - r * 1.4).clamp(0.1, 1.) * 165.) as u8
                        }
                    }
                    1 => {
                        if fx.abs() + fy.abs() < 0.36 {
                            if fx > fy { 238 } else { 88 }
                        } else {
                            (18. + (fy + 0.5) * 95.) as u8
                        }
                    }
                    _ => {
                        if (r - 0.28).abs() < 0.05 {
                            248
                        } else if r < 0.25 {
                            18
                        } else {
                            ((1. - r).clamp(0.05, 1.) * 130.) as u8
                        }
                    }
                };
                Luma([v])
            });
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::ImageLuma8(img)
                .write_to(&mut bytes, ImageFormat::Png)
                .unwrap();
            sleeve::decode(&bytes.into_inner()).unwrap()
        }

        let mut m = Media::new();
        m.seed_cover("https://lh3.googleusercontent.com/c0", synth_cover(0));
        m.seed_cover("https://lh3.googleusercontent.com/c1", synth_cover(1));
        m.seed_cover("https://lh3.googleusercontent.com/c2", synth_cover(2));

        let mut d_lib = Deck::new_for_test();
        d_lib.live = true;
        d_lib.busy = false;
        d_lib.frame = 34;
        d_lib.entered_at = 28;
        d_lib.page = Page::Queue;
        d_lib.shuffle = true;
        d_lib.repeat = Repeat::All;
        d_lib.liked.insert("aaaaaaaaaaa".into(), true);
        d_lib.bands = Some([
            0.9, 0.85, 0.78, 0.72, 0.65, 0.58, 0.52, 0.48, 0.62, 0.74, 0.68, 0.55, 0.46, 0.40,
            0.35, 0.30, 0.42, 0.56, 0.64, 0.52, 0.38, 0.30, 0.24, 0.22, 0.28, 0.34, 0.26, 0.20,
            0.16, 0.14, 0.12, 0.10,
        ]);
        d_lib.queue.tracks = vec![
            Track {
                video_id: "aaaaaaaaaaa".into(),
                title: "Nocturne in Monochrome".into(),
                artist: "Velvet Press".into(),
                album: Some("Darkroom Tape".into()),
                cover: Some("https://lh3.googleusercontent.com/c0".into()),
                duration_secs: Some(218),
            },
            Track {
                video_id: "bbbbbbbbbbb".into(),
                title: "Analog Rain".into(),
                artist: "Kite & Spindle".into(),
                album: Some("Silver Grooves".into()),
                cover: Some("https://lh3.googleusercontent.com/c1".into()),
                duration_secs: Some(194),
            },
            Track {
                video_id: "ccccccccccc".into(),
                title: "Midnight Signal".into(),
                artist: "Orbit Radio".into(),
                album: Some("Eclipse".into()),
                cover: Some("https://lh3.googleusercontent.com/c2".into()),
                duration_secs: Some(246),
            },
        ];
        d_lib.queue.current = Some(0);
        d_lib.cursor = 0;
        d_lib.sound.state = State::Playing;
        d_lib.sound.elapsed = 74.2;
        d_lib.sound.duration = 218.0;
        d_lib.status.clear();
        m.seed_sheet(
            &d_lib,
            Lyrics::Synced(vec![
                Cue {
                    ms: 60000,
                    text: "Shadows drift across the spinning black vinyl".into(),
                },
                Cue {
                    ms: 68000,
                    text: "Needle drops softly into silver grooves".into(),
                },
                Cue {
                    ms: 72000,
                    text: "Every quiet note echoes through the monochrome night".into(),
                },
                Cue {
                    ms: 79000,
                    text: "Wait for the chorus in thirty-three revolutions".into(),
                },
                Cue {
                    ms: 86000,
                    text: "Stillness remains when the tonearm lifts".into(),
                },
            ]),
        );

        let mut hit1 = sleeve::DiscHit::default();
        let mut t1 = Terminal::new(TestBackend::new(118, 30)).unwrap();
        t1.draw(|f| draw(f, &d_lib, &m, &mut Vec::new(), &mut hit1))
            .unwrap();
        let b1 = t1.backend().buffer().clone();
        assert_pure_monochrome(&b1);
        assert!(hit1.pullable && !hit1.bounds.is_empty());

        // Pulled-out floating 3D vinyl mid-drag across canvas + rotary scrub HUD
        let px = hit1.bounds.x + hit1.bounds.width / 2;
        let py = hit1.bounds.y + hit1.bounds.height / 2;
        assert!(d_lib.disc_down(px, py, false, hit1));
        assert!(d_lib.disc_drag(px.saturating_sub(26), py.saturating_sub(2)));
        assert!(d_lib.disc_drag(px.saturating_sub(24), py + 3));
        let (b_pull, _) = render_buf(118, 30, &d_lib, &m);
        assert_pure_monochrome(&b_pull);
        assert!(d_lib.disc_up());

        // 3D Cassette deck mode
        d_lib.reset_vinyl_for_test();
        d_lib.art_mode = ArtMode::Cassette;
        d_lib.sound.elapsed = 172.0;
        let mut hit_cass = sleeve::DiscHit::default();
        let mut tc = Terminal::new(TestBackend::new(118, 30)).unwrap();
        tc.draw(|f| draw(f, &d_lib, &m, &mut Vec::new(), &mut hit_cass))
            .unwrap();
        let b_cass = tc.backend().buffer().clone();
        assert_pure_monochrome(&b_cass);
        assert!(!hit_cass.pullable && hit_cass.cx2.is_some());

        // 3D Turntable mode
        d_lib.art_mode = ArtMode::Turntable;
        let (b_tt, _) = render_buf(118, 30, &d_lib, &m);
        assert_pure_monochrome(&b_tt);

        // High-res HD Mono + Fullscreen Zen mode with liquid synced lyrics
        d_lib.sound.elapsed = 74.2;
        d_lib.zen = true;
        d_lib.art_mode = ArtMode::Hd;
        let (b_zen_hd, _) = render_buf(118, 30, &d_lib, &m);
        assert_pure_monochrome(&b_zen_hd);

        // High-res Braille + Fullscreen Zen mode
        d_lib.art_mode = ArtMode::Braille;
        let (b2, _) = render_buf(118, 30, &d_lib, &m);
        assert_pure_monochrome(&b2);

        // Playlists view + ASCII HD
        d_lib.zen = false;
        d_lib.art_mode = ArtMode::Ascii;
        d_lib.page = Page::Playlists;
        d_lib.playlists = vec![
            Playlist {
                id: "PL1".into(),
                title: "Darkroom Late Night".into(),
                count: Some(42),
                cover: Some("https://lh3.googleusercontent.com/c0".into()),
            },
            Playlist {
                id: "PL2".into(),
                title: "Analog Essentials".into(),
                count: Some(18),
                cover: Some("https://lh3.googleusercontent.com/c1".into()),
            },
            Playlist {
                id: "PL3".into(),
                title: "Focus Mono".into(),
                count: Some(64),
                cover: Some("https://lh3.googleusercontent.com/c2".into()),
            },
        ];
        let (b3, _) = render_buf(118, 30, &d_lib, &m);
        assert_pure_monochrome(&b3);
    }

    #[test]
    fn coding_mode_prettier_colors_no_spoilers_output_and_monochrome_shell() {
        let mut d = Deck::new_for_test();
        d.live = true;
        d.busy = false;
        d.lyrics_open = true;
        d.frame = 12;
        d.queue.tracks.push(Track {
            video_id: "abcdefghijk".into(),
            title: "Midnight Groove".into(),
            artist: "Mono Trio".into(),
            album: Some("Darkroom".into()),
            cover: None,
            duration_secs: Some(180),
        });
        d.queue.current = Some(0);
        d.sound.state = State::Playing;
        d.sound.duration = 180.0;
        d.status.clear();

        // Exact Coding canvas bounds inside 122x28 split Lyrics layout:
        // header(1) + search(2) = y=3; side=48 + divider(1) = x=49; inner(+2,+1,-4,-1); canvas(+0,+2,-0,-2).
        let coding_pane = Rect::new(51, 6, 69, 18);

        let mut m = Media::new();
        m.seed_sheet(
            &d,
            Lyrics::Synced(vec![
                Cue {
                    ms: 60000,
                    text: "Shadows drift across the spinning vinyl".into(),
                },
                Cue {
                    ms: 66000,
                    text: "Needle drops softly into silver grooves".into(),
                },
                Cue {
                    ms: 72000,
                    text: "Every quiet note echoes through the night".into(),
                },
                Cue {
                    ms: 79000,
                    text: "Wait for the chorus in monochrome light".into(),
                },
                Cue {
                    ms: 85000,
                    text: "".into(),
                },
                Cue {
                    ms: 90000,
                    text: "Stillness remains when the tonearm lifts".into(),
                },
            ]),
        );

        // 1. Original mode — strictly pure monochrome everywhere
        d.lyric_mode = LyricMode::Original;
        d.sound.elapsed = 74.8;
        let (b_orig, h_orig) = render_buf(122, 28, &d, &m);
        assert_pure_monochrome(&b_orig);
        assert!(
            h_orig
                .iter()
                .any(|h| h.action == Action::SetLyricMode(LyricMode::Coding))
        );

        // 2a. Coding · Rust intro before vocals (elapsed < 60.0) — completely blank, zero spoilers
        d.lyric_mode = LyricMode::Coding;
        d.code_lang = CodeLang::Rust;
        d.sound.elapsed = 10.0;
        let (b_intro, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_intro, coding_pane);
        assert_has_syntax_color(&b_intro, coding_pane);
        let intro_txt = text_of(&b_intro);
        assert!(intro_txt.contains("READY"));
        assert!(intro_txt.contains("fn midnight_groove"));
        assert!(
            intro_txt.contains(" 1 │") && intro_txt.contains(" 2 │") && intro_txt.contains(" 3 │")
        );
        assert!(!intro_txt.contains("Shadows drift"));
        assert!(!intro_txt.contains("Needle drops"));
        assert!(!intro_txt.contains("OUTPUT"));

        // 2b. Coding · Rust mid-typing from 0 (at 72.0 -> 73.9s into cue 2)
        d.sound.elapsed = 73.9;
        let (b_rs_mid, h_rs) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_rs_mid, coding_pane);
        assert_has_syntax_color(&b_rs_mid, coding_pane);
        let rs_txt = text_of(&b_rs_mid);
        assert!(rs_txt.contains("midnight_groove.rs"));
        assert!(rs_txt.contains("INSERT"));
        assert!(rs_txt.contains("fn midnight_groove"));
        assert!(rs_txt.contains("Shadows drift"));
        assert!(rs_txt.contains("Needle drops"));
        assert!(rs_txt.contains("OUTPUT") && rs_txt.contains("stdout"));
        assert!(rs_txt.contains("cargo run -q -- midnight_groove.rs"));
        assert!(!rs_txt.contains("through the night")); // still typing active line from 0!
        assert!(!rs_txt.contains("Wait for the chorus")); // zero upcoming cue spoilers!
        assert!(!rs_txt.contains("Stillness remains"));
        assert!(h_rs.iter().any(|h| h.action == Action::SeekLyric(72000)));
        assert!(
            h_rs.iter()
                .any(|h| h.action == Action::SetCodeLang(CodeLang::Python))
        );

        // Pausing mid-line must NOT spoil the untyped second half of the active cue
        d.sound.state = State::Paused;
        let (b_rs_paused, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_rs_paused, coding_pane);
        let paused_txt = text_of(&b_rs_paused);
        assert!(paused_txt.contains("PAUSED"));
        assert!(!paused_txt.contains("through the night"));
        assert!(!paused_txt.contains("Wait for the chorus"));
        d.sound.state = State::Playing;

        // Coding · Rust at cue start (elapsed == 72.0s) starts at 0 chars typed
        d.sound.elapsed = 72.0;
        let (b_rs_zero, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_rs_zero, coding_pane);
        let zero_txt = text_of(&b_rs_zero);
        assert!(!zero_txt.contains("Every quiet note"));
        assert!(!zero_txt.contains("Wait for the chorus"));

        // 2c. Coding · Rust end-of-song (final cue at 90s finished typing by 94.5s)
        d.sound.elapsed = 94.5;
        let (b_rs_done, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_rs_done, coding_pane);
        assert_has_syntax_color(&b_rs_done, coding_pane);
        let done_rs = text_of(&b_rs_done);
        assert!(done_rs.contains("DONE"));
        assert!(done_rs.contains(" 9 │ }"));
        assert!(done_rs.contains("OUTPUT") && done_rs.contains("0 errors"));
        assert!(done_rs.contains("Finished") && done_rs.contains("5 lines"));
        assert!(done_rs.contains("exit code 0 (3:00)"));

        // 3. Coding · Python (mid-typing + end-of-song invocation)
        d.code_lang = CodeLang::Python;
        d.sound.elapsed = 74.9;
        let (b_py, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_py, coding_pane);
        assert_has_syntax_color(&b_py, coding_pane);
        let py_txt = text_of(&b_py);
        assert!(py_txt.contains("midnight_groove.py") && py_txt.contains("def midnight_groove"));
        assert!(py_txt.contains("python3 midnight_groove.py"));
        assert!(!py_txt.contains("Wait for the chorus"));

        d.sound.elapsed = 94.5;
        let (b_py_done, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_py_done, coding_pane);
        let py_done = text_of(&b_py_done);
        assert!(py_done.contains("DONE") && py_done.contains("midnight_groove(\"live\")"));
        assert!(py_done.contains("exit code 0"));

        // 4. Coding · JavaScript (mid-typing + end-of-song closing brace)
        d.code_lang = CodeLang::JavaScript;
        d.sound.elapsed = 75.4;
        let (b_js, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_js, coding_pane);
        assert_has_syntax_color(&b_js, coding_pane);
        let js_txt = text_of(&b_js);
        assert!(
            js_txt.contains("midnight_groove.js")
                && js_txt.contains("async function midnightGroove")
        );
        assert!(js_txt.contains("node midnight_groove.js"));
        assert!(!js_txt.contains("Wait for the chorus"));

        d.sound.elapsed = 94.5;
        let (b_js_done, _) = render_buf(122, 28, &d, &m);
        assert_monochrome_outside(&b_js_done, coding_pane);
        let js_done = text_of(&b_js_done);
        assert!(js_done.contains("DONE") && js_done.contains(" 9 │ }"));
        assert!(js_done.contains("exit code 0"));

        // Coding · Plain lyrics must stay honest READONLY with zero seek hits & monochrome shell
        let mut mp = Media::new();
        mp.seed_sheet(
            &d,
            Lyrics::Plain(vec![
                "Untimed code line one".into(),
                "Untimed line two".into(),
            ]),
        );
        let (b_plain, h_plain) = render_buf(122, 28, &d, &mp);
        assert_monochrome_outside(&b_plain, coding_pane);
        assert_has_syntax_color(&b_plain, coding_pane);
        assert!(text_of(&b_plain).contains("READONLY"));
        assert!(
            !h_plain
                .iter()
                .any(|h| matches!(h.action, Action::SeekLyric(_)))
        );

        // Narrow Coding check: shell stays monochrome
        let (b_narrow_code, _) = render_buf(62, 20, &d, &m);
        assert_monochrome_outside(&b_narrow_code, Rect::new(2, 6, 58, 10));

        // 5. Word ("per-kata") mode — strictly pure monochrome everywhere
        d.lyric_mode = LyricMode::Word;
        d.sound.elapsed = 75.2;
        let (b_word, h_word) = render_buf(122, 28, &d, &m);
        assert_pure_monochrome(&b_word);
        let word_txt = text_of(&b_word);
        assert!(word_txt.contains("echoes"));
        assert!(h_word.iter().any(|h| h.action == Action::SeekLyric(72000)));

        // Narrow Word terminal fallback check — strictly pure monochrome
        let (b_narrow, _) = render_buf(62, 20, &d, &m);
        assert_pure_monochrome(&b_narrow);
    }

    #[test]
    fn volume_bar_mute_zen_and_hud_are_interactive_and_monochrome() {
        let mut d = Deck::new_for_test();
        d.live = true;
        d.busy = false;
        d.status.clear();
        d.queue.tracks.push(Track {
            video_id: "abcdefghijk".into(),
            title: "Midnight Groove".into(),
            artist: "Mono Trio".into(),
            album: Some("Darkroom".into()),
            cover: None,
            duration_secs: Some(180),
        });
        d.queue.current = Some(0);
        d.sound.state = State::Playing;
        let m = Media::new();

        // Wide transport: full interactive slider + +/- + mute + readout
        let (b_wide, h_wide) = render_buf(118, 28, &d, &m);
        assert_pure_monochrome(&b_wide);
        let wide_txt = text_of(&b_wide);
        assert!(wide_txt.contains("VOL") && wide_txt.contains("80%"));
        assert!(h_wide.iter().any(|h| h.action == Action::VolBar));
        assert!(h_wide.iter().any(|h| h.action == Action::VolMute));
        assert!(h_wide.iter().any(|h| h.action == Action::VolDown));
        assert!(h_wide.iter().any(|h| h.action == Action::VolUp));

        // Medium transport: interactive slider + mute
        let (b_med, h_med) = render_buf(78, 24, &d, &m);
        assert_pure_monochrome(&b_med);
        assert!(h_med.iter().any(|h| h.action == Action::VolBar));
        assert!(h_med.iter().any(|h| h.action == Action::VolMute));

        // Compact transport: - VOL 80% +
        let (b_small, h_small) = render_buf(46, 20, &d, &m);
        assert_pure_monochrome(&b_small);
        assert!(h_small.iter().any(|h| h.action == Action::VolDown));
        assert!(h_small.iter().any(|h| h.action == Action::VolMute));
        assert!(h_small.iter().any(|h| h.action == Action::VolUp));

        // Adjusting volume activates transient darkroom Volume HUD (still pure monochrome)
        d.volume(-15);
        assert_eq!(d.sound.volume, 65);
        assert!(d.vol_hud_active());
        let (b_hud, _) = render_buf(118, 28, &d, &m);
        assert_pure_monochrome(&b_hud);
        assert!(text_of(&b_hud).contains("65%"));

        // Muted state renders MUTE cleanly in both transport & Zen mode
        d.toggle_mute();
        assert!(d.sound.muted);
        let (b_muted, _) = render_buf(118, 28, &d, &m);
        assert_pure_monochrome(&b_muted);
        assert!(text_of(&b_muted).contains("MUTE"));

        d.zen = true;
        let (b_zen, h_zen) = render_buf(118, 28, &d, &m);
        assert_pure_monochrome(&b_zen);
        assert!(text_of(&b_zen).contains("MUTE"));
        assert!(h_zen.iter().any(|h| h.action == Action::VolBar));
        assert!(h_zen.iter().any(|h| h.action == Action::VolMute));
    }
}
