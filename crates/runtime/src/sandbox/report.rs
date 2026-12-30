//! What nono 0.84 reports about one run, read after it ended: the
//! filesystem and network refusals in the JSON it prints on its standard
//! error (`--diagnostics-json`), and the hosts its proxy refused, from its
//! audit record. Measured limits: the JSON sometimes misses refusals made
//! by a child of the participant's process, and sometimes includes one
//! made by an earlier sandboxed run of a program with the same name; the
//! proxy's record covers every process that used the proxy. Must not know
//! about manifests or the event log.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::launch::{Denial, Findings};

/// Most bytes read of nono's standard error and of each audit file; past
/// it the rest is not read.
const MAX_REPORT_BYTES: u64 = 1 << 20;
/// Most refusals reported per run; the rest are counted in one more.
pub const MAX_DENIALS: usize = 32;
/// Most audit sessions read per run (one is expected).
const MAX_SESSIONS: usize = 8;
/// Refusals every confined process gets and that say nothing about it:
/// dyld registering with DTrace, and reading the `/etc`, `/var` and
/// `/tmp` symlinks themselves (their targets are granted or denied apart).
const EXPECTED: &[(&str, &str)] = &[
    ("write", "/dev/dtracehelper"),
    ("read", "/etc"),
    ("read", "/var"),
    ("read", "/tmp"),
];

#[derive(Debug)]
pub(crate) struct NonoReport {
    /// nono's standard error.
    pub(crate) stderr: PathBuf,
    /// nono's audit directory (`<XDG_STATE_HOME>/nono/audit`).
    pub(crate) audit: PathBuf,
}

impl Findings for NonoReport {
    fn denials(&self) -> Vec<Denial> {
        let mut found = BTreeSet::new();
        if let Some(text) = read_capped(&self.stderr) {
            Self::from_diagnostics(&text, &mut found);
        }
        for session in sessions(&self.audit) {
            if let Some(text) = read_capped(&session) {
                Self::from_audit(&text, &mut found);
            }
        }
        found.retain(|d| !EXPECTED.contains(&(d.access.as_str(), d.target.as_str())));
        let total = found.len();
        let mut denials: Vec<Denial> = found.into_iter().take(MAX_DENIALS).collect();
        if total > MAX_DENIALS {
            denials.push(Denial {
                access: "more".into(),
                target: format!("{} further refusals, not listed", total - MAX_DENIALS),
            });
        }
        denials
    }
}

impl NonoReport {
    /// The last JSON object nono printed: it starts at a line that is `{`.
    fn from_diagnostics(text: &str, found: &mut BTreeSet<Denial>) {
        let Some(start) = text
            .rfind("\n{\n")
            .map(|i| i + 1)
            .or(text.starts_with("{\n").then_some(0))
        else {
            return;
        };
        let Some(json) = text.get(start..) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(json.trim_end()) else {
            return;
        };
        let session = field(&value, "session");
        for denial in field(session, "denials").as_array().into_iter().flatten() {
            if let (Some(path), Some(access)) = (
                field(denial, "path").as_str(),
                field(denial, "access").as_str(),
            ) {
                found.insert(Denial {
                    access: access.to_ascii_lowercase(),
                    target: path.into(),
                });
            }
        }
        for violation in field(session, "violations")
            .as_array()
            .into_iter()
            .flatten()
        {
            let (Some(operation), Some(target)) = (
                field(violation, "operation").as_str(),
                field(violation, "target").as_str(),
            ) else {
                continue;
            };
            // File refusals are also in `denials`; the rest only here.
            if !operation.starts_with("file-") {
                found.insert(Denial {
                    access: operation.into(),
                    target: target.into(),
                });
            }
        }
    }

    /// The proxy's refusals in an audit `session.json`.
    fn from_audit(text: &str, found: &mut BTreeSet<Denial>) {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        for event in field(&value, "network_events")
            .as_array()
            .into_iter()
            .flatten()
        {
            if field(event, "decision").as_str() != Some("deny") {
                continue;
            }
            let Some(host) = field(event, "target").as_str() else {
                continue;
            };
            let target = match field(event, "port").as_u64() {
                Some(port) => format!("{host}:{port}"),
                None => host.into(),
            };
            found.insert(Denial {
                access: "connect".into(),
                target,
            });
        }
    }
}

/// `value[key]`, or null: nono's JSON is read, not trusted to have a shape.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

/// The `session.json` of each audit session, at most [`MAX_SESSIONS`].
fn sessions(audit: &Path) -> Vec<PathBuf> {
    let Ok(dirs) = std::fs::read_dir(audit) else {
        return Vec::new();
    };
    dirs.filter_map(Result::ok)
        .map(|d| d.path().join("session.json"))
        .filter(|p| p.is_file())
        .take(MAX_SESSIONS)
        .collect()
}

/// A file's text up to the cap; `None` if it cannot be read.
fn read_capped(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
