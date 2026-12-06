//! Alternate visual lyric renderers:
//! - **Coding** mode: Prettier / One Dark Pro syntax-highlighted IDE typewriter buffer in Rust,
//!   Python, or JS with line numbers, zero upcoming lyric spoilers, and a live/end-of-song OUTPUT
//!   terminal drawer. (Strictly the ONLY colored region inside Reloc's monochrome shell.)
//! - **Word** mode: pure-monochrome syllable/length-weighted word-by-word spotlight with crisp
//!   3-row block font.
//!
//! Plain lyrics (`Lyrics::Plain`) stay honest read-only and never fabricate timestamps or typing.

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

// Pure monochrome constants shared with Word ("per-kata") mode.
const VOID: Color = Color::Rgb(6, 6, 6);
const ASH: Color = Color::Rgb(78, 78, 78);
const WHITE: Color = Color::Rgb(255, 255, 255);

// Pure neutral darkroom surfaces (r == g == b) so ONLY code text carries Prettier syntax color.
// `Rgb(7, 7, 7)` blends seamlessly with `VOID` (`Rgb(6, 6, 6)`) while keeping background sparkles
// out of typed code lines with zero blue/navy tint.
const CODE_BG: Color = Color::Rgb(7, 7, 7);
const CODE_ACTIVE_BG: Color = Color::Rgb(16, 16, 16);
const CODE_FLASH_BG: Color = Color::Rgb(32, 32, 32);
const CODE_STATUS_BG: Color = Color::Rgb(12, 12, 12);
const CODE_OUT_HEAD_BG: Color = Color::Rgb(15, 15, 15);
const CODE_OUTPUT_BG: Color = Color::Rgb(9, 9, 9);
const CODE_RULE: Color = Color::Rgb(34, 34, 34);
const CODE_GUTTER_ACTIVE: Color = Color::Rgb(118, 118, 118);
const CODE_GUTTER_NUM: Color = Color::Rgb(86, 86, 86);
const CODE_TILDE: Color = Color::Rgb(38, 38, 38);
const CODE_FG: Color = Color::Rgb(220, 220, 220);
const CODE_BADGE_BG: Color = Color::Rgb(24, 24, 24);

const SYN_PURPLE: Color = Color::Rgb(198, 120, 221);
const SYN_BLUE: Color = Color::Rgb(97, 175, 239);
const SYN_CYAN: Color = Color::Rgb(86, 182, 194);
const SYN_CORAL: Color = Color::Rgb(224, 108, 117);
const SYN_GOLD: Color = Color::Rgb(229, 192, 123);
const SYN_ORANGE: Color = Color::Rgb(209, 154, 102);
const SYN_GREEN: Color = Color::Rgb(158, 218, 134);
const SYN_GREEN_SOFT: Color = Color::Rgb(122, 172, 108);
const SYN_SLATE: Color = Color::Rgb(118, 126, 142);
const SYN_COMMENT: Color = Color::Rgb(102, 112, 128);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Kw,
    Fn,
    Macro,
    Var,
    Special,
    Type,
    Op,
    Punct,
    Br0,
    Br1,
    Br2,
    Quote,
    Escape,
    Str,
    Comment,
    Plain,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowTone {
    Header,
    Past,
    Active,
    PlainDoc,
}

fn dim_rgb(c: Color, factor: f32) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Rgb(
            (r as f32 * factor).round().clamp(0.0, 255.0) as u8,
            (g as f32 * factor).round().clamp(0.0, 255.0) as u8,
            (b as f32 * factor).round().clamp(0.0, 255.0) as u8,
        ),
        other => other,
    }
}

fn bracket_tok(depth: usize) -> Tok {
    match depth % 3 {
        0 => Tok::Br0,
        1 => Tok::Br1,
        _ => Tok::Br2,
    }
}

