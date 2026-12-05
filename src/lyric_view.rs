//! Alternate visual lyric renderers:
//! - **Coding** mode: authentic pure-monochrome IDE typewriter buffer in Rust, Python, or JS.
//! - **Word** mode: syllable/length-weighted word-by-word spotlight with crisp 3-row block font.
//!
//! Strictly adheres to Reloc's pure grayscale palette (`Color::Rgb(v, v, v)`) and honest timing
//! rules (plain lyrics never fabricate timestamps or typewriter progress).

use crate::{
    audio::State,
    deck::Deck,
    lyrics::{self, Cue},
    screen::{Action, Hit, clip, interlude_orb_spans, lyric_cue_hairline, push_hit, wrap_lines},
    state::CodeLang,
};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const VOID: Color = Color::Rgb(6, 6, 6);
const SURFACE: Color = Color::Rgb(12, 12, 12);
const ACTIVE_ROW_BG: Color = Color::Rgb(18, 18, 18);
const WELL: Color = Color::Rgb(26, 26, 26);
const FLASH_BG: Color = Color::Rgb(46, 46, 46);
const GUTTER_RULE: Color = Color::Rgb(34, 34, 34);
const ASH: Color = Color::Rgb(78, 78, 78);
const DIM: Color = Color::Rgb(132, 132, 132);
const SILVER: Color = Color::Rgb(192, 192, 192);
const WHITE: Color = Color::Rgb(255, 255, 255);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Kw,
    Ident,
    Type,
    Punct,
    Str,
    Comment,
    Plain,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowTone {
    Header,
    Past,
    Active,
    Upcoming,
    PlainDoc,
}

fn tok_style(tok: Tok, tone: RowTone, bg: Color, flash: bool) -> Style {
    let base_bg = if flash { FLASH_BG } else { bg };
    let st = match tone {
        RowTone::Active => match tok {
            Tok::Kw => Style::default()
                .fg(Color::Rgb(188, 188, 188))
                .add_modifier(Modifier::BOLD),
            Tok::Ident => Style::default().fg(Color::Rgb(212, 212, 212)),
            Tok::Type => Style::default()
                .fg(Color::Rgb(158, 158, 158))
                .add_modifier(Modifier::ITALIC),
            Tok::Punct => Style::default().fg(Color::Rgb(120, 120, 120)),
            Tok::Str => Style::default().fg(WHITE).add_modifier(Modifier::BOLD),
            Tok::Comment => Style::default()
                .fg(Color::Rgb(132, 132, 132))
                .add_modifier(Modifier::ITALIC),
            Tok::Plain => Style::default().fg(Color::Rgb(220, 220, 220)),
        },
        RowTone::Past | RowTone::PlainDoc => match tok {
            Tok::Kw => Style::default()
                .fg(Color::Rgb(126, 126, 126))
                .add_modifier(Modifier::BOLD),
            Tok::Ident => Style::default().fg(Color::Rgb(144, 144, 144)),
            Tok::Type => Style::default()
                .fg(Color::Rgb(110, 110, 110))
                .add_modifier(Modifier::ITALIC),
            Tok::Punct => Style::default().fg(Color::Rgb(78, 78, 78)),
            Tok::Str => Style::default().fg(if tone == RowTone::PlainDoc {
                Color::Rgb(210, 210, 210)
            } else {
                Color::Rgb(178, 178, 178)
            }),
            Tok::Comment => Style::default()
                .fg(Color::Rgb(82, 82, 82))
                .add_modifier(Modifier::ITALIC),
            Tok::Plain => Style::default().fg(Color::Rgb(150, 150, 150)),
        },
        RowTone::Header => match tok {
            Tok::Kw => Style::default()
                .fg(Color::Rgb(112, 112, 112))
                .add_modifier(Modifier::BOLD),
            Tok::Ident => Style::default().fg(Color::Rgb(140, 140, 140)),
            Tok::Type => Style::default()
                .fg(Color::Rgb(98, 98, 98))
                .add_modifier(Modifier::ITALIC),
            Tok::Punct => Style::default().fg(Color::Rgb(70, 70, 70)),
            Tok::Str => Style::default().fg(Color::Rgb(150, 150, 150)),
            Tok::Comment => Style::default()
                .fg(Color::Rgb(92, 92, 92))
                .add_modifier(Modifier::ITALIC),
            Tok::Plain => Style::default().fg(Color::Rgb(110, 110, 110)),
        },
        RowTone::Upcoming => match tok {
            Tok::Kw => Style::default().fg(Color::Rgb(54, 54, 54)),
            Tok::Ident => Style::default().fg(Color::Rgb(58, 58, 58)),
            Tok::Type => Style::default().fg(Color::Rgb(48, 48, 48)),
            Tok::Punct => Style::default().fg(Color::Rgb(40, 40, 40)),
            Tok::Str => Style::default().fg(Color::Rgb(66, 66, 66)),
            Tok::Comment => Style::default()
                .fg(Color::Rgb(46, 46, 46))
                .add_modifier(Modifier::ITALIC),
            Tok::Plain => Style::default().fg(Color::Rgb(48, 48, 48)),
        },
    };
    st.bg(base_bg)
}

fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "fn" | "let"
            | "mut"
            | "if"
            | "else"
            | "match"
            | "loop"
            | "for"
            | "in"
            | "while"
            | "return"
            | "async"
            | "await"
            | "type"
            | "struct"
            | "enum"
            | "impl"
            | "pub"
            | "mod"
            | "use"
            | "self"
            | "super"
            | "true"
            | "false"
            | "def"
            | "class"
            | "yield"
            | "from"
            | "import"
            | "none"
            | "pass"
            | "with"
            | "as"
            | "and"
            | "or"
            | "not"
            | "is"
            | "try"
            | "except"
            | "lambda"
            | "const"
            | "var"
            | "function"
            | "new"
            | "this"
            | "null"
            | "switch"
            | "case"
            | "break"
            | "continue"
            | "default"
            | "export"
            | "typeof"
            | "void"
            | "do"
    )
}

