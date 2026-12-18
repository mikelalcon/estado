//! Shared cursor-editing text field for every TUI input (#158).
//!
//! One `TextInput` backs the docked reply box (one per draft), every Composer modal and the
//! Quick Jump query, so they all edit the same way: readline-style keys, a char-index cursor
//! that never splits a UTF-8 sequence, and views that report where the real terminal cursor
//! goes (`frame.set_cursor_position`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Span;

/// What a key did to a [`TextInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The text changed.
    Edited,
    /// Only the cursor moved (or an edit key had nothing to act on).
    Moved,
    /// Not an editing key: the caller decides (Enter, Esc, Tab, …).
    Unhandled,
}

/// Editable text plus a cursor counted in chars (`0..=char_count`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextInput {
    value: String,
    cursor: usize,
    /// Column ↑/↓ aim for across shorter lines; any other key forgets it.
    goal: Option<usize>,
}

/// Visible slice of a field drawn on one row, plus the cursor column inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineView {
    pub text: String,
    pub cursor_col: u16,
}

/// Rows of a wrapped field plus the cursor's `(row, col)` among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrapView {
    pub rows: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: u16,
}

impl TextInput {
    /// A field holding `text` with the cursor at its end.
    pub fn new(text: &str) -> Self {
        let mut input = Self::default();
        input.insert_str(text);
        input
    }

    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Cursor position in chars.
    pub fn cursor(&self) -> usize {
        self.cursor.min(self.char_count())
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn char_count(&self) -> usize {
        self.value.chars().count()
    }

    pub fn set_cursor(&mut self, char_idx: usize) {
        self.cursor = char_idx.min(self.char_count());
        self.goal = None;
    }

    pub fn insert_char(&mut self, ch: char) {
        let mut buf = [0u8; 4];
        self.insert_str(ch.encode_utf8(&mut buf));
    }

    /// Insert at the cursor. Line endings are normalised and control characters dropped, so
    /// the value only ever holds printable text and `\n`.
    pub fn insert_str(&mut self, text: &str) {
        let clean = normalize_paste(text);
        if clean.is_empty() {
            return;
        }
        let cur = self.cursor();
        let at = self.byte_at(cur);
        self.value.insert_str(at, &clean);
        self.cursor = cur + clean.chars().count();
        self.goal = None;
    }

    /// Apply a readline-style editing key. Enter, Tab, Esc and anything else the field doesn't
    /// own come back as [`Edit::Unhandled`]. `multiline` lets ↑/↓ move between lines.
    pub fn handle_key(&mut self, key: &KeyEvent, multiline: bool) -> Edit {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let chars: Vec<char> = self.value.chars().collect();
        let len = chars.len();
        let cur = self.cursor.min(len);
        let next = (cur + 1).min(len);
        let prev = cur.saturating_sub(1);
        match key.code {
            KeyCode::Char(c) if !ctrl && !alt => {
                self.insert_char(c);
                Edit::Edited
            }
            KeyCode::Char('a') if ctrl => self.move_to(line_start(&chars, cur)),
            KeyCode::Char('e') if ctrl => self.move_to(line_end(&chars, cur)),
            KeyCode::Char('b') if ctrl => self.move_to(prev),
            KeyCode::Char('f') if ctrl => self.move_to(next),
            KeyCode::Char('b') if alt => self.move_to(word_left(&chars, cur)),
            KeyCode::Char('f') if alt => self.move_to(word_right(&chars, cur)),
            KeyCode::Char('h') if ctrl => self.delete_range(prev, cur),
            KeyCode::Char('d') if ctrl => self.delete_range(cur, next),
            KeyCode::Char('d') if alt => self.delete_range(cur, word_right(&chars, cur)),
            KeyCode::Char('w') if ctrl => self.delete_range(rubout_start(&chars, cur), cur),
            KeyCode::Char('u') if ctrl => self.delete_range(line_start(&chars, cur), cur),
            KeyCode::Char('k') if ctrl => {
                // At a line end Ctrl+K joins the next line, like Emacs.
                let end = line_end(&chars, cur);
                self.delete_range(cur, if end == cur { next } else { end })
            }
            KeyCode::Backspace if ctrl || alt => self.delete_range(word_left(&chars, cur), cur),
            KeyCode::Backspace => self.delete_range(prev, cur),
            KeyCode::Delete => self.delete_range(cur, next),
            KeyCode::Left if ctrl || alt => self.move_to(word_left(&chars, cur)),
            KeyCode::Right if ctrl || alt => self.move_to(word_right(&chars, cur)),
            KeyCode::Left => self.move_to(prev),
            KeyCode::Right => self.move_to(next),
            KeyCode::Home => self.move_to(line_start(&chars, cur)),
            KeyCode::End => self.move_to(line_end(&chars, cur)),
            KeyCode::Up if multiline => self.move_vertical(&chars, cur, false),
            KeyCode::Down if multiline => self.move_vertical(&chars, cur, true),
            _ => Edit::Unhandled,
        }
    }

    /// The `@handle` being typed at the cursor (#161): `(start, end, query)` where `start..end`
    /// are the char indices of the whole `@handle` token and `query` is the part between `@` and
    /// the cursor. Only an `@` that starts a word counts, and it needs at least one character.
    pub fn mention_at_cursor(&self) -> Option<(usize, usize, String)> {
        let chars: Vec<char> = self.value.chars().collect();
        let cur = self.cursor().min(chars.len());
        let mut name_start = cur;
        while name_start > 0 && is_handle_char(chars[name_start - 1]) {
            name_start -= 1;
        }
        if name_start == 0 || name_start == cur || chars[name_start - 1] != '@' {
            return None;
        }
        let at = name_start - 1;
        if at > 0 && !chars[at - 1].is_whitespace() {
            return None;
        }
        let mut end = cur;
        while end < chars.len() && is_handle_char(chars[end]) {
            end += 1;
        }
        Some((at, end, chars[name_start..cur].iter().collect()))
    }

    /// Replace chars `start..end` with `text`, cursor right after it (mention completion).
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let len = self.char_count();
        let (start, end) = (start.min(len), end.min(len).max(start.min(len)));
        let (a, b) = (self.byte_at(start), self.byte_at(end));
        self.value.replace_range(a..b, text);
        self.cursor = start + text.chars().count();
        self.goal = None;
    }

