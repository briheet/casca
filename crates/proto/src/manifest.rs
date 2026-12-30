//! A participant's manifest: the file, written by the person, that says what
//! a participant is and what it owns. The core reads every manifest in
//! `<home>/manifests/` at start and on `manifest.reload`; a participant whose
//! `hello` name matches one gets its standing. Ownership comes only from
//! here, never from what a participant says about itself. Must not know
//! where manifests are stored or how they are matched (docs/agents.md).

use serde::{Deserialize, Serialize};

use crate::identity::ClientKind;
use crate::name::Name;

/// Environment variables the runtime sets for an agent it starts: the
/// socket path, and the manifest name the agent must say `hello` with.
pub const SOCKET_ENV: &str = "CASCA_SOCKET";
pub const AGENT_ENV: &str = "CASCA_AGENT";

/// The directory under the casca home that holds `*.json` manifests.
pub const MANIFEST_DIR: &str = "manifests";
/// Most manifests the core loads; the rest are reported and ignored.
pub const MAX_MANIFESTS: usize = 64;
/// Largest manifest file.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// Most plugin ids one manifest may own, and most it may be granted.
pub const MAX_OWNS: usize = 16;
/// Longest `role`.
pub const MAX_ROLE_BYTES: usize = 200;
/// Longest command or argument, and most arguments, of `run`.
pub const MAX_ARG_BYTES: usize = 4096;
pub const MAX_ARGS: usize = 32;

/// What a manifest makes a participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestKind {
    /// Answers asks about what it owns; sees what it owns plus its grants.
    Agent,
    /// The person's agent: sees everything, may set budgets and approve.
    Operator,
    Plugin,
    /// Starts and stops agents (`runtime@1`).
    Runtime,
}

impl ManifestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ManifestKind::Agent => "agent",
            ManifestKind::Operator => "operator",
            ManifestKind::Plugin => "plugin",
            ManifestKind::Runtime => "runtime",
        }
    }

    /// The `hello` kind a participant with this manifest must say.
    pub fn client_kind(self) -> ClientKind {
        match self {
            ManifestKind::Agent | ManifestKind::Operator => ClientKind::Agent,
            ManifestKind::Plugin => ClientKind::Plugin,
            ManifestKind::Runtime => ClientKind::Runtime,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The participant id; `hello` must use this name.
    pub name: Name,
    pub kind: ManifestKind,
    /// One line: what it does.
    #[serde(default)]
    pub role: String,
    /// Plugin ids this agent speaks for: asks `about` their nodes come to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<Name>,
    /// Further participant ids whose nodes and events this agent may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<Name>,
    /// How the runtime starts it; absent for participants that start themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
}

/// An executable and its arguments. The runtime adds the socket path as
/// the environment variable `CASCA_SOCKET`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// What the agent process may use over its life before the runtime
    /// stops it.
    #[serde(default)]
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

impl Manifest {
    /// Parse and check one manifest file.
    pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(format!("over the {MAX_MANIFEST_BYTES}-byte cap"));
        }
        let manifest: Manifest = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), String> {
        let line = |s: &str, max: usize| s.len() <= max && !s.chars().any(char::is_control);
        if !line(&self.role, MAX_ROLE_BYTES) {
            return Err(format!(
                "role over {MAX_ROLE_BYTES} bytes or with control characters"
            ));
        }
        if self.owns.len() > MAX_OWNS || self.grants.len() > MAX_OWNS {
            return Err(format!("more than {MAX_OWNS} owned or granted ids"));
        }
        if !self.owns.is_empty() && self.kind != ManifestKind::Agent {
            return Err(format!("a {} cannot own plugins", self.kind.as_str()));
        }
        if self
            .owns
            .iter()
            .any(|o| *o == self.name || o.as_str() == "task")
        {
            return Err("an agent cannot own itself or `task`".into());
        }
        if let Some(run) = &self.run {
            let bad = |a: &String| a.is_empty() || !line(a, MAX_ARG_BYTES);
            if bad(&run.command) || run.args.len() > MAX_ARGS || run.args.iter().any(bad) {
                return Err(format!(
                    "run: command and arguments must be 1-{MAX_ARG_BYTES} bytes without control characters, at most {MAX_ARGS} arguments"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_are_parsed_strictly() {
        let ok = br#"{"name": "agent.tmux", "kind": "agent", "role": "knows tmux",
            "owns": ["tmux"], "run": {"command": "/bin/x", "limits": {"tokens": 5}}}"#;
        let m = Manifest::parse(ok).unwrap();
        assert_eq!((m.owns.len(), m.kind.client_kind()), (1, ClientKind::Agent));
        for bad in [
            &br#"{"name": "a", "kind": "agent", "own": ["tmux"]}"#[..],
            br#"{"name": "a", "kind": "plugin", "owns": ["tmux"]}"#,
            br#"{"name": "a", "kind": "agent", "owns": ["a"]}"#,
            br#"{"name": "a", "kind": "agent", "role": "two\nlines"}"#,
            br#"{"name": "a", "kind": "agent", "run": {"command": ""}}"#,
            br#"{"name": "a b", "kind": "agent"}"#,
        ] {
            assert!(
                Manifest::parse(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
