//! Turning protocol data into text: each rendering is `Display` on a small
//! type that borrows the data. No I/O, no connection. Must not know which
//! command prints what.

use std::fmt::{self, Display, Formatter, Write};

use casca_proto::methods::status::StatusResult;
use casca_proto::methods::task::{Evidence, TaskInfo};
use casca_proto::text::Escaped;

/// Most characters of one peer-supplied text a followed task shows.
const SHORT_CHARS: usize = 200;

/// The status as a header line, then one line per connected client.
pub(crate) struct StatusReport<'a>(pub(crate) &'a StatusResult);

impl Display for StatusReport<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let status = self.0;
        let uptime = status.uptime_ms as f64 / 1000.0;
        let clients = status.clients.len();
        write!(
            f,
            "protocol {}  up {uptime:.1}s  events {}  clients {clients}",
            status.protocol_version, status.event_count
        )?;
        if let Some(build) = &status.build {
            write!(f, "\n  {}", Escaped(&build.to_string()))?;
        }
        for c in &status.clients {
            write!(
                f,
                "\n  #{} {} {} {} [",
                c.id,
                Escaped(&c.name),
                Escaped(c.kind.as_str()),
                Escaped(&c.version)
            )?;
            for (i, capability) in c.capabilities.iter().enumerate() {
                let comma = if i == 0 { "" } else { "," };
                write!(f, "{comma}{}", Escaped(&capability.name))?;
            }
            f.write_char(']')?;
        }
        Ok(())
    }
}

/// Peer-supplied text, escaped and cut to [`SHORT_CHARS`].
struct Short<'a>(&'a str);

impl Display for Short<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0.char_indices().nth(SHORT_CHARS) {
            Some((cut, _)) => write!(f, "{}…", Escaped(self.0.get(..cut).unwrap_or_default())),
            None => write!(f, "{}", Escaped(self.0)),
        }
    }
}

/// What changed in a followed task since it was `seen`, a line per change:
/// progress, a new question with how to answer it, or the end with its
/// usage. Empty if nothing changed.
pub(crate) struct TaskSteps<'a> {
    pub(crate) seen: Option<&'a TaskInfo>,
    pub(crate) now: &'a TaskInfo,
}

impl Display for TaskSteps<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let (seen, now) = (self.seen, self.now);
        let moved = seen
            .is_none_or(|s| (s.state, &s.last, s.outlook) != (now.state, &now.last, now.outlook));
        if moved {
            write!(f, "{}", now.state)?;
            if !now.last.is_empty() {
                write!(f, ": {}", Short(&now.last))?;
            }
            if let Some(outlook) = now.outlook.filter(|_| now.state.is_open()) {
                write!(f, " ({})", outlook.as_str())?;
            }
        }
        let asked = seen.and_then(|s| s.question.as_ref()).map(|q| q.id);
        if let Some(q) = now.question.as_ref().filter(|q| Some(q.id) != asked) {
            write!(f, "\nquestion {}: {}", q.id, Short(&q.text))?;
            if !q.options.is_empty() {
                let options: Vec<String> = q.options.iter().map(|o| Short(o).to_string()).collect();
                write!(f, " [{}]", options.join(" | "))?;
            }
            write!(f, "\n  answer with: casca answer {} <words>", now.node)?;
        }
        if !now.state.is_open() {
            let u = &now.usage;
            let known =
                |unknown: bool, value: String| if unknown { "?".to_string() } else { value };
            let k = u.unknown;
            write!(
                f,
                "\n  usage {} tok ({} in, {} out, {} cached), ${}, {}s",
                known(k.tokens, u.tokens().to_string()),
                known(k.tokens, u.tokens_in.to_string()),
                known(k.tokens, u.tokens_out.to_string()),
                known(k.cached, u.cached.to_string()),
                known(k.cost, format!("{:.4}", u.cost_usd)),
                now.age_ms.div_ceil(1000)
            )?;
        }
        Ok(())
    }
}

/// `  evidence: event 12, node demo/t1, file /x (note)`.
pub(crate) struct EvidenceLine<'a>(pub(crate) &'a [Evidence]);

