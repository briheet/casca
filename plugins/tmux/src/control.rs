//! The tmux control-mode wire (`tmux -C`): lines from tmux become replies
//! (`%begin` .. `%end`/`%error` blocks), notifications (`%window-add @3`) or
//! the end (`%exit`); arguments going to tmux are quoted here. Plain data,
//! no I/O. Must not know what any command or notification means.

use std::fmt::Write as _;

/// Lines kept of one reply; the rest are dropped and the reply is marked.
pub(crate) const MAX_REPLY_LINES: usize = 10_000;
/// Bytes kept of one reply.
pub(crate) const MAX_REPLY_BYTES: usize = 4 << 20;

/// What a line, or the block it ends, means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// A command's output. `ours`: sent by this client (tmux also writes
    /// blocks for commands it runs itself, such as the attach).
    Reply(Reply),
    /// `%name args`, outside a block.
    Notice { name: String, args: String },
    /// `%exit [reason]`: tmux closes the control client.
    Exit(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reply {
    pub(crate) ours: bool,
    pub(crate) ok: bool,
    pub(crate) lines: Vec<String>,
    pub(crate) truncated: bool,
}

/// Reassembles blocks from lines.
#[derive(Debug, Default)]
pub(crate) struct Parser {
    block: Option<(Reply, usize)>,
}

impl Parser {
    /// One line from tmux, without its newline.
    pub(crate) fn feed(&mut self, line: &str) -> Option<Event> {
        if let Some((reply, bytes)) = &mut self.block {
            // tmux ends a block with the same time and number it began with.
            let end = line.starts_with("%end ") || line.starts_with("%error ");
            if end {
                let (mut reply, _) = self.block.take()?;
                reply.ok = line.starts_with("%end ");
                return Some(Event::Reply(reply));
            }
            if reply.lines.len() < MAX_REPLY_LINES && *bytes + line.len() <= MAX_REPLY_BYTES {
                *bytes += line.len();
                reply.lines.push(line.to_owned());
            } else {
                reply.truncated = true;
            }
            return None;
        }
        let (name, args) = line
            .strip_prefix('%')?
            .split_once(' ')
            .unwrap_or((line.get(1..).unwrap_or_default(), ""));
        match name {
            "begin" => {
                // `%begin <time> <number> <flags>`; flags bit 1: from this client.
                let ours = args
                    .rsplit(' ')
                    .next()
                    .and_then(|f| f.parse::<u32>().ok())
                    .is_some_and(|f| f & 1 == 1);
                let reply = Reply {
                    ours,
                    ok: false,
                    lines: Vec::new(),
                    truncated: false,
                };
                self.block = Some((reply, 0));
                None
            }
            "exit" => Some(Event::Exit(args.to_owned())),
            _ => Some(Event::Notice {
                name: name.to_owned(),
                args: args.to_owned(),
            }),
        }
    }
}

/// One argument as tmux's command parser reads it back unchanged: in
/// double quotes, with `\`, `"`, `$`, `#`, `~` and control characters escaped.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Quoted<'a>(pub(crate) &'a str);

impl std::fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_char('"')?;
        for c in self.0.chars() {
            match c {
                '\\' | '"' | '$' | '#' | '~' => write!(f, "\\{c}")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                c if c.is_control() => write!(f, "\\u{:04x}", u32::from(c))?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(parser: &mut Parser, lines: &[&str]) -> Vec<Event> {
        lines.iter().filter_map(|l| parser.feed(l)).collect()
    }

    #[test]
    fn blocks_notifications_and_exit_are_told_apart() {
        let mut p = Parser::default();
        let events = feed(
            &mut p,
            &[
                "%begin 1798638742 317 0",
                "%end 1798638742 317 0",
                "%session-changed $0 a",
                "%begin 1798638742 319 1",
                "$0 a",
                "%window-add @9",
                "%end 1798638742 319 1",
                "%begin 1798638742 320 1",
                "no such pane",
                "%error 1798638742 320 1",
                "%sessions-changed",
                "%exit server exited",
            ],
        );
        let reply = |ours, ok, lines: &[&str]| {
            Event::Reply(Reply {
                ours,
                ok,
                lines: lines.iter().map(|l| (*l).to_owned()).collect(),
                truncated: false,
            })
        };
        let notice = |name: &str, args: &str| Event::Notice {
            name: name.into(),
            args: args.into(),
        };
        assert_eq!(
            events,
            [
                reply(false, true, &[]),
                notice("session-changed", "$0 a"),
                // A notification-like line inside a block is output.
                reply(true, true, &["$0 a", "%window-add @9"]),
                reply(true, false, &["no such pane"]),
                notice("sessions-changed", ""),
                Event::Exit("server exited".into()),
            ]
        );
        assert_eq!(p.feed("stray output"), None);
    }

    #[test]
    fn replies_are_capped() {
        let mut p = Parser::default();
        p.feed("%begin 1 1 1");
        for _ in 0..MAX_REPLY_LINES + 5 {
            p.feed("x");
        }
        let Some(Event::Reply(reply)) = p.feed("%end 1 1 1") else {
            panic!("no reply");
        };
        assert_eq!(
            (reply.lines.len(), reply.truncated),
            (MAX_REPLY_LINES, true)
        );
    }

    #[test]
    fn arguments_are_quoted() {
        assert_eq!(
            Quoted("it's \"q\" $HOME \\ #{x} ~\nend\u{1b}").to_string(),
            r#""it's \"q\" \$HOME \\ \#{x} \~\nend\u001b""#
        );
    }
}
