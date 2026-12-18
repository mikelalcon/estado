//! Lightweight Markdown for chat and inspector bodies (#161).
//!
//! `**bold**` / `__bold__`, `*italic*` / `_italic_`, `` `code` ``, `#` headings, `-` / `*` / `+`
//! bullets, numbered items, fenced code blocks and `[text](url)` links become styled spans with
//! their markers stripped. The lines come back already word-wrapped to the width they are drawn
//! at, so line counts (scroll clamping, bottom-anchored chats) stay exact. Anything that does
//! not parse is shown as typed.

use super::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// A styled piece of text.
type Frag = (String, Style);

/// A word to wrap: its pieces plus the style of the space in front of it.
struct Word {
    frags: Vec<Frag>,
    sep: Style,
}

/// Widest indent kept for nested list items and indented paragraphs.
const MAX_INDENT: usize = 8;

/// Render `text` as styled lines at most `width` columns wide. `base` styles plain text;
/// `mentions` highlights `@handle` words (chat messages).
pub fn lines(text: &str, width: usize, base: Style, mentions: bool) -> Vec<Line<'static>> {
    let width = width.max(4);
    let mut out = Vec::new();
    let mut in_code = false;
    for raw in text.trim_end().split('\n') {
        let raw = raw.replace('\t', "    ");
        let raw = raw.trim_end();
        let body = raw.trim_start();
        if body.starts_with("```") || body.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            code_line(&mut out, raw, width);
            continue;
        }
        if body.is_empty() {
            out.push(Line::default());
            continue;
        }
        let indent = (raw.len() - body.len()).min(MAX_INDENT).min(width / 4);
        let pad = " ".repeat(indent);
        if let Some(title) = heading(body) {
            let frags = inline(title, theme::heading());
            wrap(&mut out, frags, width, Vec::new(), "", None);
        } else if let Some((marker, rest)) = list_item(body) {
            let lead = vec![
                Span::raw(pad.clone()),
                Span::styled(marker, theme::accent()),
            ];
            let hang = " ".repeat(spans_width(&lead));
            let mention = mentions.then_some(base);
            wrap(&mut out, inline(rest, base), width, lead, &hang, mention);
        } else {
            let lead = vec![Span::raw(pad.clone())];
            wrap(
                &mut out,
                inline(body, base),
                width,
                lead,
                &pad,
                mentions.then_some(base),
            );
        }
    }
    out
}

/// `# Title` (one to six `#`, then a space): the title.
fn heading(body: &str) -> Option<&str> {
    let hashes = body.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    body[hashes..].strip_prefix(' ').map(str::trim)
}

/// `- item`, `* item`, `+ item` (shown as `• item`) or `1. item` / `1) item`: the marker to
/// draw and the item text.
fn list_item(body: &str) -> Option<(String, &str)> {
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = body.strip_prefix(bullet)
            && !rest.trim().is_empty()
        {
            return Some(("• ".to_string(), rest.trim_start()));
        }
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let after = &body[digits..];
        for delim in [". ", ") "] {
            if let Some(rest) = after.strip_prefix(delim)
                && !rest.trim().is_empty()
            {
                let marker = format!("{}{} ", &body[..digits], &delim[..1]);
                return Some((marker, rest.trim_start()));
            }
        }
    }
    None
}

/// One line of a fenced code block: a dim `│ ` gutter and the code as typed, dimmed, broken
/// at the width (code never word-wraps).
fn code_line(out: &mut Vec<Line<'static>>, raw: &str, width: usize) {
    let avail = width.saturating_sub(2).max(1);
    let mut rows: Vec<String> = vec![String::new()];
    let mut row_w = 0;
    for ch in raw.chars() {
        let cw = char_width(ch);
        if row_w + cw > avail && row_w > 0 {
            rows.push(String::new());
            row_w = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(ch);
        }
        row_w += cw;
    }
    for row in rows {
        out.push(Line::from(vec![
            Span::styled("│ ", theme::muted()),
            Span::styled(row, theme::muted()),
        ]));
    }
}

/// Inline spans of `text` in `style`, markers stripped.
fn inline(text: &str, style: Style) -> Vec<Frag> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    parse(&chars, style, &mut out);
    out
}

fn parse(chars: &[char], style: Style, out: &mut Vec<Frag>) {
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((taken, frags)) = span_at(chars, i, style) {
            if !plain.is_empty() {
                out.push((std::mem::take(&mut plain), style));
            }
            out.extend(frags);
            i += taken;
        } else {
            plain.push(chars[i]);
            i += 1;
        }
    }
    if !plain.is_empty() {
        out.push((plain, style));
    }
}