impl Display for EvidenceLine<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("  evidence:")?;
        for (i, e) in self
            .0
            .iter()
            .take(casca_proto::methods::task::MAX_EVIDENCE)
            .enumerate()
        {
            f.write_str(if i == 0 { " " } else { ", " })?;
            let mut space = "";
            if let Some(event) = e.event {
                write!(f, "event {event}")?;
                space = " ";
            }
            if let Some(node) = &e.node {
                write!(f, "{space}node {node}")?;
                space = " ";
            }
            if let Some(file) = &e.file {
                write!(f, "{space}file {}", Short(file))?;
            }
            if let Some(note) = &e.note {
                write!(f, " ({})", Short(note))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::methods::task::{Budget, Outlook, Question, State, Usage};
    use casca_proto::{Capability, ClientInfo, ClientKind};

    fn task(state: State, last: &str, question: Option<Question>) -> TaskInfo {
        TaskInfo {
            node: "task/3".parse().unwrap(),
            state,
            agent: "agent.example".into(),
            asked_by: "casca#2".into(),
            on_behalf_of: "casca#2".into(),
            about: None,
            text: "question".into(),
            trace_id: "abc".into(),
            age_ms: 1500,
            budget: Budget::default(),
            usage: Usage {
                tokens_in: 100,
                tokens_out: 20,
                ..Usage::default()
            },
            outlook: Some(Outlook::OnTrack),
            question,
            last: last.into(),
        }
    }

    #[test]
    fn a_followed_task_shows_each_change_once_and_how_to_answer() {
        let q = Question {
            id: 1,
            text: "which\none?".into(),
            options: vec!["a".into(), "b".into()],
        };
        let working = task(State::Working, "", None);
        let asking = task(State::NeedsAnswer, "", Some(q));
        let done = task(State::Done, "answered: a", None);
        let steps = |seen, now| TaskSteps { seen, now }.to_string();
        assert_eq!(steps(None, &working), "working (on_track)");
        assert_eq!(steps(Some(&working), &working), "");
        assert_eq!(
            steps(Some(&working), &asking),
            "needs_answer (on_track)\nquestion 1: which\\u{a}one? [a | b]\n  answer with: casca answer task/3 <words>"
        );
        assert_eq!(
            steps(Some(&asking), &done),
            "done: answered: a\n  usage 120 tok (100 in, 20 out, 0 cached), $0.0000, 2s"
        );
    }

    #[test]
    fn task_text_is_escaped_and_cut() {
        let long = format!("\u{1b}]52;{}", "x".repeat(500));
        let text = TaskSteps {
            seen: None,
            now: &task(State::Failed, &long, None),
        }
        .to_string();
        let first = text.lines().next().unwrap();
        assert!(!first.chars().any(char::is_control), "{first}");
        assert!(first.chars().count() < 250, "{first}");
        let evidence = [Evidence {
            event: Some(4),
            node: None,
            file: Some("/x".into()),
            note: Some("n".into()),
        }];
        assert_eq!(
            EvidenceLine(&evidence).to_string(),
            "  evidence: event 4 file /x (n)"
        );
    }

    #[test]
    fn status_never_prints_control_characters() {
        let hostile = "x\u{1b}]52;c;AAAA\u{7}".to_string();
        let client = ClientInfo {
            id: 1,
            name: "n".into(),
            kind: ClientKind::Other(hostile.clone()),
            version: hostile,
            capabilities: vec![],
        };
        let status = StatusResult {
            protocol_version: 1,
            uptime_ms: 0,
            event_count: 0,
            clients: vec![client],
            build: None,
        };
        let text = StatusReport(&status).to_string();
        assert!(
            !text.replace('\n', "").chars().any(char::is_control),
            "{text}"
        );
    }

    #[test]
    fn status_lists_clients_with_capabilities() {
        let capabilities = vec![Capability {
            name: "window".into(),
            methods: vec![],
            events: vec![],
        }];
        let wm = ClientInfo {
            id: 2,
            name: "wm".into(),
            kind: ClientKind::Adapter,
            version: "0.1".into(),
            capabilities,
        };
        let status = StatusResult {
            protocol_version: 1,
            uptime_ms: 1500,
            event_count: 4,
            clients: vec![wm],
            build: None,
        };
        assert_eq!(
            StatusReport(&status).to_string(),
            "protocol 1  up 1.5s  events 4  clients 1
  #2 wm adapter 0.1 [window]"
        );
    }
}