fn tok_style(tok: Tok, tone: RowTone, bg: Color, flash: bool) -> Style {
    let base_bg = if flash { CODE_FLASH_BG } else { bg };
    let (fg, modifier) = match tok {
        Tok::Kw => (SYN_PURPLE, Modifier::BOLD),
        Tok::Fn => (SYN_BLUE, Modifier::empty()),
        Tok::Macro => (SYN_CYAN, Modifier::empty()),
        Tok::Var => (SYN_CORAL, Modifier::empty()),
        Tok::Special => (SYN_ORANGE, Modifier::empty()),
        Tok::Type => (SYN_GOLD, Modifier::ITALIC),
        Tok::Op => (SYN_CYAN, Modifier::empty()),
        Tok::Punct => (SYN_SLATE, Modifier::empty()),
        Tok::Br0 => (SYN_GOLD, Modifier::empty()),
        Tok::Br1 => (SYN_PURPLE, Modifier::empty()),
        Tok::Br2 => (SYN_CYAN, Modifier::empty()),
        Tok::Quote => (SYN_ORANGE, Modifier::empty()),
        Tok::Escape => (SYN_CYAN, Modifier::empty()),
        Tok::Str => match tone {
            RowTone::Active => (SYN_GREEN, Modifier::BOLD),
            RowTone::PlainDoc => (Color::Rgb(144, 202, 124), Modifier::empty()),
            RowTone::Past => (SYN_GREEN_SOFT, Modifier::empty()),
            RowTone::Header => (SYN_GREEN_SOFT, Modifier::empty()),
        },
        Tok::Comment => (SYN_COMMENT, Modifier::ITALIC),
        Tok::Plain => (CODE_FG, Modifier::empty()),
    };

    let shaded = match tone {
        RowTone::Active => {
            if flash {
                dim_rgb(fg, 1.12)
            } else {
                fg
            }
        }
        RowTone::PlainDoc => {
            if tok == Tok::Str {
                fg
            } else {
                dim_rgb(fg, 0.90)
            }
        }
        RowTone::Header => dim_rgb(fg, 0.80),
        RowTone::Past => {
            if tok == Tok::Str {
                fg
            } else {
                dim_rgb(fg, 0.74)
            }
        }
    };

    let mut st = Style::default().fg(shaded).bg(base_bg);
    if !modifier.is_empty() {
        st = st.add_modifier(modifier);
    }
    st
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

fn push_quoted(buf: &mut Vec<(Tok, String)>, quote: &str, escaped_body: &str) {
    push_tok(buf, Tok::Quote, quote);
    let mut seg = String::new();
    let mut chars = escaped_body.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                if !seg.is_empty() {
                    push_tok(buf, Tok::Str, std::mem::take(&mut seg));
                }
                push_tok(buf, Tok::Escape, format!("\\{next}"));
                continue;
            }
        }
        seg.push(ch);
    }
    if !seg.is_empty() {
        push_tok(buf, Tok::Str, seg);
    }
    push_tok(buf, Tok::Quote, quote);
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
            push_tok(&mut l2, Tok::Fn, snake_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Var, "mood");
            push_tok(&mut l2, Tok::Punct, ": ");
            push_tok(&mut l2, Tok::Type, "&str");
            push_tok(&mut l2, Tok::Punct, ") {");
        }
        CodeLang::Python => {
            push_tok(&mut l1, Tok::Comment, format!("# {who}"));
            push_tok(&mut l2, Tok::Kw, "def ");
            push_tok(&mut l2, Tok::Fn, snake_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Var, "mood");
            push_tok(&mut l2, Tok::Punct, ": ");
            push_tok(&mut l2, Tok::Type, "str");
            push_tok(&mut l2, Tok::Punct, ")");
            push_tok(&mut l2, Tok::Op, " -> ");
            push_tok(&mut l2, Tok::Type, "None");
            push_tok(&mut l2, Tok::Punct, ":");
        }
        CodeLang::JavaScript => {
            push_tok(&mut l1, Tok::Comment, format!("// {who}"));
            push_tok(&mut l2, Tok::Kw, "async function ");
            push_tok(&mut l2, Tok::Fn, camel_ident(title, 2, "play"));
            push_tok(&mut l2, Tok::Punct, "(");
            push_tok(&mut l2, Tok::Var, "mood");
            push_tok(&mut l2, Tok::Punct, ") {");
        }
    }
    vec![l1, l2]
}

fn footer_line(title: &str, lang: CodeLang) -> (Vec<(Tok, String)>, usize) {
    let mut t = Vec::new();
    match lang {
        CodeLang::Rust | CodeLang::JavaScript => {
            push_tok(&mut t, Tok::Punct, "}");
            (t, 1)
        }
        CodeLang::Python => {
            push_tok(&mut t, Tok::Fn, snake_ident(title, 2, "play"));
            push_tok(&mut t, Tok::Punct, "(");
            push_quoted(&mut t, "\"", "live");
            push_tok(&mut t, Tok::Punct, ")");
            (t, 0)
        }
    }
}

fn body_bracket_depth(lang: CodeLang) -> usize {
    match lang {
        CodeLang::Rust | CodeLang::JavaScript => 1,
        CodeLang::Python => 0,
    }
}

