//! Text for terminals and agents: escaping, sizes, UTC times, and the one
//! line an event is shown as. Every text result of the daemon and every line
//! the CLI prints go through here, so a field can never start a line of its
//! own (SEC-8). Must not know which command prints what.

use std::fmt::{self, Display, Formatter, Write};

use jiff::Timestamp;

use crate::event::Event;

/// Text with control characters (newline and ESC included) shown as
/// `\u{..}` escapes: peer-supplied text cannot rewrite a terminal or forge
/// a line.
#[derive(Debug)]
pub struct Escaped<'a>(pub &'a str);

impl Display for Escaped<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            if c.is_control() {
                write!(f, "{}", c.escape_unicode())?;
            } else {
                f.write_char(c)?;
            }
        }
        Ok(())
    }
}

/// A byte count in decimal units: `17B`, `1.2kB`, `3.4MB`.
#[derive(Debug)]
pub struct HumanSize(pub u64);

impl Display for HumanSize {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            bytes @ 0..=999 => write!(f, "{bytes}B"),
            bytes @ 1_000..=999_999 => write!(f, "{:.1}kB", bytes as f64 / 1e3),
            bytes => write!(f, "{:.1}MB", bytes as f64 / 1e6),
        }
    }
}

/// A Unix time in ms, in UTC (the one time zone of all Casca output), as
/// `strftime` `format`.
#[derive(Debug)]
pub struct Utc(pub i64, pub &'static str);

impl Display for Utc {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match Timestamp::from_millisecond(self.0) {
            Ok(t) => write!(f, "{}", t.strftime(self.1)),
            Err(_out_of_range) => f.write_str("????"),
        }
    }
}

/// One event as `id HH:MM:SS.mmm trace6 actor kind summary [+size]`, time in
/// UTC, every field escaped.
#[derive(Debug)]
pub struct EventLine<'a>(pub &'a Event);

impl Display for EventLine<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let e = self.0;
        let trace: String = e.trace_id.chars().take(6).collect();
        write!(
            f,
            "{:>6} {} {trace:<6} {} {} {}",
            e.id,
            Utc(e.ts_ms, "%H:%M:%S%.3f"),
            Escaped(&e.actor),
            Escaped(&e.kind),
            Escaped(&e.summary)
        )?;
        match e.payload_size {
            Some(size) => write!(f, " +{}", HumanSize(size)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> Event {
        Event {
            id: 7,
            ts_ms: 1_798_675_200_000 + 3_723_004,
            trace_id: "abcdef012345".into(),
            parent_id: None,
            actor: "wm#2".into(),
            kind: "window.focused".into(),
            summary: "Terminal".into(),
            payload_hash: None,
            payload_size: None,
        }
    }

    #[test]
    fn an_event_is_one_line_in_utc_with_its_size() {
        let mut e = event();
        assert_eq!(
            EventLine(&e).to_string(),
            "     7 01:02:03.004 abcdef wm#2 window.focused Terminal"
        );
        e.payload_size = Some(1234);
        assert!(EventLine(&e).to_string().ends_with("Terminal +1.2kB"));
        assert_eq!(
            Utc(0, "%Y-%m-%d %H:%M:%S").to_string(),
            "1970-01-01 00:00:00"
        );
        assert_eq!(HumanSize(3_400_000).to_string(), "3.4MB");
    }

    #[test]
    fn control_characters_in_fields_never_reach_the_output() {
        let hostile = "x\u{1b}]52;c;AAAA\u{7}\nfake line".to_string();
        let mut e = event();
        e.actor = hostile.clone();
        e.kind = hostile.clone();
        e.summary = hostile;
        let line = EventLine(&e).to_string();
        assert!(!line.chars().any(char::is_control), "{line}");
        assert_eq!(Escaped("a\nb").to_string(), "a\\u{a}b");
    }
}
