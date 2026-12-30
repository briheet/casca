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
/// Most entries in `methods` and in each list of `permissions`.
pub const MAX_ENTRIES: usize = 32;
/// The placeholder for the casca home at the start of a path.
pub const HOME_PLACEHOLDER: &str = "<home>";
/// The placeholder for the user's numeric id anywhere in a path
/// (`/private/tmp/tmux-<uid>`); the runtime expands it.
pub const UID_PLACEHOLDER: &str = "<uid>";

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
    /// The casca methods it may call on others: `terminal.commands`, or a
    /// whole interface as `terminal.*`. Empty: none. The model adapter's tool
    /// bridge offers exactly these (the core does not enforce them yet).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    /// For a model-backed agent: which backend and model drive it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
    /// What the started process may touch; the runtime turns it into a
    /// sandbox policy. Absent: nothing beyond what the runtime always gives
    /// (default-deny).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Permissions>,
}

/// A model-backed agent. Paths are absolute, `~/...` (the user's home) or
/// `<home>/...` (the casca home).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// The adapter backend: `claude-code` or `codex`.
    pub backend: Name,
    /// The backend's model name; absent: the backend's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent's profile (its instructions), a Markdown file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The knowledge index loaded into its context every turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<String>,
}

/// What a started process may use. Every list is default-deny: only what is
/// named is allowed. Paths as in [`Model`]; a directory covers what is in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// Paths it may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Paths it may read and write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    /// Hosts it may connect to, by name (`api.anthropic.com`), any port:
    /// nono 0.84 cannot limit the port, so `host:port` is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// Unix sockets it may connect to (the casca socket is always allowed);
    /// a directory means any socket directly in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sockets: Vec<String>,
    /// macOS keychain items (service names) it needs. Recorded, not
    /// enforced per item: with nono 0.84 any entry lets the process read
    /// the whole login keychain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keychain: Vec<String>,
    /// Executables it needs, by absolute path or by name on `PATH`: each is
    /// resolved at start, granted, and its directory put first on `PATH`.
    /// Not an allowlist: system programs and `/nix/store` stay runnable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec: Vec<String>,
    /// Run without a sandbox. Must say why; then every list must be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfined: Option<Unconfined>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unconfined {
    pub reason: String,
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
        let bounded = |list: &[String]| {
            list.len() <= MAX_ENTRIES
                && list.iter().all(|a| !a.is_empty() && line(a, MAX_ARG_BYTES))
        };
        if !bounded(&self.methods) || !self.methods.iter().all(|m| method_pattern(m)) {
            return Err(format!(
                "methods: at most {MAX_ENTRIES} of `<interface>.<method>` or `<interface>.*`"
            ));
        }
        if let Some(model) = &self.model {
            if self.kind == ManifestKind::Plugin || self.kind == ManifestKind::Runtime {
                return Err(format!("a {} has no model", self.kind.as_str()));
            }
            let paths = model.profile.iter().chain(&model.knowledge);
            if model
                .model
                .as_ref()
                .is_some_and(|m| m.is_empty() || !line(m, MAX_ROLE_BYTES))
            {
                return Err("model: model name empty, too long or with control characters".into());
            }
            if let Some(bad) = paths.into_iter().find(|p| !placed_path(p)) {
                return Err(format!(
                    "model: path {bad:?} is not absolute, `~/...` or `<home>/...`"
                ));
            }
        }
        if let Some(p) = &self.permissions {
            let lists = [
                &p.read,
                &p.write,
                &p.network,
                &p.sockets,
                &p.keychain,
                &p.exec,
            ];
            if !lists.iter().all(|l| bounded(l)) {
                return Err(format!(
                    "permissions: at most {MAX_ENTRIES} entries per list, each 1-{MAX_ARG_BYTES} bytes without control characters"
                ));
            }
            if let Some(bad) = p.network.iter().find(|host| host.contains(['/', ':', ' '])) {
                return Err(format!(
                    "permissions: network {bad:?} must be a host name (a port cannot be enforced)"
                ));
            }
            let paths = p.read.iter().chain(&p.write).chain(&p.sockets);
            if let Some(bad) = paths.into_iter().find(|path| !placed_path(path)) {
                return Err(format!(
                    "permissions: path {bad:?} is not absolute, `~/...` or `<home>/...`"
                ));
            }
            if let Some(u) = &p.unconfined {
                if u.reason.trim().is_empty() || !line(&u.reason, MAX_ROLE_BYTES) {
                    return Err("permissions: unconfined needs a one-line reason".into());
                }
                if lists.iter().any(|l| !l.is_empty()) {
                    return Err("permissions: unconfined cannot also list permissions".into());
                }
            }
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

/// `terminal.commands` or `terminal.*`: names as in [`Name`], one dot.
fn method_pattern(pattern: &str) -> bool {
    pattern.split_once('.').is_some_and(|(interface, method)| {
        Name::is_valid(interface)
            && !method.contains('.')
            && (method == "*" || Name::is_valid(method))
    })
}

/// Absolute, `~/...` or `<home>/...`, with no `..` part.
fn placed_path(path: &str) -> bool {
    let rooted = path.starts_with('/')
        || path.starts_with("~/")
        || path
            .strip_prefix(HOME_PLACEHOLDER)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    rooted && !path.split('/').any(|part| part == "..")
}

/// Expand a manifest path: `<home>` is `casca_home`, `~` is `user_home`.
/// The path must have passed `Manifest::validate`.
pub fn expand_path(
    path: &str,
    casca_home: &std::path::Path,
    user_home: &std::path::Path,
) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix(HOME_PLACEHOLDER) {
        casca_home.join(rest.trim_start_matches('/'))
    } else if let Some(rest) = path.strip_prefix("~/") {
        user_home.join(rest)
    } else {
        std::path::PathBuf::from(path)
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

    #[test]
    fn model_methods_and_permissions() {
        let ok = br#"{"name": "agent.tmux", "kind": "agent", "owns": ["tmux"],
            "methods": ["terminal.commands", "gui.*"],
            "model": {"backend": "codex", "model": "gpt-5", "profile": "<home>/agents/tmux/profile.md",
                      "knowledge": "~/k/index.md"},
            "permissions": {"read": ["/usr/share"], "write": ["<home>/agents/tmux"],
                            "network": ["api.openai.com"], "sockets": ["/private/tmp/tmux-<uid>"],
                            "keychain": ["Codex"], "exec": ["tmux"]}}"#;
        let m = Manifest::parse(ok).unwrap();
        assert_eq!(m.model.map(|x| x.backend.to_string()), Some("codex".into()));
        let unconfined = br#"{"name": "ghostty", "kind": "plugin",
            "permissions": {"unconfined": {"reason": "drives Ghostty through Apple Events"}}}"#;
        assert!(Manifest::parse(unconfined).is_ok());
        for bad in [
            &br#"{"name": "a", "kind": "agent", "methods": ["terminal"]}"#[..],
            br#"{"name": "a", "kind": "agent", "methods": ["a.b.c"]}"#,
            br#"{"name": "a", "kind": "plugin", "model": {"backend": "codex"}}"#,
            br#"{"name": "a", "kind": "agent", "model": {"backend": "codex", "profile": "rel.md"}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"read": ["<home>/../x"]}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"write": ["<homex"]}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"unconfined": {"reason": " "}}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"exec": ["sh"], "unconfined": {"reason": "x"}}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"net": ["x"]}}"#,
            br#"{"name": "a", "kind": "agent", "permissions": {"network": ["h.com:443"]}}"#,
        ] {
            assert!(Manifest::parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let home = std::path::Path::new("/c");
        let user = std::path::Path::new("/u");
        assert_eq!(
            expand_path("<home>/a", home, user),
            std::path::PathBuf::from("/c/a")
        );
        assert_eq!(
            expand_path("~/b", home, user),
            std::path::PathBuf::from("/u/b")
        );
        assert_eq!(
            expand_path("/d", home, user),
            std::path::PathBuf::from("/d")
        );
    }
}