    /// One-row view `width` columns wide, scrolled horizontally so the cursor stays visible.
    /// Newlines show as `↵`.
    pub fn single_line_view(&self, width: u16) -> LineView {
        let width = usize::from(width.max(1));
        let shown: Vec<(char, usize)> = self
            .value
            .chars()
            .map(|c| if c == '\n' { '↵' } else { c })
            .map(|c| (c, char_width(c)))
            .collect();
        let cur = self.cursor().min(shown.len());
        let cursor_col: usize = shown[..cur].iter().map(|(_, w)| w).sum();
        // Leftmost char boundary that still leaves the cursor a column inside the box.
        let min_start = (cursor_col + 1).saturating_sub(width);
        let (mut start_idx, mut start_col) = (0, 0);
        while start_col < min_start && start_idx < shown.len() {
            start_col += shown[start_idx].1;
            start_idx += 1;
        }
        let mut text = String::new();
        let mut col = start_col;
        for &(c, w) in &shown[start_idx..] {
            if col + w > start_col + width {
                break;
            }
            text.push(c);
            col += w;
        }
        LineView {
            text,
            cursor_col: to_u16(cursor_col - start_col),
        }
    }

    /// Word-wrapped rows for a box `width` columns wide (one column is kept free so the cursor
    /// fits after the last char of a row) and where the cursor lands among them.
    pub fn wrapped_view(&self, width: u16) -> WrapView {
        let wrap = usize::from(width).saturating_sub(1).max(1);
        let chars: Vec<char> = self.value.chars().collect();
        let cur = self.cursor().min(chars.len());
        let mut rows = Vec::new();
        let (mut cursor_row, mut cursor_col) = (0, 0);
        let mut start = 0;
        loop {
            let end = line_end(&chars, start);
            let line = &chars[start..end];
            let widths: Vec<usize> = line.iter().map(|&c| char_width(c)).collect();
            for (s, e) in wrap_line(line, &widths, wrap) {
                let last_row = e == line.len();
                if cur >= start + s && (cur < start + e || (last_row && cur == start + e)) {
                    cursor_row = rows.len();
                    cursor_col = widths[s..cur - start].iter().sum();
                }
                rows.push(line[s..e].iter().collect());
            }
            if end >= chars.len() {
                break;
            }
            start = end + 1;
        }
        WrapView {
            rows,
            cursor_row,
            cursor_col: to_u16(cursor_col).min(width.saturating_sub(1)),
        }
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map_or(self.value.len(), |(b, _)| b)
    }

