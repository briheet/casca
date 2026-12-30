//! One line of the report channel: what a shell hook writes before a
//! command, after it, and when the shell starts. Shell-agnostic: a hook for
//! another shell writes the same lines (plugins/shell/README.md).

use serde::Deserialize;

/// The only line format version.
pub const VERSION: u32 = 1;
/// Longest command kept; longer ones are cut at a character boundary.
pub const MAX_COMMAND_BYTES: usize = 4096;
/// Longest directory or tty kept; a longer one makes the line invalid.
pub const MAX_PATH_BYTES: usize = 4096;
/// Longest shell name (`nu`, `zsh`, `bash`, `fish`).
pub const MAX_SHELL_BYTES: usize = 16;

/// Which shell process a report is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub shell: String,
    pub pid: u32,
    /// The shell's terminal (`/dev/ttys003`), empty if it has none.
    pub tty: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The shell started (or casca started while it ran).
    Session { directory: String },
    /// A command is about to run.
    Start { command: String, directory: String },
    /// The command before this prompt finished.
    End { exit_code: i32, duration_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub who: Identity,
    pub event: Event,
    /// When the hook wrote it (Unix milliseconds).
    pub at_ms: u64,
}

/// Why a line was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

/// The line as written; checked into a `Report` by `Report::parse`.
#[derive(Deserialize)]
struct Line {
    v: u32,
    event: String,
    shell: String,
    pid: u32,
    #[serde(default)]
    tty: String,
    command: Option<String>,
    directory: Option<String>,
    exit: Option<i64>,
    duration_ms: Option<u64>,
    at_ms: u64,
}

impl Report {
    pub fn parse(line: &str) -> Result<Report, Invalid> {
        let line: Line = serde_json::from_str(line).map_err(|_bad| Invalid("not a report"))?;
        if line.v != VERSION {
            return Err(Invalid("unknown version"));
        }
        let shell_ok = !line.shell.is_empty()
            && line.shell.len() <= MAX_SHELL_BYTES
            && line
                .shell
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !shell_ok {
            return Err(Invalid("bad shell name"));
        }
        if line.pid == 0 {
            return Err(Invalid("pid 0"));
        }
        let tty_ok = line.tty.is_empty() || (line.tty.starts_with("/dev/") && plain(&line.tty));
        if !tty_ok {
            return Err(Invalid("bad tty"));
        }
        let directory = || {
            line.directory
                .clone()
                .filter(|d| plain(d))
                .ok_or(Invalid("bad directory"))
        };
        let event = match line.event.as_str() {
            "session" => Event::Session {
                directory: directory()?,
            },
            "start" => Event::Start {
                command: cut(line.command.clone().ok_or(Invalid("no command"))?),
                directory: directory()?,
            },
            "end" => Event::End {
                exit_code: line
                    .exit
                    .map(|e| i32::try_from(e).unwrap_or(if e < 0 { i32::MIN } else { i32::MAX }))
                    .ok_or(Invalid("no exit"))?,
                duration_ms: line.duration_ms.unwrap_or(0),
            },
            _ => return Err(Invalid("unknown event")),
        };
        Ok(Report {
            who: Identity {
                shell: line.shell,
                pid: line.pid,
                tty: line.tty,
            },
            event,
            at_ms: line.at_ms,
        })
    }
}

/// A path or tty that fits and has no control characters.
fn plain(text: &str) -> bool {
    text.len() <= MAX_PATH_BYTES && !text.chars().any(char::is_control)
}

/// `command` cut to `MAX_COMMAND_BYTES` at a character boundary.
fn cut(mut command: String) -> String {
    if command.len() > MAX_COMMAND_BYTES {
        let end = (0..=MAX_COMMAND_BYTES)
            .rev()
            .find(|&i| command.is_char_boundary(i))
            .unwrap_or(0);
        command.truncate(end);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = r#"{"v":1,"event":"start","shell":"nu","pid":42,"tty":"/dev/ttys003","command":"ls -la","directory":"/tmp","at_ms":7}"#;

    #[test]
    fn parses_the_three_events() {
        let start = Report::parse(START).expect("start");
        assert_eq!(start.who.pid, 42);
        assert_eq!(start.who.tty, "/dev/ttys003");
        assert_eq!(
            start.event,
            Event::Start {
                command: "ls -la".into(),
                directory: "/tmp".into()
            }
        );
        let end = Report::parse(
            r#"{"v":1,"event":"end","shell":"nu","pid":42,"tty":"","exit":1,"duration_ms":1206,"at_ms":9,"extra":true}"#,
        )
        .expect("end");
        assert_eq!(
            end.event,
            Event::End {
                exit_code: 1,
                duration_ms: 1206
            }
        );
        let session = Report::parse(
            r#"{"v":1,"event":"session","shell":"zsh","pid":5,"directory":"/","at_ms":1}"#,
        )
        .expect("session");
        assert_eq!(
            session.event,
            Event::Session {
                directory: "/".into()
            }
        );
    }

    #[test]
    fn refuses_bad_lines() {
        for bad in [
            "",
            "not json",
            &START.replace(r#""v":1"#, r#""v":2"#),
            &START.replace(r#""nu""#, r#""N U""#),
            &START.replace(r#""pid":42"#, r#""pid":0"#),
            &START.replace("/dev/ttys003", "ttys003"),
            &START.replace(r#""/tmp""#, r#""/t\u0007mp""#),
            &START.replace(r#""start""#, r#""restart""#),
            &START.replace(r#","command":"ls -la""#, ""),
        ] {
            assert!(Report::parse(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn caps_the_command_and_the_exit_code() {
        let long = format!("{}é", "x".repeat(MAX_COMMAND_BYTES - 1));
        let line = START.replace("ls -la", &long);
        let Event::Start { command, .. } = Report::parse(&line).expect("long").event else {
            unreachable!("a start line")
        };
        assert_eq!(command.len(), MAX_COMMAND_BYTES - 1);
        let end = r#"{"v":1,"event":"end","shell":"nu","pid":1,"exit":-99999999999,"at_ms":1}"#;
        assert_eq!(
            Report::parse(end).expect("end").event,
            Event::End {
                exit_code: i32::MIN,
                duration_ms: 0
            }
        );
    }
}