/// The Markdown span starting at `chars[i]`, if one does: how many chars it takes and its
/// pieces.
fn span_at(chars: &[char], i: usize, style: Style) -> Option<(usize, Vec<Frag>)> {
    let rest = &chars[i..];
    let c = rest[0];
    let mut frags = Vec::new();
    match c {
        '`' => {
            let len = rest[1..].iter().position(|&x| x == '`')?;
            if len == 0 {
                return None;
            }
            frags.push((rest[1..=len].iter().collect(), theme::code()));
            Some((len + 2, frags))
        }
        '*' | '_' if rest.get(1) == Some(&c) => {
            if !opens(chars, i, 2) {
                return None;
            }
            let end = (3..rest.len().saturating_sub(1))
                .find(|&j| rest[j] == c && rest[j + 1] == c && !rest[j - 1].is_whitespace())?;
            parse(
                &rest[2..end],
                style.add_modifier(Modifier::BOLD),
                &mut frags,
            );
            Some((end + 2, frags))
        }
        '*' | '_' => {
            if !opens(chars, i, 1) {
                return None;
            }
            let end = (2..rest.len()).find(|&j| {
                rest[j] == c
                    && rest[j - 1] != c
                    && !rest[j - 1].is_whitespace()
                    && rest
                        .get(j + 1)
                        .is_none_or(|&n| n != c && !n.is_alphanumeric())
            })?;
            parse(
                &rest[1..end],
                style.add_modifier(Modifier::ITALIC),
                &mut frags,
            );
            Some((end + 1, frags))
        }
        '[' => {
            let close = rest.iter().position(|&x| x == ']')?;
            if close < 2 || rest.get(close + 1) != Some(&'(') {
                return None;
            }
            let paren = close + 2 + rest[close + 2..].iter().position(|&x| x == ')')?;
            let url: String = rest[close + 2..paren].iter().collect();
            if url.is_empty() || url.contains(char::is_whitespace) {
                return None;
            }
            parse(
                &rest[1..close],
                style.add_modifier(Modifier::UNDERLINED),
                &mut frags,
            );
            frags.push((format!(" ({url})"), theme::muted()));
            Some((paren + 1, frags))
        }
        _ => None,
    }
}

/// Whether the `n`-char delimiter at `chars[i]` can open emphasis: text follows it right away
/// and it doesn't sit inside a word (`snake_case`, `a*b`).
fn opens(chars: &[char], i: usize, n: usize) -> bool {
    let next_ok = chars.get(i + n).is_some_and(|c| !c.is_whitespace());
    let prev_ok = i == 0 || !chars[i - 1].is_alphanumeric();
    next_ok && prev_ok
}

/// Word-wrap `frags` into lines of at most `width` columns: the first line starts with `lead`,
/// the rest with `hang`. Words longer than a line are broken. `mention_base`: highlight
/// `@handle` words written in that style.
fn wrap(
    out: &mut Vec<Line<'static>>,
    frags: Vec<Frag>,
    width: usize,
    lead: Vec<Span<'static>>,
    hang: &str,
    mention_base: Option<Style>,
) {
    let mut words = vec![Word {
        frags: Vec::new(),
        sep: Style::default(),
    }];
    for (text, style) in frags {
        for (i, piece) in text.split(' ').enumerate() {
            if i > 0 {
                words.push(Word {
                    frags: Vec::new(),
                    sep: style,
                });
            }
            if piece.is_empty() {
                continue;
            }
            let style = match mention_base {
                Some(base) if style == base && piece.starts_with('@') && piece.len() > 1 => {
                    theme::mention()
                }
                _ => style,
            };
            if let Some(word) = words.last_mut() {
                word.frags.push((piece.to_string(), style));
            }
        }
    }

    let mut line = Wrapped {
        avail: width.saturating_sub(spans_width(&lead)).max(1),
        spans: lead,
        used: 0,
        started: false,
        hang,
        hang_avail: width.saturating_sub(char_count_width(hang)).max(1),
        emitted: 0,
    };
    for word in words {
        let w: usize = word.frags.iter().map(|(t, _)| char_count_width(t)).sum();
        if w > line.avail {
            if line.started {
                line.flush(out);
            }
            for (text, style) in word.frags {
                for ch in text.chars() {
                    let cw = char_width(ch);
                    if line.used + cw > line.avail && line.used > 0 {
                        line.flush(out);
                    }
                    line.push(ch.to_string(), style, cw);
                }
            }
            continue;
        }
        if line.started && line.used + 1 + w > line.avail {
            line.flush(out);
        }
        if line.started {
            line.push(" ".to_string(), word.sep, 1);
        }
        for (text, style) in word.frags {
            let tw = char_count_width(&text);
            line.push(text, style, tw);
        }
    }
    if line.started || line.emitted == 0 {
        line.flush(out);
    }
}

/// The line being filled by [`wrap`].
struct Wrapped<'h> {
    spans: Vec<Span<'static>>,
    /// Columns of text after the lead / hang.
    used: usize,
    avail: usize,
    started: bool,
    /// Indent of continuation lines and the room left after it.
    hang: &'h str,
    hang_avail: usize,
    emitted: usize,
}

