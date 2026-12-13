//! The log line format: `<timestamp> <EVENT> <args...>`, one event per line.

/// First line of every log file.
pub const HEADER: &str = "# estado log v1";

/// One argument of an entry: a bare word, or a quoted (JSON-escaped) text.
#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Word(String),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The timestamp exactly as written in the log.
    pub ts: String,
    pub at: jiff::Timestamp,
    pub event: String,
    pub args: Vec<Token>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LogLine {
    Comment(String),
    Blank,
    Entry(Entry),
    /// A line that could not be parsed; carries the original text.
    Malformed(String),
}

/// Split a line into tokens on runs of spaces outside quotes.
fn tokenize(s: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = s;
    loop {
        rest = rest.trim_start_matches(' ');
        let Some(first) = rest.chars().next() else {
            return Some(tokens);
        };
        if first == '"' {
            let mut end = None;
            let mut escaped = false;
            for (i, c) in rest.char_indices().skip(1) {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    end = Some(i + 1);
                    break;
                }
            }
            let end = end?;
            let text: String = serde_json::from_str(&rest[..end]).ok()?;
            tokens.push(Token::Text(text));
            rest = &rest[end..];
            if !rest.is_empty() && !rest.starts_with(' ') {
                return None;
            }
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            tokens.push(Token::Word(rest[..end].to_string()));
            rest = &rest[end..];
        }
    }
}

pub fn parse_line(s: &str) -> LogLine {
    let line = s.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return LogLine::Blank;
    }
    if line.starts_with('#') {
        return LogLine::Comment(line.to_string());
    }
    let malformed = || LogLine::Malformed(line.to_string());
    let Some(tokens) = tokenize(line) else {
        return malformed();
    };
    let mut tokens = tokens.into_iter();
    let (Some(Token::Word(ts)), Some(Token::Word(event))) = (tokens.next(), tokens.next()) else {
        return malformed();
    };
    let Ok(at) = ts.parse::<jiff::Timestamp>() else {
        return malformed();
    };
    LogLine::Entry(Entry {
        ts,
        at,
        event,
        args: tokens.collect(),
    })
}

pub fn parse_all(text: &str) -> Vec<LogLine> {
    text.lines().map(parse_line).collect()
}

/// Render one entry without a trailing newline. `Text` is always quoted.
pub fn render_entry(ts: &str, event: &str, args: &[Token]) -> String {
    let mut out = format!("{ts} {event}");
    for arg in args {
        out.push(' ');
        match arg {
            Token::Word(w) => out.push_str(w),
            Token::Text(t) => out.push_str(&serde_json::to_string(t).expect("string serializes")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entry_with_words_and_text() {
        let LogLine::Entry(e) = parse_line(
            r#"2026-12-10T15:20:44+01:00 SUBTASK_PROGRESS 9.1 40% "Format drafted" "cargo build slow""#,
        ) else {
            panic!()
        };
        assert_eq!(e.ts, "2026-12-10T15:20:44+01:00");
        assert_eq!(e.event, "SUBTASK_PROGRESS");
        assert_eq!(
            e.args,
            vec![
                Token::Word("9.1".into()),
                Token::Word("40%".into()),
                Token::Text("Format drafted".into()),
                Token::Text("cargo build slow".into())
            ]
        );
    }

    #[test]
    fn text_round_trips_escapes() {
        for s in [
            "say \"hi\"",
            "back\\slash",
            "two\nlines",
            "tab\there",
            "emoji ✅ ok",
            "# not a comment",
            "-5% regression",
        ] {
            let line = render_entry(
                "2026-12-10T15:12:03+01:00",
                "NEW_TASK",
                &[Token::Word("9".into()), Token::Text(s.into())],
            );
            assert!(!line.contains('\n'));
            let LogLine::Entry(e) = parse_line(&line) else {
                panic!("{line}")
            };
            assert_eq!(e.args[1], Token::Text(s.into()));
        }
    }

    #[test]
    fn comments_blank_and_malformed() {
        assert_eq!(parse_line(HEADER), LogLine::Comment(HEADER.into()));
        assert_eq!(parse_line("   "), LogLine::Blank);
        assert!(matches!(
            parse_line("2026-12-10T15:12:03+01:00  NEW_TASK  9 \"x\"\r"),
            LogLine::Entry(_)
        ));
        for bad in [
            "not-a-time NEW_TASK 9 \"x\"",
            "2026-12-10T15:12:03+01:00",
            "2026-12-10T15:12:03+01:00 NEW_TASK 9 \"unterminated",
        ] {
            assert!(matches!(parse_line(bad), LogLine::Malformed(_)), "{bad}");
        }
    }

    #[test]
    fn parse_all_keeps_every_line() {
        let text = format!("{HEADER}\n\n2026-12-10T15:12:03+01:00 NEW_TASK 9 \"x\"\nbad\n");
        let lines = parse_all(&text);
        assert_eq!(lines.len(), 4);
        assert!(matches!(lines[2], LogLine::Entry(_)));
        assert!(matches!(lines[3], LogLine::Malformed(_)));
    }
}