    fn move_to(&mut self, char_idx: usize) -> Edit {
        self.set_cursor(char_idx);
        Edit::Moved
    }

    /// Delete chars `from..to`; [`Edit::Moved`] when there was nothing to delete.
    fn delete_range(&mut self, from: usize, to: usize) -> Edit {
        self.goal = None;
        if from >= to {
            return Edit::Moved;
        }
        let (a, b) = (self.byte_at(from), self.byte_at(to));
        self.value.replace_range(a..b, "");
        self.cursor = from;
        Edit::Edited
    }

    fn move_vertical(&mut self, chars: &[char], cur: usize, down: bool) -> Edit {
        let start = line_start(chars, cur);
        let col = self.goal.unwrap_or(cur - start);
        if down {
            let end = line_end(chars, cur);
            if end >= chars.len() {
                return self.move_to(chars.len());
            }
            let next_start = end + 1;
            self.cursor = (next_start + col).min(line_end(chars, next_start));
        } else {
            if start == 0 {
                return self.move_to(0);
            }
            let prev_end = start - 1;
            self.cursor = (line_start(chars, prev_end) + col).min(prev_end);
        }
        self.goal = Some(col);
        Edit::Moved
    }
}

impl From<&str> for TextInput {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// Normalise pasted text: `\r\n` and `\r` become `\n`, tabs become spaces, other control
/// characters (escape sequences included) are dropped.
pub fn normalize_paste(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Single-line fields take pastes with newlines flattened to spaces.
pub fn flatten_newlines(text: &str) -> String {
    text.replace('\n', " ")
}

fn to_u16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// Terminal columns `c` takes (as ratatui measures it).
fn char_width(c: char) -> usize {
    let mut buf = [0u8; 4];
    Span::raw(&*c.encode_utf8(&mut buf)).width()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Characters of an `@handle` (`maya/claude-owl`).
fn is_handle_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/')
}

fn line_start(chars: &[char], cur: usize) -> usize {
    chars[..cur]
        .iter()
        .rposition(|&c| c == '\n')
        .map_or(0, |i| i + 1)
}

fn line_end(chars: &[char], cur: usize) -> usize {
    chars[cur..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |i| cur + i)
}

/// Start of the word before `cur` (readline `backward-word`).
fn word_left(chars: &[char], cur: usize) -> usize {
    let mut i = cur;
    while i > 0 && !is_word(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word(chars[i - 1]) {
        i -= 1;
    }
    i
}

/// End of the word after `cur` (readline `forward-word`).
fn word_right(chars: &[char], cur: usize) -> usize {
    let mut i = cur;
    while i < chars.len() && !is_word(chars[i]) {
        i += 1;
    }
    while i < chars.len() && is_word(chars[i]) {
        i += 1;
    }
    i
}

/// Start of the whitespace-separated word before `cur` (readline `unix-word-rubout`, Ctrl+W).
fn rubout_start(chars: &[char], cur: usize) -> usize {
    let mut i = cur;
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// Split one line (no `\n`) into `[start, end)` char ranges at most `wrap` columns wide,
/// breaking after spaces where possible. Every char lands in exactly one row.
fn wrap_line(line: &[char], widths: &[usize], wrap: usize) -> Vec<(usize, usize)> {
    let n = line.len();
    let mut rows = Vec::new();
    let mut start = 0;
    loop {
        let (mut col, mut end, mut brk) = (0, start, None);
        while end < n && col + widths[end] <= wrap {
            col += widths[end];
            if line[end].is_whitespace() {
                brk = Some(end + 1);
            }
            end += 1;
        }
        if end >= n {
            rows.push((start, n));
            return rows;
        }
        let cut = if line[end].is_whitespace() {
            // The space that overflows hangs in the spare column, unless it ends the line.
            if end + 1 < n { end + 1 } else { end }
        } else {
            brk.filter(|&b| b > start).unwrap_or(end.max(start + 1))
        };
        rows.push((start, cut));
        start = cut;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    fn press(input: &mut TextInput, keys: &[KeyEvent], multiline: bool) {
        for k in keys {
            input.handle_key(k, multiline);
        }
    }

    fn typed(text: &str) -> TextInput {
        let mut input = TextInput::default();
        for ch in text.chars() {
            assert_eq!(
                input.handle_key(&key(KeyCode::Char(ch)), true),
                Edit::Edited
            );
        }
        input
    }

    /// The text with `|` marking the cursor.
    fn shown(input: &TextInput) -> String {
        let mut s: String = input.as_str().chars().take(input.cursor()).collect();
        s.push('|');
        s.extend(input.as_str().chars().skip(input.cursor()));
        s
    }

    #[test]
    fn inserts_deletes_and_moves_by_char() {
        let mut input = typed("hello");
        assert_eq!(shown(&input), "hello|");
        press(&mut input, &[key(KeyCode::Left), key(KeyCode::Left)], false);
        assert_eq!(shown(&input), "hel|lo");
        input.insert_char('X');
        assert_eq!(shown(&input), "helX|lo");
        assert_eq!(
            input.handle_key(&key(KeyCode::Backspace), false),
            Edit::Edited
        );
        assert_eq!(shown(&input), "hel|lo");
        input.handle_key(&key(KeyCode::Delete), false);
        assert_eq!(shown(&input), "hel|o");
        input.handle_key(&ctrl('d'), false);
        assert_eq!(shown(&input), "hel|");
        // Ctrl+D / Delete at the end and Backspace at the start change nothing.
        assert_eq!(input.handle_key(&key(KeyCode::Delete), false), Edit::Moved);
        input.handle_key(&key(KeyCode::Home), false);
        assert_eq!(
            input.handle_key(&key(KeyCode::Backspace), false),
            Edit::Moved
        );
        assert_eq!(shown(&input), "|hel");
        input.handle_key(&key(KeyCode::End), false);
        assert_eq!(shown(&input), "hel|");
        assert_eq!(input.handle_key(&key(KeyCode::Right), false), Edit::Moved);
        assert_eq!(shown(&input), "hel|");
        // Ctrl+H is Backspace on terminals that send ^H.
        input.handle_key(&ctrl('h'), false);
        assert_eq!(shown(&input), "he|");
    }

    #[test]
    fn ctrl_a_and_ctrl_e_jump_to_line_start_and_end() {
        let mut input = typed("one two");
        assert_eq!(input.handle_key(&ctrl('a'), false), Edit::Moved);
        assert_eq!(shown(&input), "|one two");
        assert_eq!(input.handle_key(&ctrl('e'), false), Edit::Moved);
        assert_eq!(shown(&input), "one two|");

        // In multiline text they act on the current line only.
        let mut input = TextInput::new("first\nsecond line\nthird");
        input.set_cursor(9); // "sec|ond"
        input.handle_key(&ctrl('a'), true);
        assert_eq!(shown(&input), "first\n|second line\nthird");
        input.handle_key(&ctrl('e'), true);
        assert_eq!(shown(&input), "first\nsecond line|\nthird");
        input.handle_key(&key(KeyCode::Home), true);
        assert_eq!(input.cursor(), 6);
        input.handle_key(&key(KeyCode::End), true);
        assert_eq!(input.cursor(), 17);
    }

    #[test]
    fn unicode_is_edited_by_whole_chars() {
        let mut input = typed("añ😀日本");
        assert_eq!(input.cursor(), 5);
        input.handle_key(&key(KeyCode::Left), false);
        input.handle_key(&key(KeyCode::Left), false);
        assert_eq!(shown(&input), "añ😀|日本");
        input.handle_key(&key(KeyCode::Backspace), false);
        assert_eq!(shown(&input), "añ|日本");
        input.insert_str("ü€");
        assert_eq!(shown(&input), "añü€|日本");
        input.handle_key(&key(KeyCode::Delete), false);
        assert_eq!(shown(&input), "añü€|本");
        input.handle_key(&alt(KeyCode::Left), false);
        assert_eq!(shown(&input), "|añü€本");
        input.handle_key(&ctrl('k'), false);
        assert_eq!(input.as_str(), "");
        // A cursor set past the end is clamped, never sliced mid-char.
        let mut input = TextInput::new("é");
        input.set_cursor(99);
        assert_eq!(input.cursor(), 1);
        input.insert_char('x');
        assert_eq!(input.as_str(), "éx");
    }

    #[test]
    fn word_motion_with_alt_arrows_alt_b_f_and_ctrl_arrows() {
        let mut input = typed("foo bar.baz  qux");
        input.handle_key(&alt(KeyCode::Left), false);
        assert_eq!(shown(&input), "foo bar.baz  |qux");
        input.handle_key(&alt(KeyCode::Char('b')), false);
        assert_eq!(shown(&input), "foo bar.|baz  qux");
        input.handle_key(&KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL), false);
        assert_eq!(shown(&input), "foo |bar.baz  qux");
        input.handle_key(&alt(KeyCode::Left), false);
        assert_eq!(shown(&input), "|foo bar.baz  qux");
        input.handle_key(&alt(KeyCode::Left), false);
        assert_eq!(input.cursor(), 0);

        input.handle_key(&alt(KeyCode::Right), false);
        assert_eq!(shown(&input), "foo| bar.baz  qux");
        input.handle_key(&alt(KeyCode::Char('f')), false);
        assert_eq!(shown(&input), "foo bar|.baz  qux");
        input.handle_key(&KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), false);
        assert_eq!(shown(&input), "foo bar.baz|  qux");
        input.handle_key(&alt(KeyCode::Right), false);
        input.handle_key(&alt(KeyCode::Right), false);
        assert_eq!(shown(&input), "foo bar.baz  qux|");
    }

    #[test]
    fn word_and_line_deletion() {
        // Ctrl+W deletes the previous whitespace-separated word (unix-word-rubout).
        let mut input = typed("hello big.world  ");
        assert_eq!(input.handle_key(&ctrl('w'), false), Edit::Edited);
        assert_eq!(shown(&input), "hello |");
        input.handle_key(&ctrl('w'), false);
        assert_eq!(shown(&input), "|");

        // Alt+Backspace deletes back to the previous word start; Alt+D the next word.
        let mut input = typed("path/to file");
        input.handle_key(&alt(KeyCode::Backspace), false);
        assert_eq!(shown(&input), "path/to |");
        input.handle_key(&alt(KeyCode::Backspace), false);
        assert_eq!(shown(&input), "path/|");
        input.handle_key(&key(KeyCode::Home), false);
        input.handle_key(&alt(KeyCode::Char('d')), false);
        assert_eq!(shown(&input), "|/");

        // Ctrl+U deletes to the line start, Ctrl+K to the line end.
        let mut input = typed("abc def");
        input.set_cursor(3);
        input.handle_key(&ctrl('k'), false);
        assert_eq!(shown(&input), "abc|");
        input.set_cursor(1);
        input.handle_key(&ctrl('u'), false);
        assert_eq!(shown(&input), "|bc");

        // Multiline: only the current line; Ctrl+K at a line end joins the next line.
        let mut input = TextInput::new("one\ntwo three\nfour");
        input.set_cursor(7); // "two| three"
        input.handle_key(&ctrl('u'), true);
        assert_eq!(shown(&input), "one\n| three\nfour");
        input.handle_key(&ctrl('k'), true);
        assert_eq!(shown(&input), "one\n|\nfour");
        input.handle_key(&ctrl('k'), true);
        assert_eq!(shown(&input), "one\n|four");
    }

    #[test]
    fn up_and_down_move_between_lines_only_in_multiline() {
        let mut input = TextInput::new("first line\nab\nthird line");
        input.set_cursor(8); // "first li|ne"
        assert_eq!(input.handle_key(&key(KeyCode::Up), false), Edit::Unhandled);
        assert_eq!(
            input.handle_key(&key(KeyCode::Down), false),
            Edit::Unhandled
        );
        assert_eq!(input.cursor(), 8);

        assert_eq!(input.handle_key(&key(KeyCode::Down), true), Edit::Moved);
        assert_eq!(shown(&input), "first line\nab|\nthird line");
        // The column sticks across a shorter line, like any editor.
        input.handle_key(&key(KeyCode::Down), true);
        assert_eq!(shown(&input), "first line\nab\nthird li|ne");
        input.handle_key(&key(KeyCode::Down), true);
        assert_eq!(shown(&input), "first line\nab\nthird line|");
        input.handle_key(&key(KeyCode::Up), true);
        assert_eq!(shown(&input), "first line\nab|\nthird line");
        input.handle_key(&key(KeyCode::Up), true);
        assert_eq!(shown(&input), "first line|\nab\nthird line");
        input.set_cursor(4);
        input.handle_key(&key(KeyCode::Up), true);
        assert_eq!(input.cursor(), 0, "Up on the first line goes to its start");
    }

    #[test]
    fn enter_tab_and_esc_are_left_to_the_caller() {
        let mut input = typed("x");
        for k in [
            key(KeyCode::Enter),
            key(KeyCode::Tab),
            key(KeyCode::Esc),
            ctrl('s'),
            ctrl('o'),
            ctrl('j'),
        ] {
            assert_eq!(input.handle_key(&k, true), Edit::Unhandled, "{k:?}");
        }
        assert_eq!(input.as_str(), "x");
    }

    #[test]
    fn paste_normalisation_and_flattening() {
        assert_eq!(normalize_paste("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(normalize_paste("x\ty"), "x    y");
        assert_eq!(normalize_paste("ok\u{1b}[31mred\u{7}"), "ok[31mred");
        assert_eq!(flatten_newlines("one\ntwo\n"), "one two ");

        let mut input = typed("ab");
        input.set_cursor(1);
        input.insert_str("1\r\n2");
        assert_eq!(shown(&input), "a1\n2|b");
    }

    #[test]
    fn single_line_view_scrolls_horizontally_to_keep_the_cursor_visible() {
        let input = TextInput::new("abcdefghij");
        assert_eq!(
            input.single_line_view(5),
            LineView {
                text: "ghij".into(),
                cursor_col: 4,
            }
        );
        let mut input = input;
        input.set_cursor(2);
        assert_eq!(
            input.single_line_view(5),
            LineView {
                text: "abcde".into(),
                cursor_col: 2,
            }
        );
        // Wide chars count two columns and are never cut in half.
        let input = TextInput::new("日本語");
        let view = input.single_line_view(4);
        assert_eq!(view.text, "語");
        assert_eq!(view.cursor_col, 2);
        // Newlines show as ↵ in a one-line box.
        let input = TextInput::new("a\nb");
        assert_eq!(input.single_line_view(10).text, "a↵b");
        assert_eq!(input.single_line_view(10).cursor_col, 3);
    }

    #[test]
    fn wrapped_view_word_wraps_and_tracks_the_cursor() {
        // Width 8 leaves a column for the cursor, so text wraps at 7.
        let mut input = TextInput::new("hello world");
        let view = input.wrapped_view(8);
        assert_eq!(view.rows, vec!["hello ", "world"]);
        assert_eq!((view.cursor_row, view.cursor_col), (1, 5));
        input.set_cursor(6);
        let view = input.wrapped_view(8);
        assert_eq!((view.cursor_row, view.cursor_col), (1, 0));
        input.set_cursor(5);
        let view = input.wrapped_view(8);
        assert_eq!((view.cursor_row, view.cursor_col), (0, 5));

        let input = TextInput::new("abcdefghij");
        let view = input.wrapped_view(5);
        assert_eq!(view.rows, vec!["abcd", "efgh", "ij"]);
        assert_eq!((view.cursor_row, view.cursor_col), (2, 2));

        let mut input = TextInput::new("ab\ncd\n");
        let view = input.wrapped_view(10);
        assert_eq!(view.rows, vec!["ab", "cd", ""]);
        assert_eq!((view.cursor_row, view.cursor_col), (2, 0));
        input.set_cursor(2);
        let view = input.wrapped_view(10);
        assert_eq!((view.cursor_row, view.cursor_col), (0, 2));

        let view = TextInput::default().wrapped_view(10);
        assert_eq!(view.rows, vec![""]);
        assert_eq!((view.cursor_row, view.cursor_col), (0, 0));

        // The cursor column always fits inside the box, even after wide chars.
        let input = TextInput::new("日本語日本語");
        let view = input.wrapped_view(5);
        assert!(view.rows.iter().all(|r| r.chars().count() <= 2), "{view:?}");
        assert!(view.cursor_col < 5, "{view:?}");
    }

    #[test]
    fn mention_at_cursor_finds_the_handle_being_typed() {
        assert_eq!(
            typed("hi @cla").mention_at_cursor(),
            Some((3, 7, "cla".to_string()))
        );
        assert_eq!(
            typed("@maya/ag").mention_at_cursor(),
            Some((0, 8, "maya/ag".to_string()))
        );
        assert_eq!(typed("hi @").mention_at_cursor(), None, "needs a letter");
        assert_eq!(typed("me@host").mention_at_cursor(), None, "not mid-word");
        assert_eq!(
            typed("@ab done").mention_at_cursor(),
            None,
            "cursor left it"
        );
        // Cursor inside the handle: the whole handle is the token, the query stops at the cursor.
        let mut input = typed("ask @claude now");
        input.set_cursor(8);
        assert_eq!(input.mention_at_cursor(), Some((4, 11, "cla".to_string())));

        input.replace_range(4, 11, "@maya/claude-owl ");
        assert_eq!(shown(&input), "ask @maya/claude-owl | now");
    }
}