impl Wrapped<'_> {
    /// Finish the line and start a continuation line.
    fn flush(&mut self, out: &mut Vec<Line<'static>>) {
        let next = vec![Span::raw(self.hang.to_string())];
        out.push(Line::from(std::mem::replace(&mut self.spans, next)));
        self.used = 0;
        self.avail = self.hang_avail;
        self.started = false;
        self.emitted += 1;
    }

    /// Append text, merging it into the last span when the style matches.
    fn push(&mut self, text: String, style: Style, w: usize) {
        match self.spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(&text),
            _ => self.spans.push(Span::styled(text, style)),
        }
        self.used += w;
        self.started = true;
    }
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn char_count_width(s: &str) -> usize {
    Span::raw(s).width()
}

fn char_width(c: char) -> usize {
    let mut buf = [0u8; 4];
    char_count_width(c.encode_utf8(&mut buf))
}

#[cfg(test)]
mod tests {
    use super::lines;
    use crate::tui::theme;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::Line;

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn texts(md: &str, width: usize) -> Vec<String> {
        lines(md, width, Style::default(), false)
            .iter()
            .map(text)
            .collect()
    }

    /// Style of the span holding `needle` on `line`.
    fn style_of(line: &Line<'_>, needle: &str) -> Style {
        line.spans
            .iter()
            .find(|s| s.content.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not in {:?}", text(line)))
            .style
    }

    #[test]
    fn inline_markers_become_styles_and_disappear() {
        let out = lines(
            "**Ship** it *now* with `cargo test` and __care__",
            80,
            Style::default(),
            false,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(text(&out[0]), "Ship it now with cargo test and care");
        assert!(
            style_of(&out[0], "Ship")
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            style_of(&out[0], "now")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert!(
            style_of(&out[0], "care")
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(style_of(&out[0], "cargo test"), theme::code());
        assert!(
            !style_of(&out[0], " it ")
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn plain_asterisks_underscores_and_task_refs_stay_literal() {
        assert_eq!(
            texts("2 * 3 * 4 = snake_case_name, a*b and #143 done", 80),
            vec!["2 * 3 * 4 = snake_case_name, a*b and #143 done"]
        );
        assert_eq!(
            texts("**unclosed and `open", 80),
            vec!["**unclosed and `open"]
        );
    }

    #[test]
    fn headings_bullets_numbers_and_links() {
        let out = lines(
            "# Plan\n- first\n* second\n  - nested\n1. one\nSee [the docs](https://e.io/x).",
            80,
            Style::default(),
            false,
        );
        let t: Vec<String> = out.iter().map(text).collect();
        assert_eq!(
            t,
            vec![
                "Plan",
                "• first",
                "• second",
                "  • nested",
                "1. one",
                "See the docs (https://e.io/x).",
            ]
        );
        assert_eq!(style_of(&out[0], "Plan"), theme::heading());
        assert_eq!(style_of(&out[5], "https://e.io/x"), theme::muted());
        assert!(
            style_of(&out[5], "the docs")
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    #[test]
    fn fenced_code_is_indented_dimmed_and_never_parsed() {
        let out = lines(
            "Run:\n```sh\ncargo **test** -p x\n```\ndone",
            80,
            Style::default(),
            false,
        );
        let t: Vec<String> = out.iter().map(text).collect();
        assert_eq!(t, vec!["Run:", "│ cargo **test** -p x", "done"]);
        assert_eq!(style_of(&out[1], "cargo"), theme::muted());
    }

    #[test]
    fn wrapping_fits_the_width_and_hangs_list_items() {
        let out = texts(
            "- a bullet item that is long enough to wrap twice over here",
            20,
        );
        assert_eq!(
            out,
            vec![
                "• a bullet item that",
                "  is long enough to",
                "  wrap twice over",
                "  here",
            ]
        );
        let long = lines(
            "**bold words** then averyveryverylongunbrokenword end",
            12,
            Style::default(),
            false,
        );
        for l in &long {
            assert!(l.width() <= 12, "{:?} wider than 12", text(l));
        }
        let joined: String = long.iter().map(text).collect::<Vec<_>>().join("");
        assert!(joined.contains("averyveryver"), "hard-split: {joined:?}");
        let code = texts("```\nabcdefghijklmnopqrstuvwxyz\n```", 12);
        assert_eq!(code, vec!["│ abcdefghij", "│ klmnopqrst", "│ uvwxyz"]);
    }

    #[test]
    fn mentions_are_highlighted_only_when_asked() {
        let out = lines("hey @maya/claude-owl, **look**", 80, Style::default(), true);
        assert_eq!(text(&out[0]), "hey @maya/claude-owl, look");
        assert_eq!(style_of(&out[0], "@maya"), theme::mention());
        let plain = lines("hey @maya", 80, Style::default(), false);
        assert_eq!(style_of(&plain[0], "@maya"), Style::default());
    }

    #[test]
    fn blank_lines_are_kept_and_trailing_ones_dropped() {
        assert_eq!(texts("a\n\nb\n\n", 80), vec!["a", "", "b"]);
    }
}
