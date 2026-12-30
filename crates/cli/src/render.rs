//! Turning protocol data into text: each rendering is `Display` on a small
//! type that borrows the data. No I/O, no connection. Must not know which
//! command prints what.

use std::fmt::{self, Display, Formatter, Write};

use casca_proto::methods::status::StatusResult;
use casca_proto::text::Escaped;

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

#[cfg(test)]
mod tests {
    use super::*;
    use casca_proto::{Capability, ClientInfo, ClientKind};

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