/// Convert one lyric line into a varied, idiomatic, Prettier-colored code statement.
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

    let escaped = escape_double(trimmed);
    let fallback = format!("line_{:02}", idx + 1);
    let variant = idx % 8;

    match lang {
        CodeLang::Rust => {
            let id = snake_ident(trimmed, 2, &fallback);
            match variant {
                0 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "fn ");
                    push_tok(&mut t, Tok::Fn, id);
                    push_tok(&mut t, Tok::Punct, "()");
                    push_tok(&mut t, Tok::Op, " -> ");
                    push_tok(&mut t, Tok::Type, "&str");
                    push_tok(&mut t, Tok::Punct, " { ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, " }");
                }
                1 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "let ");
                    push_tok(&mut t, Tok::Var, id);
                    push_tok(&mut t, Tok::Op, " = ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                2 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Macro, "println!");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                3 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Fn, "emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                4 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "if ");
                    push_tok(&mut t, Tok::Var, "playing");
                    push_tok(&mut t, Tok::Punct, " { ");
                    push_tok(&mut t, Tok::Fn, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, "); }");
                }
                5 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "match ");
                    push_tok(&mut t, Tok::Var, "mood");
                    push_tok(&mut t, Tok::Punct, " { ");
                    push_tok(&mut t, Tok::Special, "_");
                    push_tok(&mut t, Tok::Op, " => ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, " };");
                }
                6 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Var, "verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Fn, "push");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                _ => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Fn, "echo");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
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
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "def ");
                    push_tok(&mut t, Tok::Fn, id);
                    push_tok(&mut t, Tok::Punct, "(): ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_quoted(&mut t, "\"", &escaped);
                }
                1 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Var, id);
                    push_tok(&mut t, Tok::Op, " = ");
                    push_quoted(&mut t, "\"", &escaped);
                }
                2 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Macro, "print");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                3 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "yield ");
                    push_quoted(&mut t, "\"", &escaped);
                }
                4 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "if ");
                    push_tok(&mut t, Tok::Var, "playing");
                    push_tok(&mut t, Tok::Punct, ": ");
                    push_tok(&mut t, Tok::Fn, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                5 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "await ");
                    push_tok(&mut t, Tok::Fn, "emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                6 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Var, "verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Fn, "append");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ")");
                }
                _ => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_tok(&mut t, Tok::Special, "f");
                    push_quoted(&mut t, "\"", &escaped);
                }
            }
        }
        CodeLang::JavaScript => {
            let id = camel_ident(trimmed, 2, &fallback);
            match variant {
                0 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "const ");
                    push_tok(&mut t, Tok::Fn, id);
                    push_tok(&mut t, Tok::Op, " = ");
                    push_tok(&mut t, Tok::Punct, "()");
                    push_tok(&mut t, Tok::Op, " => ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                1 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "const ");
                    push_tok(&mut t, Tok::Var, id);
                    push_tok(&mut t, Tok::Op, " = ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                2 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Special, "console");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Fn, "log");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                3 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "await ");
                    push_tok(&mut t, Tok::Fn, "emit");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                4 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "if ");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_tok(&mut t, Tok::Var, "playing");
                    push_tok(&mut t, Tok::Punct, ") ");
                    push_tok(&mut t, Tok::Fn, "sing");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, ");");
                }
                5 => {
                    let tpl = escape_backtick(trimmed);
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_quoted(&mut t, "`", &tpl);
                    push_tok(&mut t, Tok::Punct, ";");
                }
                6 => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Kw, "function ");
                    push_tok(&mut t, Tok::Fn, id);
                    push_tok(&mut t, Tok::Punct, "() { ");
                    push_tok(&mut t, Tok::Kw, "return ");
                    push_quoted(&mut t, "\"", &escaped);
                    push_tok(&mut t, Tok::Punct, "; }");
                }
                _ => {
                    push_tok(&mut t, Tok::Plain, "  ");
                    push_tok(&mut t, Tok::Var, "verse");
                    push_tok(&mut t, Tok::Punct, ".");
                    push_tok(&mut t, Tok::Fn, "push");
                    push_tok(&mut t, Tok::Punct, "(");
                    push_quoted(&mut t, "\"", &escaped);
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

fn flatten_tokens(tokens: &[(Tok, String)], initial_depth: usize) -> Vec<CharCell> {
    let mut out = Vec::new();
    let mut depth = initial_depth;
    for (tok, s) in tokens {
        for g in s.graphemes(true) {
            let cell_tok = if *tok == Tok::Punct {
                match g {
                    "(" | "[" | "{" => {
                        let bt = bracket_tok(depth);
                        depth = depth.saturating_add(1);
                        bt
                    }
                    ")" | "]" | "}" => {
                        depth = depth.saturating_sub(1);
                        bracket_tok(depth)
                    }
                    _ => *tok,
                }
            } else {
                *tok
            };
            out.push(CharCell {
                w: g.width().max(usize::from(!g.is_empty())),
                g: g.to_owned(),
                tok: cell_tok,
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
    initial_depth: usize,
    code_w: usize,
    visible_limit: Option<usize>,
    show_cursor: bool,
    flash_tail: usize,
) -> (usize, usize) {
    let all = flatten_tokens(tokens, initial_depth);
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
    if area.is_empty() {
        return;
    }
    // Paint a deep obsidian-slate editor backdrop so background sparkles stay outside code lines.
    f.render_widget(Block::default().style(Style::default().bg(CODE_BG)), area);
    let blink_on = typing || (frame / 6) % 2 == 0;
    for (vy, rect) in area.rows().enumerate() {
        let Some(row) = rows.get(start + vy) else {
            // Subtle Vim-style empty buffer tilde in the gutter.
            let pad = " ".repeat(gutter_digits);
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    format!("{pad}~ "),
                    Style::default().fg(CODE_TILDE).bg(CODE_BG),
                )])),
                rect,
            );
            continue;
        };
        if let Some(ms) = row.cue_ms {
            push_hit(hits, rect, Action::SeekLyric(ms));
        }
        let is_active = row.tone == RowTone::Active;
        let bg = if is_active { CODE_ACTIVE_BG } else { CODE_BG };

        let num_str = match row.line_no {
            Some(n) => format!(" {n:>gutter_digits$} "),
            None => " ".repeat(gutter_digits + 2),
        };
        let num_style = if is_active {
            Style::default()
                .fg(SYN_GOLD)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(CODE_GUTTER_NUM).bg(bg)
        };
        let mut spans = vec![
            Span::styled(num_str, num_style),
            Span::styled(
                "│ ",
                Style::default()
                    .fg(if is_active {
                        CODE_GUTTER_ACTIVE
                    } else {
                        CODE_RULE
                    })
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
                ("▏", Style::default().fg(CODE_GUTTER_ACTIVE).bg(bg))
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorBadge {
    Insert,
    Done,
    Normal,
    Paused,
    Ready,
    ReadOnly,
}

impl EditorBadge {
    fn label(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Done => "DONE",
            Self::Normal => "NORMAL",
            Self::Paused => "PAUSED",
            Self::Ready => "READY",
            Self::ReadOnly => "READONLY",
        }
    }

    fn style(self) -> Style {
        let fg = match self {
            Self::Insert => SYN_GREEN,
            Self::Done => Color::Rgb(125, 218, 142),
            Self::Normal => WHITE,
            Self::Paused => SYN_GOLD,
            Self::Ready => Color::Rgb(192, 192, 192),
            Self::ReadOnly => Color::Rgb(164, 164, 164),
        };
        Style::default()
            .fg(fg)
            .bg(CODE_BADGE_BG)
            .add_modifier(Modifier::BOLD)
    }
}

fn lang_accent(lang: CodeLang) -> Color {
    match lang {
        CodeLang::Rust => SYN_ORANGE,
        CodeLang::Python => SYN_BLUE,
        CodeLang::JavaScript => SYN_GOLD,
    }
}

fn run_command_parts(lang: CodeLang, filename: &str) -> (&'static str, String) {
    match lang {
        CodeLang::Rust => ("cargo", format!("run -q -- {filename}")),
        CodeLang::Python => ("python3", filename.to_owned()),
        CodeLang::JavaScript => ("node", filename.to_owned()),
    }
}

fn format_clock_ms(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[allow(clippy::too_many_arguments)]
fn draw_editor_status(
    f: &mut Frame,
    rect: Rect,
    badge_kind: EditorBadge,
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
    f.render_widget(
        Block::default().style(Style::default().bg(CODE_STATUS_BG)),
        rect,
    );
    let badge = format!(" {} ", badge_kind.label());
    let lang_txt = format!("{} ", lang.name());
    let pos_txt = match extra {
        Some(e) => format!(" {e}  "),
        None => format!(" Ln {ln}/{total_ln}, Col {col}  "),
    };
    let bw = badge.width();
    let lw = lang_txt.width();
    let pw = pos_txt.width();
    let rw = pw + lw;
    let w = rect.width as usize;
    let mid_w = w.saturating_sub(bw + rw);

    let mut spans = vec![Span::styled(badge, badge_kind.style())];
    if mid_w > 0 {
        let name = clip(&format!("  {filename}"), mid_w);
        let pad = mid_w.saturating_sub(name.width());
        spans.push(Span::styled(
            name,
            Style::default().fg(CODE_FG).bg(CODE_STATUS_BG),
        ));
        if pad > 0 {
            spans.push(Span::styled(
                " ".repeat(pad),
                Style::default().bg(CODE_STATUS_BG),
            ));
        }
    }
    let rem = w.saturating_sub(bw);
    if rem >= rw {
        spans.push(Span::styled(
            pos_txt,
            Style::default().fg(SYN_SLATE).bg(CODE_STATUS_BG),
        ));
        spans.push(Span::styled(
            lang_txt,
            Style::default()
                .fg(lang_accent(lang))
                .bg(CODE_STATUS_BG)
                .add_modifier(Modifier::BOLD),
        ));
    } else if rem > 2 {
        let combined = clip(&format!("{pos_txt}{lang_txt}"), rem);
        spans.push(Span::styled(
            combined,
            Style::default().fg(SYN_SLATE).bg(CODE_STATUS_BG),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), rect);
}

fn draw_output_panel(
    f: &mut Frame,
    rect: Rect,
    lang: CodeLang,
    filename: &str,
    completed: &[&str],
    is_done: bool,
    duration_ms: u64,
) {
    if rect.height < 2 || rect.width < 12 {
        return;
    }
    f.render_widget(
        Block::default().style(Style::default().bg(CODE_OUTPUT_BG)),
        rect,
    );
    let w = rect.width as usize;
    let total_out = completed.len();

    // Row 0: compact lifted terminal header strip (`● OUTPUT · stdout` or `● OUTPUT · 0 errors`).
    let header_rect = Rect::new(rect.x, rect.y, rect.width, 1);
    let mut h_spans = Vec::new();
    let dot_color = if is_done { SYN_GREEN } else { SYN_CYAN };
    let status_lbl = if is_done { "0 errors" } else { "stdout" };
    let left_plain = format!(" ● OUTPUT · {status_lbl} ");
    let right_plain = if is_done {
        " exit 0 ".to_owned()
    } else {
        format!(" {total_out} out ")
    };

    if left_plain.width() <= w {
        h_spans.push(Span::styled(
            " ● ",
            Style::default()
                .fg(dot_color)
                .bg(CODE_OUT_HEAD_BG)
                .add_modifier(Modifier::BOLD),
        ));
        h_spans.push(Span::styled(
            "OUTPUT",
            Style::default()
                .fg(CODE_FG)
                .bg(CODE_OUT_HEAD_BG)
                .add_modifier(Modifier::BOLD),
        ));
        h_spans.push(Span::styled(
            " · ",
            Style::default().fg(SYN_SLATE).bg(CODE_OUT_HEAD_BG),
        ));
        h_spans.push(Span::styled(
            format!("{status_lbl} "),
            Style::default().fg(dot_color).bg(CODE_OUT_HEAD_BG),
        ));
        let show_right = w >= left_plain.width() + right_plain.width() + 2;
        let fill_w = w
            .saturating_sub(left_plain.width())
            .saturating_sub(if show_right { right_plain.width() } else { 0 });
        if fill_w > 0 {
            h_spans.push(Span::styled(
                " ".repeat(fill_w),
                Style::default().bg(CODE_OUT_HEAD_BG),
            ));
        }
        if show_right {
            let r_st = if is_done {
                Style::default()
                    .fg(SYN_GREEN)
                    .bg(CODE_BADGE_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(SYN_SLATE).bg(CODE_OUT_HEAD_BG)
            };
            h_spans.push(Span::styled(right_plain, r_st));
        }
    } else {
        h_spans.push(Span::styled(
            clip(&left_plain, w),
            Style::default().fg(dot_color).bg(CODE_OUT_HEAD_BG),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(h_spans)), header_rect);

    // Row 1: shell invocation line (`$ cargo run -q -- file.rs`, `$ python3 file.py`, `$ node file.js`).
    let cmd_rect = Rect::new(rect.x, rect.y + 1, rect.width, 1);
    let (runner, args) = run_command_parts(lang, filename);
    let prefix = " $ ";
    let rem_after_prefix = w.saturating_sub(prefix.width());
    let mut cmd_spans = vec![Span::styled(
        prefix,
        Style::default()
            .fg(SYN_PURPLE)
            .bg(CODE_OUTPUT_BG)
            .add_modifier(Modifier::BOLD),
    )];
    if runner.width() < rem_after_prefix {
        cmd_spans.push(Span::styled(
            runner,
            Style::default().fg(SYN_BLUE).bg(CODE_OUTPUT_BG),
        ));
        let arg_rem = rem_after_prefix.saturating_sub(runner.width() + 1);
        if arg_rem > 0 {
            cmd_spans.push(Span::styled(
                format!(" {}", clip(&args, arg_rem)),
                Style::default().fg(SYN_SLATE).bg(CODE_OUTPUT_BG),
            ));
        }
    } else if rem_after_prefix > 0 {
        cmd_spans.push(Span::styled(
            clip(&format!("{runner} {args}"), rem_after_prefix),
            Style::default().fg(SYN_BLUE).bg(CODE_OUTPUT_BG),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(cmd_spans)), cmd_rect);

    // Middle rows: already-finished lyric lines printed to stdout (never future/untyped text).
    let show_summary = is_done && rect.height >= 3;
    let body_rows = rect.height.saturating_sub(2 + u16::from(show_summary)) as usize;
    if body_rows > 0 && !completed.is_empty() {
        let start = completed.len().saturating_sub(body_rows);
        let tail = &completed[start..];
        let last_i = tail.len().saturating_sub(1);
        let text_max = w.saturating_sub(4);
        for (i, line) in tail.iter().enumerate() {
            let row_rect = Rect::new(rect.x, rect.y + 2 + i as u16, rect.width, 1);
            let is_latest = i == last_i && !is_done;
            let arrow_fg = if is_latest {
                SYN_CYAN
            } else if is_done {
                SYN_GREEN_SOFT
            } else {
                SYN_SLATE
            };
            let txt_fg = if is_latest {
                CODE_FG
            } else if is_done {
                Color::Rgb(190, 200, 214)
            } else {
                Color::Rgb(144, 152, 166)
            };
            let spans = vec![
                Span::styled(
                    " › ",
                    Style::default()
                        .fg(arrow_fg)
                        .bg(CODE_OUTPUT_BG)
                        .add_modifier(if is_latest {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    clip(line, text_max),
                    Style::default().fg(txt_fg).bg(CODE_OUTPUT_BG),
                ),
            ];
            f.render_widget(Paragraph::new(Line::from(spans)), row_rect);
        }
    }

    // Final row when the track's last cue completes typing: exit summary.
    if show_summary {
        let sum_rect = Rect::new(rect.x, rect.bottom() - 1, rect.width, 1);
        let noun = if total_out == 1 { "line" } else { "lines" };
        let time_str = format_clock_ms(duration_ms);
        let full = format!(" ✓ Finished · {total_out} {noun} · exit code 0 ({time_str})");
        let spans = if full.width() <= w {
            vec![
                Span::styled(
                    " ✓ Finished",
                    Style::default()
                        .fg(SYN_GREEN)
                        .bg(CODE_OUTPUT_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" · ", Style::default().fg(SYN_SLATE).bg(CODE_OUTPUT_BG)),
                Span::styled(
                    format!("{total_out} {noun}"),
                    Style::default().fg(SYN_GOLD).bg(CODE_OUTPUT_BG),
                ),
                Span::styled(" · ", Style::default().fg(SYN_SLATE).bg(CODE_OUTPUT_BG)),
                Span::styled(
                    "exit code 0",
                    Style::default().fg(SYN_GREEN).bg(CODE_OUTPUT_BG),
                ),
                Span::styled(
                    format!(" ({time_str})"),
                    Style::default().fg(SYN_SLATE).bg(CODE_OUTPUT_BG),
                ),
            ]
        } else {
            vec![Span::styled(
                clip(&full, w),
                Style::default()
                    .fg(SYN_GREEN)
                    .bg(CODE_OUTPUT_BG)
                    .add_modifier(Modifier::BOLD),
            )]
        };
        f.render_widget(Paragraph::new(Line::from(spans)), sum_rect);
    }
}

/// Live-coding synced lyrics: Prettier-colored buffer starting empty with zero upcoming spoilers,
/// line numbers in the gutter, and a live/end-of-song OUTPUT terminal panel.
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
    let body_depth = body_bracket_depth(lang);

    // Pre-compute active cue typewriter progress so we know whether stdout & closing brace emit.
    let mut active_cells: Vec<CharCell> = Vec::new();
    let mut active_vis: Option<usize> = None;
    let mut active_flash: usize = 0;
    let mut is_typing = false;
    let mut active_done = false;

    if let Some(ai) = active_idx {
        let cue = &cues[ai];
        let toks = code_tokens_for_lyric(&cue.text, ai, lang);
        active_cells = flatten_tokens(&toks, body_depth);
        let total_chars = active_cells.len();
        if d.motion && total_chars > 0 {
            let since = pos_ms.saturating_sub(cue.ms) as f64;
            let span = if let Some(next) = cues.get(ai + 1) {
                next.ms.saturating_sub(cue.ms).clamp(900, 13000) as f64
            } else {
                // Keep final-cue typing crisp even when the track has a long instrumental outro.
                let tail = duration_ms.saturating_sub(cue.ms);
                if tail > 0 {
                    tail.clamp(900, 5200) as f64
                } else {
                    4200.0
                }
            };
            // Type strictly from 0 across the first ~76% of the cue duration, then rest smoothly.
            let raw_p = (since / (span * 0.76).max(650.0)).clamp(0.0, 1.0);
            let ease_p = raw_p * 0.86 + (1.0 - (1.0 - raw_p).powi(2)) * 0.14;
            let n = (ease_p * total_chars as f64).round() as usize;
            let still_typing = n < total_chars;
            is_typing = playing && still_typing;
            active_done = !still_typing;
            active_vis = Some(n);
            active_flash = if is_typing { 2 } else { 0 };
        } else {
            active_done = true;
            active_vis = None;
            active_flash = 0;
        }
    }

    let is_song_done = is_now_playing && active_idx == Some(cues.len() - 1) && active_done;

    // Collect strictly already-finished non-empty lyric lines for stdout (never untyped text).
    let mut completed_stdout: Vec<&str> = Vec::new();
    if let Some(ai) = active_idx {
        for cue in &cues[..ai] {
            let t = cue.text.trim();
            if !t.is_empty() {
                completed_stdout.push(t);
            }
        }
        if active_done {
            let t = cues[ai].text.trim();
            if !t.is_empty() {
                completed_stdout.push(t);
            }
        }
    }

    let show_status = area.height >= 6;
    let avail_h = area.height.saturating_sub(u16::from(show_status));
    let output_h: u16 = if is_song_done && area.height >= 12 {
        let want = (3 + completed_stdout.len().min(5)) as u16;
        let max_out = (avail_h / 2).max(4).min(avail_h.saturating_sub(5));
        if max_out >= 3 { want.min(max_out) } else { 0 }
    } else if !completed_stdout.is_empty() && area.height >= 14 {
        let want = (2 + completed_stdout.len().min(2)).min(4) as u16;
        if avail_h.saturating_sub(want) >= 7 {
            want
        } else {
            0
        }
    } else {
        0
    };

    let body_h = avail_h.saturating_sub(output_h);
    let body = Rect::new(area.x, area.y, area.width, body_h);
    let output_rect = Rect::new(area.x, body.bottom(), area.width, output_h);
    let status_rect = Rect::new(
        area.x,
        output_rect.bottom(),
        area.width,
        u16::from(show_status),
    );

    // Reserve stable gutter width so the `│` column never shifts mid-song.
    let max_track_lines = 2 + cues.len() + 1;
    let gutter_digits = max_track_lines.max(10).to_string().len().max(2);
    let code_w = (body.width as usize)
        .saturating_sub(gutter_digits + 5)
        .max(8);

    let mut rows = Vec::with_capacity(active_idx.map_or(4, |a| a + 5));
    let mut line_no = 1usize;
    for htoks in header_lines(title, artist, lang) {
        push_wrapped_statement(
            &mut rows,
            line_no,
            None,
            RowTone::Header,
            &htoks,
            0,
            code_w,
            None,
            false,
            0,
        );
        line_no += 1;
    }

    let (cursor_ln, cursor_col) = match active_idx {
        None => {
            // Completely clean blank start — zero upcoming lyric spoilers.
            let mut blank = Vec::new();
            if is_now_playing {
                push_tok(&mut blank, Tok::Plain, "  ");
            } else {
                let prefix = if lang == CodeLang::Python { "#" } else { "//" };
                push_tok(
                    &mut blank,
                    Tok::Comment,
                    format!("  {prefix} press Space to run & type lyrics..."),
                );
            }
            let (_, c) = push_wrapped_statement(
                &mut rows,
                line_no,
                None,
                RowTone::Active,
                &blank,
                body_depth,
                code_w,
                None,
                true,
                0,
            );
            let ln = line_no;
            line_no += 1;
            (ln, c)
        }
        Some(ai) => {
            // Render ONLY completed past cues (0..ai) — never upcoming cues (ci > ai).
            for (ci, cue) in cues[..ai].iter().enumerate() {
                let toks = code_tokens_for_lyric(&cue.text, ci, lang);
                push_wrapped_statement(
                    &mut rows,
                    line_no,
                    Some(cue.ms),
                    RowTone::Past,
                    &toks,
                    body_depth,
                    code_w,
                    None,
                    false,
                    0,
                );
                line_no += 1;
            }

            // Render active cue typing strictly from column 0.
            let active_tone = if is_song_done {
                RowTone::Past
            } else {
                RowTone::Active
            };
            let (_, col) = push_wrapped_cells(
                &mut rows,
                line_no,
                Some(cues[ai].ms),
                active_tone,
                &active_cells,
                code_w,
                active_vis,
                !is_song_done,
                active_flash,
            );
            let mut ln = line_no;
            let mut cur_col = col;
            line_no += 1;

            // Once the final lyric line finishes typing, close the function block cleanly.
            if is_song_done {
                let (close_toks, close_depth) = footer_line(title, lang);
                let (_, c) = push_wrapped_statement(
                    &mut rows,
                    line_no,
                    None,
                    RowTone::Active,
                    &close_toks,
                    close_depth,
                    code_w,
                    None,
                    true,
                    0,
                );
                ln = line_no;
                cur_col = c;
                line_no += 1;
            }
            (ln, cur_col)
        }
    };

    let typed_lines = line_no.saturating_sub(1);
    let view_h = body.height as usize;
    let max_start = rows.len().saturating_sub(view_h);
    let start = (max_start as isize + d.lyric_scroll).clamp(0, max_start as isize) as usize;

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

    if output_h > 0 {
        let summary_ms = if duration_ms > 0 {
            duration_ms
        } else {
            cues.last().map_or(pos_ms, |c| c.ms)
        };
        draw_output_panel(
            f,
            output_rect,
            lang,
            &filename,
            &completed_stdout,
            is_song_done,
            summary_ms,
        );
    }

    if show_status {
        let badge_kind = if !is_now_playing || active_idx.is_none() {
            EditorBadge::Ready
        } else if is_song_done {
            EditorBadge::Done
        } else if !playing {
            EditorBadge::Paused
        } else if is_typing {
            EditorBadge::Insert
        } else {
            EditorBadge::Normal
        };
        draw_editor_status(
            f,
            status_rect,
            badge_kind,
            &filename,
            cursor_ln,
            typed_lines,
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
    let body_depth = body_bracket_depth(lang);
    let total_lines = 2 + lines.len() + 1;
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
            0,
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
            body_depth,
            code_w,
            None,
            false,
            0,
        );
        line_no += 1;
    }
    let (close_toks, close_depth) = footer_line(title, lang);
    push_wrapped_statement(
        &mut rows,
        line_no,
        None,
        RowTone::Header,
        &close_toks,
        close_depth,
        code_w,
        None,
        false,
        0,
    );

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
            EditorBadge::ReadOnly,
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
                assert!(
                    toks.iter().any(|(k, _)| *k == Tok::Quote),
                    "expected separated Quote token for {lang:?} variant {idx}"
                );
                assert!(
                    toks.iter().any(|(k, _)| *k == Tok::Escape),
                    "expected Escape token for {lang:?} variant {idx}"
                );
            }
            let interlude = code_tokens_for_lyric("   ", 0, lang);
            assert_eq!(interlude[0].0, Tok::Comment);
        }
        // Rainbow brackets inside Rust nested `if playing { sing("hi (ok)"); }` skip string parens.
        let nested = code_tokens_for_lyric("hi (ok)", 4, CodeLang::Rust);
        let flat = flatten_tokens(&nested, body_bracket_depth(CodeLang::Rust));
        let braces: Vec<(&str, Tok)> = flat
            .iter()
            .filter(|c| matches!(c.g.as_str(), "{" | "}" | "(" | ")"))
            .map(|c| (c.g.as_str(), c.tok))
            .collect();
        assert_eq!(
            braces,
            vec![
                ("{", Tok::Br1),
                ("(", Tok::Br2),
                ("(", Tok::Str),
                (")", Tok::Str),
                (")", Tok::Br2),
                ("}", Tok::Br1),
            ]
        );
        // Header `{` and footer `}` both map to `Br0`.
        let (close_rs, depth_rs) = footer_line("Midnight Groove", CodeLang::Rust);
        assert_eq!(flatten_tokens(&close_rs, depth_rs)[0].tok, Tok::Br0);
        let (close_py, _) = footer_line("Midnight Groove", CodeLang::Python);
        let py_close: String = close_py.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(py_close, "midnight_groove(\"live\")");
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