fn ascii_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if ch == '\'' {
            // Join contractions cleanly ("don't" -> "dont", "i'm" -> "im")
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn snake_ident(text: &str, max_words: usize, fallback: &str) -> String {
    let words: Vec<String> = ascii_words(text)
        .into_iter()
        .filter(|w| !w.is_empty())
        .take(max_words)
        .collect();
    if words.is_empty() {
        return fallback.to_owned();
    }
    let mut joined = words.join("_");
    if joined.len() > 16 {
        joined.truncate(16);
        while joined.ends_with('_') {
            joined.pop();
        }
    }
    if joined.is_empty() || joined.as_bytes()[0].is_ascii_digit() || is_reserved(&joined) {
        format!("v_{joined}")
    } else {
        joined
    }
}

fn camel_ident(text: &str, max_words: usize, fallback: &str) -> String {
    let words: Vec<String> = ascii_words(text)
        .into_iter()
        .filter(|w| !w.is_empty())
        .take(max_words)
        .collect();
    if words.is_empty() {
        return fallback.to_owned();
    }
    let mut out = String::new();
    for (i, w) in words.into_iter().enumerate() {
        if i == 0 {
            out.push_str(&w);
        } else {
            let mut chars = w.chars();
            if let Some(first) = chars.next() {
                out.push(first.to_ascii_uppercase());
                out.push_str(chars.as_str());
            }
        }
    }
    if out.len() > 16 {
        out.truncate(16);
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() || is_reserved(&out) {
        format!("v{out}")
    } else {
        out
    }
}

fn escape_double(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out
}

fn escape_backtick(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            c => out.push(c),
        }
    }
    out
}

fn track_filename(title: &str, lang: CodeLang) -> String {
    let stem = snake_ident(title, 3, "track");
    format!("{stem}.{}", lang.ext())
}

fn push_tok(buf: &mut Vec<(Tok, String)>, tok: Tok, s: impl Into<String>) {
    let s = s.into();
    if !s.is_empty() {
        buf.push((tok, s));
    }
}

fn header_lines(title: &str, artist: &str, lang: CodeLang) -> Vec<Vec<(Tok, String)>> {
    let who = if artist.is_empty() {
        title.to_owned()
    } else {
        format!("{title} — {artist}")
    };
    let mut l1 = Vec::new();
    let mut l2 = Vec::new();
    match lang {
        CodeLang::Rust => {
            push_tok(&mut l1, Tok::Comment, format!("// {who}"));
            push_tok(&mut l2, Tok::Kw, "fn ");
            push_tok(&mut l2, Tok::Ident, snake_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Ident, "mood");
            push_tok(&mut l2, Tok::Punct, ": ");
            push_tok(&mut l2, Tok::Type, "&str");
            push_tok(&mut l2, Tok::Punct, ") {");
        }
        CodeLang::Python => {
            push_tok(&mut l1, Tok::Comment, format!("# {who}"));
            push_tok(&mut l2, Tok::Kw, "def ");
            push_tok(&mut l2, Tok::Ident, snake_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Ident, "mood");
            push_tok(&mut l2, Tok::Punct, ": ");
            push_tok(&mut l2, Tok::Type, "str");
            push_tok(&mut l2, Tok::Punct, ") -> ");
            push_tok(&mut l2, Tok::Type, "None");
            push_tok(&mut l2, Tok::Punct, ":");
        }
        CodeLang::JavaScript => {
            push_tok(&mut l1, Tok::Comment, format!("// {who}"));
            push_tok(&mut l2, Tok::Kw, "async function ");
            push_tok(&mut l2, Tok::Ident, camel_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Ident, "mood");
            push_tok(&mut l2, Tok::Punct, ") {");
        }
    }
    vec![l1, l2]
}

