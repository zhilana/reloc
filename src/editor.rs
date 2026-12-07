//! Single-line field for queries and OAuth file paths. Offsets stay on graphemes.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub struct Editor {
    pub value: String,
    cursor: usize,
}

impl Editor {
    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    pub fn set(&mut self, text: &str) {
        self.clear();
        self.insert(text);
    }

    pub fn insert(&mut self, text: &str) {
        let mut inserted = String::new();
        for ch in text.chars().filter(|c| !c.is_control()) {
            if self.value.len() + inserted.len() + ch.len_utf8() > 32768 {
                break;
            }
            inserted.push(ch);
        }
        self.value.insert_str(self.cursor, &inserted);
        self.cursor += inserted.len();
        // Inserting between clusters may join the following suffix (e.g. emoji ZWJ).
        if self.cursor < self.value.len() {
            self.cursor = self
                .value
                .grapheme_indices(true)
                .find(|(i, _)| *i >= self.cursor)
                .map_or(self.value.len(), |(i, _)| i);
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        let prev = |this: &Self| {
            this.value[..this.cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |p| p.0)
        };
        let next = |this: &Self| {
            this.cursor
                + this.value[this.cursor..]
                    .graphemes(true)
                    .next()
                    .map_or(0, str::len)
        };
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => self.clear(),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(c.encode_utf8(&mut [0; 4]))
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Left => self.cursor = prev(self),
            KeyCode::Right => self.cursor = next(self),
            KeyCode::Backspace => {
                let start = prev(self);
                self.value.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            KeyCode::Delete => {
                let end = next(self);
                self.value.replace_range(self.cursor..end, "");
            }
            _ => (),
        }
    }

    /// Return the visible suffix and the cursor column, reserving one cell for the caret.
    pub fn window(&self, width: u16) -> (&str, u16) {
        let room = width.saturating_sub(1) as usize;
        let mut col = 0;
        let mut start = self.cursor;
        for (at, g) in self.value[..self.cursor].grapheme_indices(true).rev() {
            let w = g.width();
            if col + w > room {
                break;
            }
            col += w;
            start = at;
        }
        (&self.value[start..], col as u16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edits_and_scrolls_queries_in_cells_not_bytes() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut e = Editor::default();
        e.insert("é水a\u{301}");
        assert_eq!(e.window(4), ("水a\u{301}", 3));
        e.key(key(KeyCode::Left));
        e.key(key(KeyCode::Backspace));
        e.insert("B\n");
        assert_eq!(e.value, "éBa\u{301}");
        e.key(key(KeyCode::Delete));
        assert_eq!(e.value, "éB");
    }
}
