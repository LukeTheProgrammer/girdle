//! The text being typed, with a cursor. It may span several lines.

use unicode_width::UnicodeWidthChar;

use crate::text::sanitize;

/// The text being typed, and where the cursor is.
///
/// `cursor` counts characters, not bytes, so moving it never lands inside a multi-byte
/// character.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Input {
    text: String,
    cursor: usize,
}

/// The input laid out in rows of a given width, for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputLayout {
    pub rows: Vec<String>,
    /// The cursor's row and column (in terminal cells).
    pub cursor: (usize, usize),
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn insert(&mut self, c: char) {
        let at = self.byte_index();
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// Inserts pasted text at the cursor, keeping its line breaks.
    pub fn insert_str(&mut self, pasted: &str) {
        // Terminals send pasted line breaks as "\r"; make them "\n" before cleaning.
        let clean = sanitize(&pasted.replace("\r\n", "\n").replace('\r', "\n"));
        let at = self.byte_index();
        self.text.insert_str(at, &clean);
        self.cursor += clean.chars().count();
    }

    /// Deletes the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte_index();
            self.text.remove(at);
        }
    }

    /// Deletes the character under the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            let at = self.byte_index();
            self.text.remove(at);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.len();
    }

    /// Empties the input and returns what was in it.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Splits the text into rows at most `width` cells wide, breaking at newlines and
    /// wherever a row is full, and finds the cursor in them.
    pub fn layout(&self, width: usize) -> InputLayout {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let mut col = 0;
        let mut cursor = None;

        for (index, c) in self.text.chars().enumerate() {
            let w = c.width().unwrap_or(0);
            if c != '\n' && col + w > width {
                rows.push(String::new());
                col = 0;
            }
            if index == self.cursor {
                cursor = Some((rows.len() - 1, col));
            }
            if c == '\n' {
                rows.push(String::new());
                col = 0;
            } else {
                rows.last_mut().expect("rows is never empty").push(c);
                col += w;
            }
        }

        let cursor = cursor.unwrap_or_else(|| {
            // The cursor is after the last character. If that row is full, it goes on the next.
            if col >= width {
                rows.push(String::new());
                (rows.len() - 1, 0)
            } else {
                (rows.len() - 1, col)
            }
        });
        InputLayout { rows, cursor }
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte_index(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map_or(self.text.len(), |(index, _)| index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> Input {
        let mut input = Input::default();
        input.insert_str(text);
        input
    }

    #[test]
    fn edits_at_the_cursor() {
        let mut input = input("héllo");
        input.home();
        input.right();
        input.right();
        input.insert('X');
        assert_eq!(input.text(), "héXllo");

        input.backspace();
        input.delete();
        assert_eq!(input.text(), "hélo");

        input.end();
        input.right();
        input.insert('!');
        assert_eq!(input.take(), "hélo!");
        assert!(input.is_empty());
    }

    #[test]
    fn paste_keeps_lines_and_drops_controls() {
        let input = input("fn main() {\r\tprintln!(\"\x1b[31mhi\x1b[0m\");\r}");
        assert_eq!(input.text(), "fn main() {\n    println!(\"hi\");\n}");
    }

    #[test]
    fn layout_wraps_and_breaks_lines() {
        let layout = input("abcdefg\nhi").layout(3);
        assert_eq!(layout.rows, vec!["abc", "def", "g", "hi"]);
        assert_eq!(layout.cursor, (3, 2));
    }

    #[test]
    fn cursor_after_a_full_row_moves_to_the_next() {
        let layout = input("abc").layout(3);
        assert_eq!(layout.rows, vec!["abc", ""]);
        assert_eq!(layout.cursor, (1, 0));
    }

    #[test]
    fn cursor_in_the_middle() {
        let mut input = input("ab\ncd");
        input.left();
        input.left();
        input.left(); // before the newline
        assert_eq!(input.layout(10).cursor, (0, 2));
        input.right(); // start of the second line
        assert_eq!(input.layout(10).cursor, (1, 0));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let layout = input("日本語").layout(4);
        assert_eq!(layout.rows, vec!["日本", "語"]);
        assert_eq!(layout.cursor, (1, 2));
    }
}