/// Convert one lyric line into a varied, idiomatic, readable code statement.
fn code_tokens_for_lyric(text: &str, idx: usize, lang: CodeLang) -> Vec<(Tok, String)> {
    let trimmed = text.trim();
    let mut t = Vec::new();
    if trimmed.is_empty() {
        match lang {
            CodeLang::Rust => push_tok(&mut t, Tok::Comment, "  // ... instrumental ..."),
            CodeLang::Python => push_tok(&mut t, Tok::Comment, "  # ... instrumental ..."),
            CodeLang::JavaScript => push_tok(&mut t, Tok::Comment, "  // ... instrumental ..."),
        }
        return t;
    }

    let q = format!("\"{}\"", escape_double(trimmed));
    let fallback = format!("line_{:02}", idx + 1);
    let variant = idx % 8;

    match lang {
        CodeLang::Rust => {
            let id = snake_ident(trimmed, 2, &fallback);
            match variant {
                0 => {
                    push_tok(&mut t, Tok::Kw, "  fn ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, "() -> ");
                    push_tok(&mut t, Tok::Type, "&str");
                    push_tok(&mut t, Tok::Punct, " { ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, " }");
                }
                1 => {
                    push_tok(&mut t, Tok::Kw, "  let ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, " = ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                2 => {
                    push_tok(&mut t, Tok::Ident, "  println!");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                3 => {
                    push_tok(&mut t, Tok::Ident, "  emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                4 => {
                    push_tok(&mut t, Tok::Kw, "  if ");
                    push_tok(&mut t, Tok::Ident, "playing");
                    push_tok(&mut t, Tok::Punct, " { ");
                    push_tok(&mut t, Tok::Ident, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, "); }");
                }
                5 => {
                    push_tok(&mut t, Tok::Kw, "  match ");
                    push_tok(&mut t, Tok::Ident, "mood");
                    push_tok(&mut t, Tok::Punct, " { _ => ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, " };");
                }
                6 => {
                    push_tok(&mut t, Tok::Ident, "  verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Ident, "push");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                _ => {
                    push_tok(&mut t, Tok::Ident, "  echo");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ").");
                    push_tok(&mut t, Tok::Kw, "await");
                    push_tok(&mut t, Tok::Punct, ";");
                }
            }
        }
        CodeLang::Python => {
            let id = snake_ident(trimmed, 2, &fallback);
            match variant {
                0 => {
                    push_tok(&mut t, Tok::Kw, "  def ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, "(): ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_tok(&mut t, Tok::Str, q);
                }
                1 => {
                    push_tok(&mut t, Tok::Ident, format!("  {id}"));
                    push_tok(&mut t, Tok::Punct, " = ");
                    push_tok(&mut t, Tok::Str, q);
                }
                2 => {
                    push_tok(&mut t, Tok::Ident, "  print");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                3 => {
                    push_tok(&mut t, Tok::Kw, "  yield ");
                    push_tok(&mut t, Tok::Str, q);
                }
                4 => {
                    push_tok(&mut t, Tok::Kw, "  if ");
                    push_tok(&mut t, Tok::Ident, "playing");
                    push_tok(&mut t, Tok::Punct, ": ");
                    push_tok(&mut t, Tok::Ident, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                5 => {
                    push_tok(&mut t, Tok::Kw, "  await ");
                    push_tok(&mut t, Tok::Ident, "emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                6 => {
                    push_tok(&mut t, Tok::Ident, "  verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Ident, "append");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                _ => {
                    push_tok(&mut t, Tok::Kw, "  return ");
                    push_tok(&mut t, Tok::Ident, "f");
                    push_tok(&mut t, Tok::Str, q);
                }
            }
        }
        CodeLang::JavaScript => {
            let id = camel_ident(trimmed, 2, &fallback);
            match variant {
                0 => {
                    push_tok(&mut t, Tok::Kw, "  const ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, " = () => ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                1 => {
                    push_tok(&mut t, Tok::Kw, "  const ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, " = ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                2 => {
                    push_tok(&mut t, Tok::Ident, "  console");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Ident, "log");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                3 => {
                    push_tok(&mut t, Tok::Kw, "  await ");
                    push_tok(&mut t, Tok::Ident, "emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                4 => {
                    push_tok(&mut t, Tok::Kw, "  if ");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Ident, "playing");
                    push_tok(&mut t, Tok::Punct, ") ");
                    push_tok(&mut t, Tok::Ident, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                5 => {
                    let tpl = format!("`{}`", escape_backtick(trimmed));
                    push_tok(&mut t, Tok::Kw, "  return ");
                    push_tok(&mut t, Tok::Str, tpl);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                6 => {
                    push_tok(&mut t, Tok::Kw, "  function ");
                    push_tok(&mut t, Tok::Ident, id);
                    push_tok(&mut t, Tok::Punct, "() { ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, "; }");
                }
                _ => {
                    push_tok(&mut t, Tok::Ident, "  verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Ident, "push");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Str, q);
                    push_tok(&mut t, Tok::Punct, ");");
                }
            }
        }
    }
    t
}

#[derive(Clone)]
struct CharCell {
    g: String,
    tok: Tok,
    w: usize,
}

fn flatten_tokens(tokens: &[(Tok, String)]) -> Vec<CharCell> {
    let mut out = Vec::new();
    for (tok, s) in tokens {
        for g in s.graphemes(true) {
            out.push(CharCell {
                w: g.width().max(usize::from(!g.is_empty())),
                g: g.to_owned(),
                tok: *tok,
            });
        }
    }
    out
}

/// Soft-wrap code cells cleanly to `max_w` columns with a 4-space continuation indent.
fn wrap_code_cells(cells: &[CharCell], max_w: usize) -> Vec<Vec<CharCell>> {
    let max_w = max_w.max(8);
    if cells.is_empty() {
        return vec![Vec::new()];
    }
    let mut lines: Vec<Vec<CharCell>> = Vec::new();
    let mut cur: Vec<CharCell> = Vec::new();
    let mut cur_w = 0usize;
    let indent_w = 4usize.min(max_w.saturating_sub(4));

    let mut i = 0usize;
    while i < cells.len() {
        let c = &cells[i];
        if cur_w + c.w <= max_w || cur.is_empty() {
            cur.push(c.clone());
            cur_w += c.w;
            i += 1;
        } else {
            // Try breaking at the latest space inside the current line for clean lyric wrapping.
            let min_break = if lines.is_empty() { 4 } else { indent_w + 2 };
            let split_at = cur
                .iter()
                .rposition(|x| x.g == " ")
                .filter(|&p| p >= min_break);
            if let Some(sp) = split_at {
                let tail: Vec<CharCell> = cur.drain((sp + 1)..).collect();
                lines.push(std::mem::take(&mut cur));
                for _ in 0..indent_w {
                    cur.push(CharCell {
                        g: " ".into(),
                        tok: Tok::Plain,
                        w: 1,
                    });
                }
                cur_w = indent_w;
                for x in tail {
                    cur_w += x.w;
                    cur.push(x);
                }
            } else {
                lines.push(std::mem::take(&mut cur));
                for _ in 0..indent_w {
                    cur.push(CharCell {
                        g: " ".into(),
                        tok: Tok::Plain,
                        w: 1,
                    });
                }
                cur_w = indent_w;
            }
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

struct EditorRow {
    line_no: Option<usize>,
    cue_ms: Option<u64>,
    tone: RowTone,
    cells: Vec<CharCell>,
    cursor_at_end: bool,
    flash_tail: usize,
}

#[allow(clippy::too_many_arguments)]
fn push_wrapped_cells(
    rows: &mut Vec<EditorRow>,
    line_no: usize,
    cue_ms: Option<u64>,
    tone: RowTone,
    all: &[CharCell],
    code_w: usize,
    visible_limit: Option<usize>,
    show_cursor: bool,
    flash_tail: usize,
) -> (usize, usize) {
    let total = all.len();
    let shown = visible_limit.map_or(total, |n| n.min(total));
    let slice = &all[..shown];
    let wrapped = wrap_code_cells(slice, code_w);
    let first_row = rows.len();
    let last_i = wrapped.len().saturating_sub(1);
    let mut last_col = 1usize;
    for (wi, chunk) in wrapped.into_iter().enumerate() {
        let is_last = wi == last_i;
        if is_last {
            last_col = chunk.iter().map(|c| c.w).sum::<usize>() + 1;
        }
        rows.push(EditorRow {
            line_no: (wi == 0).then_some(line_no),
            cue_ms,
            tone,
            cells: chunk,
            cursor_at_end: show_cursor && is_last,
            flash_tail: if is_last { flash_tail } else { 0 },
        });
    }
    (first_row, last_col)
}

#[allow(clippy::too_many_arguments)]
fn push_wrapped_statement(
    rows: &mut Vec<EditorRow>,
    line_no: usize,
    cue_ms: Option<u64>,
    tone: RowTone,
    tokens: &[(Tok, String)],
    code_w: usize,
    visible_limit: Option<usize>,
    show_cursor: bool,
    flash_tail: usize,
) -> (usize, usize) {
    let all = flatten_tokens(tokens);
    push_wrapped_cells(
        rows,
        line_no,
        cue_ms,
        tone,
        &all,
        code_w,
        visible_limit,
        show_cursor,
        flash_tail,
    )
}

fn render_editor_rows(
    f: &mut Frame,
    area: Rect,
    rows: &[EditorRow],
    start: usize,
    gutter_digits: usize,
    frame: usize,
    typing: bool,
    hits: &mut Vec<Hit>,
) {
    let blink_on = typing || (frame / 6) % 2 == 0;
    for (vy, rect) in area.rows().enumerate() {
        let Some(row) = rows.get(start + vy) else {
            // Subtle Vim-style empty buffer tilde in the gutter.
            let pad = " ".repeat(gutter_digits);
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    format!("{pad}~ "),
                    Style::default().fg(Color::Rgb(30, 30, 30)),
                )])),
                rect,
            );
            continue;
        };
        if let Some(ms) = row.cue_ms {
            push_hit(hits, rect, Action::SeekLyric(ms));
        }
        let is_active = row.tone == RowTone::Active;
        let bg = if is_active { ACTIVE_ROW_BG } else { VOID };

        let num_str = match row.line_no {
            Some(n) => format!(" {n:>gutter_digits$} "),
            None => " ".repeat(gutter_digits + 2),
        };
        let num_style = if is_active {
            Style::default()
                .fg(Color::Rgb(228, 228, 228))
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else if row.tone == RowTone::Upcoming {
            Style::default().fg(Color::Rgb(38, 38, 38)).bg(bg)
        } else {
            Style::default().fg(Color::Rgb(62, 62, 62)).bg(bg)
        };
        let mut spans = vec![
            Span::styled(num_str, num_style),
            Span::styled(
                "│ ",
                Style::default()
                    .fg(if is_active { ASH } else { GUTTER_RULE })
                    .bg(bg),
            ),
        ];

        let used_prefix = gutter_digits + 4;
        let mut used = used_prefix;
        let max_w = rect.width as usize;
        let len = row.cells.len();

        for (i, cell) in row.cells.iter().enumerate() {
            if used + cell.w > max_w {
                break;
            }
            let flash = row.flash_tail > 0 && i + row.flash_tail >= len && cell.g != " ";
            spans.push(Span::styled(
                cell.g.clone(),
                tok_style(cell.tok, row.tone, bg, flash),
            ));
            used += cell.w;
        }
        if row.cursor_at_end && used < max_w {
            let (sym, st) = if blink_on {
                ("█", Style::default().fg(WHITE).bg(bg))
            } else {
                ("▏", Style::default().fg(Color::Rgb(96, 96, 96)).bg(bg))
            };
            spans.push(Span::styled(sym, st));
            used += 1;
        }
        if is_active && used < max_w {
            spans.push(Span::styled(
                " ".repeat(max_w - used),
                Style::default().bg(bg),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), rect);
    }
}

fn draw_editor_status(
    f: &mut Frame,
    rect: Rect,
    mode_tag: &str,
    mode_active: bool,
    filename: &str,
    ln: usize,
    total_ln: usize,
    col: usize,
    lang: CodeLang,
    extra: Option<&str>,
) {
    if rect.is_empty() {
        return;
    }
    f.render_widget(Block::default().style(Style::default().bg(SURFACE)), rect);
    let badge = format!(" {mode_tag} ");
    let badge_st = if mode_active {
        Style::default()
            .fg(VOID)
            .bg(WHITE)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(SILVER)
            .bg(WELL)
            .add_modifier(Modifier::BOLD)
    };
    let right = match extra {
        Some(e) => format!(" {e}  {} ", lang.name()),
        None => format!(" Ln {ln}/{total_ln}, Col {col}  {} ", lang.name()),
    };
    let bw = badge.width();
    let rw = right.width();
    let w = rect.width as usize;
    let mid_w = w.saturating_sub(bw + rw);

    let mut spans = vec![Span::styled(badge, badge_st)];
    if mid_w > 0 {
        let name = clip(&format!("  {filename}"), mid_w);
        let pad = mid_w.saturating_sub(name.width());
        spans.push(Span::styled(name, Style::default().fg(DIM).bg(SURFACE)));
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), Style::default().bg(SURFACE)));
        }
    }
    if w > bw + 2 {
        let r_txt = clip(&right, w.saturating_sub(bw));
        spans.push(Span::styled(r_txt, Style::default().fg(ASH).bg(SURFACE)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), rect);
}

/// Live-coding synced lyrics: authentic monochrome code buffer typing each cue from `0`.
pub fn draw_coding_synced(
    f: &mut Frame,
    area: Rect,
    d: &Deck,
    cues: &[Cue],
    pos_ms: u64,
    hits: &mut Vec<Hit>,
) {
    if cues.is_empty() || area.height < 3 || area.width < 16 {
        return;
    }
    let lang = d.code_lang;
    let (title, artist) = d
        .lyric_track()
        .map(|t| (t.title.as_str(), t.artist.as_str()))
        .unwrap_or(("track", ""));
    let filename = track_filename(title, lang);
    let is_now_playing = d.now().is_some();
    let playing = is_now_playing && d.sound.state == State::Playing;
    let duration_ms = (d.sound.duration * 1000.).max(0.) as u64;
    let active_idx = if is_now_playing {
        lyrics::active(cues, pos_ms)
    } else {
        None
    };

    let show_status = area.height >= 6;
    let body = Rect::new(
        area.x,
        area.y,
        area.width,
        area.height.saturating_sub(u16::from(show_status)),
    );
    let has_brace_close = matches!(lang, CodeLang::Rust | CodeLang::JavaScript);
    let total_lines = 2 + cues.len() + usize::from(has_brace_close);
    let gutter_digits = total_lines.max(10).to_string().len().max(2);
    let code_w = (body.width as usize)
        .saturating_sub(gutter_digits + 5)
        .max(8);

    let mut rows = Vec::with_capacity(total_lines + 4);
    let mut line_no = 1usize;
    for htoks in header_lines(title, artist, lang) {
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Header,
            &htoks,
            code_w,
            None,
            false,
            0,
        );
        line_no += 1;
    }

    let mut focus_row = rows.len().saturating_sub(1);
    let mut cursor_ln = line_no;
    let mut cursor_col = 1usize;
    let mut is_typing = false;

    if is_now_playing && active_idx.is_none() {
        let mut intro = Vec::new();
        let dots = ".".repeat((d.frame / 5) % 4);
        let prefix = if lang == CodeLang::Python { "#" } else { "//" };
        push_tok(
            &mut intro,
            Tok::Comment,
            format!("  {prefix} waiting for vocals{dots}"),
        );
        let (r, c) = push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Active,
            &intro,
            code_w,
            None,
            true,
            0,
        );
        focus_row = r;
        cursor_ln = line_no;
        cursor_col = c;
        line_no += 1;
    }

    for (ci, cue) in cues.iter().enumerate() {
        let toks = code_tokens_for_lyric(&cue.text, ci, lang);
        let is_active = active_idx == Some(ci);
        let is_past = active_idx.is_some_and(|a| ci < a);
        let tone = if !is_now_playing {
            RowTone::PlainDoc
        } else if is_active {
            RowTone::Active
        } else if is_past {
            RowTone::Past
        } else {
            RowTone::Upcoming
        };

        if is_active {
            let all = flatten_tokens(&toks);
            let total_chars = all.len();
            let (vis, flash) = if playing && d.motion && total_chars > 0 {
                let next_ms = cues
                    .get(ci + 1)
                    .map(|c| c.ms)
                    .unwrap_or_else(|| duration_ms.max(cue.ms + 4500));
                let since = pos_ms.saturating_sub(cue.ms) as f64;
                let span = next_ms.saturating_sub(cue.ms).clamp(900, 13000) as f64;
                // Type strictly from 0 across the first ~76% of the cue duration, then rest smoothly.
                let raw_p = (since / (span * 0.76).max(650.0)).clamp(0.0, 1.0);
                let ease_p = raw_p * 0.86 + (1.0 - (1.0 - raw_p).powi(2)) * 0.14;
                let n = (ease_p * total_chars as f64).round() as usize;
                let still_typing = n < total_chars;
                is_typing = still_typing;
                (Some(n), if still_typing { 2 } else { 0 })
            } else {
                (None, 0)
            };
            let (first, col) = push_wrapped_cells(
                &mut rows,
                line_no,
                Some(cue.ms),
                RowTone::Active,
                &all,
                code_w,
                vis,
                true,
                flash,
            );
            focus_row = first;
            cursor_ln = line_no;
            cursor_col = col;
        } else {
            push_wrapped_statement(
                &mut rows,
                line_no,
                Some(cue.ms),
                tone,
                &toks,
                code_w,
                None,
                false,
                0,
            );
        }
        line_no += 1;
    }

    if has_brace_close {
        let close = vec![(Tok::Punct, "}".to_owned())];
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Header,
            &close,
            code_w,
            None,
            false,
            0,
        );
    }

    let view_h = body.height as usize;
    let anchor = focus_row as isize + d.lyric_scroll;
    let center = anchor.clamp(0, rows.len().saturating_sub(1) as isize) as usize;
    let start = center
        .saturating_sub(view_h / 2)
        .min(rows.len().saturating_sub(view_h));

    render_editor_rows(
        f,
        body,
        &rows,
        start,
        gutter_digits,
        d.frame,
        is_typing,
        hits,
    );

    if show_status {
        let status_rect = Rect::new(area.x, body.bottom(), area.width, 1);
        let (mode_tag, active_pill) = if !is_now_playing {
            ("VIEW", false)
        } else if !playing {
            ("PAUSED", false)
        } else if is_typing {
            ("INSERT", true)
        } else {
            ("NORMAL", false)
        };
        draw_editor_status(
            f,
            status_rect,
            mode_tag,
            active_pill,
            &filename,
            cursor_ln,
            total_lines,
            cursor_col,
            lang,
            None,
        );
    }
}

/// Honest read-only code buffer for untimed (`Lyrics::Plain`) lyrics — zero fake timing.
pub fn draw_coding_plain(f: &mut Frame, area: Rect, d: &Deck, lines: &[String]) {
    if area.height < 3 || area.width < 16 {
        return;
    }
    let lang = d.code_lang;
    let (title, artist) = d
        .lyric_track()
        .map(|t| (t.title.as_str(), t.artist.as_str()))
        .unwrap_or(("track", ""));
    let filename = track_filename(title, lang);
    let show_status = area.height >= 6;
    let body = Rect::new(
        area.x,
        area.y,
        area.width,
        area.height.saturating_sub(u16::from(show_status)),
    );
    let has_brace_close = matches!(lang, CodeLang::Rust | CodeLang::JavaScript);
    let total_lines = 2 + lines.len() + usize::from(has_brace_close);
    let gutter_digits = total_lines.max(10).to_string().len().max(2);
    let code_w = (body.width as usize)
        .saturating_sub(gutter_digits + 5)
        .max(8);

    let mut rows = Vec::with_capacity(total_lines + 4);
    let mut line_no = 1usize;
    for htoks in header_lines(title, artist, lang) {
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Header,
            &htoks,
            code_w,
            None,
            false,
            0,
        );
        line_no += 1;
    }
    for (i, line) in lines.iter().enumerate() {
        let toks = if line.trim().is_empty() {
            Vec::new()
        } else {
            code_tokens_for_lyric(line, i, lang)
        };
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::PlainDoc,
            &toks,
            code_w,
            None,
            false,
            0,
        );
        line_no += 1;
    }
    if has_brace_close {
        let close = vec![(Tok::Punct, "}".to_owned())];
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Header,
            &close,
            code_w,
            None,
            false,
            0,
        );
    }

    let view_h = body.height as usize;
    let max_start = rows.len().saturating_sub(view_h);
    let start = d.lyric_scroll.clamp(0, max_start as isize) as usize;
    let mut no_hits = Vec::new();
    render_editor_rows(
        f,
        body,
        &rows,
        start,
        gutter_digits,
        d.frame,
        false,
        &mut no_hits,
    );
    if show_status {
        let status_rect = Rect::new(area.x, body.bottom(), area.width, 1);
        draw_editor_status(
            f,
            status_rect,
            "READONLY",
            false,
            &filename,
            start + 1,
            total_lines,
            1,
            lang,
            Some("plain · no timing"),
        );
    }
}

// ---------------------------------------------------------------------------
// Word-by-word ("Per-kata") kinetic monochrome typography renderer
// ---------------------------------------------------------------------------

/// 3x5 pixel bitmap glyphs packed row-major (bits 14..0 = top-left..bottom-right).
fn glyph_3x5(ch: char) -> Option<u16> {
    let rows: [u8; 5] = match ch.to_ascii_uppercase() {
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b110, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        '3' => [0b110, 0b001, 0b010, 0b001, 0b110],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b110, 0b001, 0b110],
        '6' => [0b011, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b110],
        '\'' => [0b010, 0b010, 0b000, 0b000, 0b000],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '!' => [0b010, 0b010, 0b010, 0b000, 0b010],
        '?' => [0b110, 0b001, 0b010, 0b000, 0b010],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        ',' => [0b000, 0b000, 0b000, 0b010, 0b100],
        '&' => [0b010, 0b101, 0b010, 0b101, 0b011],
        _ => return None,
    };
    let mut bits = 0u16;
    for r in rows {
        bits = (bits << 3) | u16::from(r & 0b111);
    }
    Some(bits)
}

/// Render an ASCII word into 3 crisp Unicode half-block (`▀ ▄ █`) rows if it fits `max_w`.
fn render_block_word(
    word: &str,
    max_w: usize,
    word_frac: f64,
    energy: f32,
) -> Option<[Line<'static>; 3]> {
    let clean = word.trim_matches(|c: char| matches!(c, '"' | '(' | ')' | '[' | ']'));
    if clean.is_empty() {
        return None;
    }
    let glyphs: Vec<u16> = clean.chars().map(glyph_3x5).collect::<Option<Vec<_>>>()?;
    let total_w = glyphs.len() * 4 - 1;
    if total_w > max_w {
        return None;
    }
    let bit = |g: u16, x: usize, y: usize| -> bool {
        if y >= 5 {
            return false;
        }
        let shift = (4 - y) * 3 + (2 - x);
        ((g >> shift) & 1) == 1
    };
    // Subtle left-to-right arrival sheen across the first 28% of the word's beat.
    let sweep_active = word_frac < 0.30;
    let sweep_x = (word_frac / 0.30) * (total_w as f64 + 4.0);
    let base_glow = (232.0 + f64::from(energy) * 23.0).min(255.0);

    let mut out = [Line::default(), Line::default(), Line::default()];
    for (row_i, pair_y) in [(0usize, 0usize), (1, 2), (2, 4)] {
        let mut spans = Vec::with_capacity(total_w);
        let mut col = 0usize;
        for (gi, &g) in glyphs.iter().enumerate() {
            if gi > 0 {
                spans.push(Span::raw(" "));
                col += 1;
            }
            for x in 0..3 {
                let top = bit(g, x, pair_y);
                let bot = bit(g, x, pair_y + 1);
                let sym = match (top, bot) {
                    (true, true) => "█",
                    (true, false) => "▀",
                    (false, true) => "▄",
                    (false, false) => " ",
                };
                if sym == " " {
                    spans.push(Span::raw(" "));
                } else {
                    let row_shade = match row_i {
                        0 => base_glow,
                        1 => base_glow - 12.0,
                        _ => base_glow - 28.0,
                    };
                    let lum = if sweep_active {
                        let d = (col as f64) - sweep_x;
                        if d > 1.5 {
                            (row_shade * 0.56).round() as u8
                        } else if d >= -2.5 {
                            255
                        } else {
                            row_shade.round() as u8
                        }
                    } else {
                        row_shade.round().clamp(160.0, 255.0) as u8
                    };
                    spans.push(Span::styled(
                        sym,
                        Style::default().fg(Color::Rgb(lum, lum, lum)),
                    ));
                }
                col += 1;
            }
        }
        out[row_i] = Line::from(spans);
    }
    Some(out)
}

/// Choose the active word index & local 0..1 progress inside a cue weighted by word length
/// and trailing punctuation pauses (strictly paced inside real LRC cue timestamps).
pub(crate) fn pick_active_word(words: &[&str], progress: f64) -> (usize, f64) {
    if words.len() <= 1 {
        return (0, progress.clamp(0.0, 1.0));
    }
    let mut weights = Vec::with_capacity(words.len());
    let mut total = 0.0f64;
    for w in words {
        let core = w.chars().filter(|c| c.is_alphanumeric()).count().max(1) as f64;
        let pause = if w.ends_with(['.', '!', '?']) {
            0.85
        } else if w.ends_with([',', ';', ':', '—']) {
            0.50
        } else {
            0.0
        };
        let weight = core.powf(0.68) + 0.85 + pause;
        weights.push(weight);
        total += weight;
    }
    let target = progress.clamp(0.0, 0.9999) * total;
    let mut acc = 0.0f64;
    for (i, w) in weights.into_iter().enumerate() {
        if target < acc + w || i + 1 == words.len() {
            let local = ((target - acc) / w.max(0.001)).clamp(0.0, 1.0);
            return (i, local);
        }
        acc += w;
    }
    (words.len() - 1, 1.0)
}

/// Word-by-word ("per-kata") spotlight mode driven by real LRC timestamps.
pub fn draw_word_synced(
    f: &mut Frame,
    area: Rect,
    d: &Deck,
    cues: &[Cue],
    pos_ms: u64,
    hits: &mut Vec<Hit>,
) {
    if cues.is_empty() || area.height < 4 || area.width < 12 {
        return;
    }
    let is_now_playing = d.now().is_some();
    let playing = is_now_playing && d.sound.state == State::Playing;
    let duration_ms = (d.sound.duration * 1000.).max(0.) as u64;
    let energy = d.audio_energy();
    let active_idx = if is_now_playing {
        lyrics::active(cues, pos_ms)
    } else {
        None
    };

    // Support manual scrolling with Up/Down arrows (`Home` snaps back to live word).
    let focus_ci: Option<usize> = if d.lyric_scroll != 0 {
        let base = active_idx.unwrap_or(0) as isize + d.lyric_scroll;
        Some(base.clamp(0, cues.len().saturating_sub(1) as isize) as usize)
    } else if is_now_playing {
        active_idx
    } else {
        Some(0)
    };

    let mid_y = area.y + area.height / 2;
    let max_w = (area.width as usize).saturating_sub(4).max(8);

    // Intro countdown orbs before cue 0 starts.
    let Some(ci) = focus_ci else {
        let until_first = cues.first().map(|c| c.ms.saturating_sub(pos_ms));
        let orbs = interlude_orb_spans(d.frame, until_first, energy, d.motion && playing);
        f.render_widget(
            Paragraph::new(Line::from(orbs)).alignment(Alignment::Center),
            Rect::new(area.x, mid_y, area.width, 1),
        );
        if mid_y + 3 < area.bottom() {
            if let Some(first) = cues.first().filter(|c| !c.text.trim().is_empty()) {
                let r = Rect::new(area.x, mid_y + 3, area.width, 1);
                f.render_widget(
                    Paragraph::new(Line::styled(
                        clip(&first.text, max_w),
                        Style::default().fg(Color::Rgb(116, 116, 116)),
                    ))
                    .alignment(Alignment::Center),
                    r,
                );
                push_hit(hits, r, Action::SeekLyric(first.ms));
            }
        }
        return;
    };

    let cue = &cues[ci];
    let is_live_cue = is_now_playing && active_idx == Some(ci) && d.lyric_scroll == 0;
    let next_ms = cues
        .get(ci + 1)
        .map(|c| c.ms)
        .unwrap_or_else(|| duration_ms.max(cue.ms + 4500));
    let since_ms = pos_ms.saturating_sub(cue.ms);
    let span_ms = next_ms.saturating_sub(cue.ms).clamp(900, 14000) as f64;
    let cue_progress = if is_live_cue {
        (since_ms as f64 / (span_ms * 0.90)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let words: Vec<&str> = cue.text.split_whitespace().collect();
    let use_big_hero = area.height >= 12 && !words.is_empty();
    let hero_top = if use_big_hero {
        mid_y.saturating_sub(3).max(area.y)
    } else {
        mid_y.saturating_sub(1).max(area.y)
    };

    // Previous cue faded softly above hero.
    if ci > 0 && hero_top >= area.y + 2 {
        let prev = &cues[ci - 1];
        if !prev.text.trim().is_empty() {
            let lum = if is_live_cue && playing && d.motion && since_ms < 600 {
                let t = (since_ms as f64 / 600.0).clamp(0.0, 1.0);
                (164.0 - t * 86.0).round() as u8
            } else {
                78
            };
            let pr = Rect::new(area.x, hero_top - 2, area.width, 1);
            f.render_widget(
                Paragraph::new(Line::styled(
                    clip(&prev.text, max_w),
                    Style::default().fg(Color::Rgb(lum, lum, lum)),
                ))
                .alignment(Alignment::Center),
                pr,
            );
            push_hit(hits, pr, Action::SeekLyric(prev.ms));
        }
    }
    if ci > 1 && hero_top >= area.y + 4 {
        let prev2 = &cues[ci - 2];
        if !prev2.text.trim().is_empty() {
            let pr = Rect::new(area.x, hero_top - 4, area.width, 1);
            f.render_widget(
                Paragraph::new(Line::styled(
                    clip(&prev2.text, max_w),
                    Style::default().fg(Color::Rgb(42, 42, 42)),
                ))
                .alignment(Alignment::Center),
                pr,
            );
            push_hit(hits, pr, Action::SeekLyric(prev2.ms));
        }
    }

    if words.is_empty() {
        let until = Some(next_ms.saturating_sub(pos_ms));
        let orbs = interlude_orb_spans(d.frame, until, energy, d.motion && playing);
        let r = Rect::new(area.x, mid_y, area.width, 1);
        f.render_widget(
            Paragraph::new(Line::from(orbs)).alignment(Alignment::Center),
            r,
        );
        push_hit(hits, r, Action::SeekLyric(cue.ms));
        return;
    }

    let (active_wi, word_frac) = if is_live_cue && d.motion {
        pick_active_word(&words, cue_progress)
    } else {
        (0, 1.0)
    };
    let active_word = words[active_wi];

    // 1. Center Hero Word (3-row half-block pixel typography with crisp pill fallback).
    let mut next_y = hero_top;
    if use_big_hero {
        if let Some(block_lines) = render_block_word(
            active_word,
            max_w,
            if playing && d.motion { word_frac } else { 1.0 },
            energy,
        ) {
            for (i, line) in block_lines.into_iter().enumerate() {
                let y = hero_top + i as u16;
                if y < area.bottom() {
                    let r = Rect::new(area.x, y, area.width, 1);
                    f.render_widget(Paragraph::new(line).alignment(Alignment::Center), r);
                    push_hit(hits, r, Action::SeekLyric(cue.ms));
                }
            }
            next_y = hero_top + 4;
        } else {
            let tracked: String = active_word
                .to_uppercase()
                .graphemes(true)
                .collect::<Vec<_>>()
                .join(" ");
            let label = format!("  {}  ", clip(&tracked, max_w.saturating_sub(4)));
            let y = hero_top + 1;
            if y < area.bottom() {
                let r = Rect::new(area.x, y, area.width, 1);
                let dot_lum = (92.0 + energy * 130.0).min(230.0).round() as u8;
                let mut spans = Vec::new();
                if label.width() + 6 <= area.width as usize {
                    spans.push(Span::styled(
                        "·  ",
                        Style::default().fg(Color::Rgb(dot_lum, dot_lum, dot_lum)),
                    ));
                }
                spans.push(Span::styled(
                    label.clone(),
                    Style::default()
                        .fg(VOID)
                        .bg(WHITE)
                        .add_modifier(Modifier::BOLD),
                ));
                if label.width() + 6 <= area.width as usize {
                    spans.push(Span::styled(
                        "  ·",
                        Style::default().fg(Color::Rgb(dot_lum, dot_lum, dot_lum)),
                    ));
                }
                f.render_widget(
                    Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
                    r,
                );
                push_hit(hits, r, Action::SeekLyric(cue.ms));
            }
            next_y = hero_top + 3;
        }
    }

    // 2. Full active sentence strip highlighting the exact current word in crisp inverse pill.
    let wrapped = wrap_lines(&cue.text, max_w.saturating_sub(2));
    let mut wi_cursor = 0usize;
    let mut widest_line = 12usize;
    for line_str in wrapped.iter().take(2) {
        if next_y >= area.bottom() {
            break;
        }
        widest_line = widest_line.max(line_str.width());
        let mut spans = Vec::new();
        for (li, w) in line_str.split_whitespace().enumerate() {
            if li > 0 {
                spans.push(Span::raw(" "));
            }
            let st = if wi_cursor == active_wi {
                Style::default()
                    .fg(VOID)
                    .bg(WHITE)
                    .add_modifier(Modifier::BOLD)
            } else if is_live_cue && wi_cursor < active_wi {
                Style::default()
                    .fg(Color::Rgb(210, 210, 210))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Rgb(92, 92, 92))
            };
            if wi_cursor == active_wi {
                spans.push(Span::styled(format!(" {w} "), st));
            } else {
                spans.push(Span::styled(w.to_owned(), st));
            }
            wi_cursor += 1;
        }
        let r = Rect::new(area.x, next_y, area.width, 1);
        f.render_widget(
            Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
            r,
        );
        push_hit(hits, r, Action::SeekLyric(cue.ms));
        next_y += 1;
    }

    // 3. Delicate active-cue progress hairline.
    if is_live_cue && playing && d.motion && next_y < area.bottom() {
        let bar = lyric_cue_hairline(widest_line, pos_ms, cue.ms, next_ms, energy);
        f.render_widget(
            Paragraph::new(bar).alignment(Alignment::Center),
            Rect::new(area.x, next_y, area.width, 1),
        );
        next_y += 1;
    }

    // 4. Upcoming cues softly dimmed below (with gentle anticipation brighten).
    let mut up_y = next_y + 1;
    for (step, off) in [1usize, 2].into_iter().enumerate() {
        if up_y >= area.bottom() {
            break;
        }
        let Some(up) = cues.get(ci + off) else {
            break;
        };
        if !up.text.trim().is_empty() {
            let lum = if step == 0 && is_live_cue && playing && d.motion && cue_progress > 0.78 {
                let t = ((cue_progress - 0.78) / 0.22).clamp(0.0, 1.0);
                (118.0 + t * 56.0).round() as u8
            } else if step == 0 {
                116
            } else {
                58
            };
            let r = Rect::new(area.x, up_y, area.width, 1);
            f.render_widget(
                Paragraph::new(Line::styled(
                    clip(&up.text, max_w),
                    Style::default().fg(Color::Rgb(lum, lum, lum)),
                ))
                .alignment(Alignment::Center),
                r,
            );
            push_hit(hits, r, Action::SeekLyric(up.ms));
        }
        up_y += 2;
    }

    if !is_now_playing && area.bottom() > next_y + 2 {
        f.render_widget(
            Paragraph::new(Line::styled(
                "Press Enter or Space to play and sync",
                Style::default().fg(ASH),
            ))
            .alignment(Alignment::Center),
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_code_tokens_for_all_languages_and_escapes_quotes() {
        for lang in [CodeLang::Rust, CodeLang::Python, CodeLang::JavaScript] {
            for idx in 0..8 {
                let toks = code_tokens_for_lyric("I'm saying \"hello\" `now`", idx, lang);
                let joined: String = toks.iter().map(|(_, s)| s.as_str()).collect();
                assert!(
                    joined.contains("hello"),
                    "missing lyric text for {lang:?} variant {idx}: {joined}"
                );
            }
            let interlude = code_tokens_for_lyric("   ", 0, lang);
            assert_eq!(interlude[0].0, Tok::Comment);
        }
        assert_eq!(snake_ident("return home now", 1, "x"), "v_return");
        assert_eq!(camel_ident("every quiet note", 2, "x"), "everyQuiet");
        assert_eq!(
            track_filename("Nocturne in Mono", CodeLang::Rust),
            "nocturne_in_mono.rs"
        );
        assert_eq!(track_filename("Nocturne", CodeLang::Python), "nocturne.py");
        assert_eq!(
            track_filename("Nocturne", CodeLang::JavaScript),
            "nocturne.js"
        );
    }

    #[test]
    fn weighted_word_picker_gives_longer_words_more_time() {
        let words = ["I", "remember", "everything"];
        assert_eq!(pick_active_word(&words, 0.0).0, 0);
        assert_eq!(pick_active_word(&words, 0.45).0, 1);
        assert_eq!(pick_active_word(&words, 0.90).0, 2);
        // Short first word "I" should finish well before 1/3 (0.33).
        assert_eq!(pick_active_word(&words, 0.25).0, 1);
    }

    #[test]
    fn block_word_renders_ascii_and_gracefully_skips_unicode_or_overflow() {
        assert!(render_block_word("ECHOES", 40, 0.5, 0.4).is_some());
        assert!(render_block_word("DON'T", 40, 0.1, 0.2).is_some());
        assert!(render_block_word("SUPERCALIFRAGILISTIC", 24, 0.5, 0.0).is_none());
        assert!(render_block_word("夜に駆ける", 40, 0.5, 0.0).is_none());
    }
}
