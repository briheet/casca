//! The sandbox launcher: runs a participant inside nono (the pinned binary
//! from the flake) under a policy generated from its manifest, written to
//! `<home>/runtime/sandbox/<name>/policy.json` (0600) before the start.
//! nono keeps its own state, configuration and temporary files beside it,
//! never in the user's home or shared temporary directories. Must not know
//! about process groups, limits or the protocol.

mod policy;
mod profile;
mod report;

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::launch::{Launch, Launcher, Prepared, Start};
use policy::{Place, Policy};
pub use policy::{STATE_DIR, UID_PLACEHOLDER};
pub use report::MAX_DENIALS;
use report::NonoReport;

/// Each participant's sandbox files, under the casca home.
pub const SANDBOX_DIR: &str = "runtime/sandbox";
/// The policy file in a participant's sandbox directory.
pub const POLICY_FILE: &str = "policy.json";
/// The participant's own manifest, copied into its state directory: it may
/// not read `<home>/manifests`.
pub const OWN_MANIFEST: &str = "manifest.json";
/// nono's own standard error in it.
const STDERR_FILE: &str = "nono.err";
/// The nono release whose profile format and reports this is written for.
pub const NONO_VERSION: &str = "0.84.";
/// Settings that keep nono from looking for updates, offering to save
/// profiles, migrating or enrolling: nothing of nono's changes outside the
/// casca home.
const NONO_QUIET: &[&str] = &[
    "NONO_NO_UPDATE_CHECK",
    "NONO_NO_SAVE_PROMPT",
    "NONO_NO_PACK_UPDATE_HINTS",
    "NONO_NO_MIGRATE",
    "NONO_NO_ENROLL",
];
/// Runs the participant's program with its standard error joined to its
/// standard output, so that nono's own standard error carries only nono's
/// report. `exec` keeps the program the process nono started.
const JOIN_STDERR: &str = "exec \"$0\" \"$@\" 2>&1";

#[derive(Debug, Clone)]
pub struct Nono {
    program: PathBuf,
    version: String,
    user_home: PathBuf,
    search: Vec<PathBuf>,
}

impl Nono {
    /// The nono at `program` (absolute), checked to be release
    /// [`NONO_VERSION`]; `user_home` is `~` in manifests, `search` the
    /// `PATH` executables are found on.
    pub async fn new(
        program: PathBuf,
        user_home: PathBuf,
        search: Vec<PathBuf>,
    ) -> Result<Nono, String> {
        if !program.is_absolute() {
            return Err(format!("{} is not an absolute path", program.display()));
        }
        let output = tokio::process::Command::new(&program)
            .arg("--version")
            .env_clear()
            .output()
            .await
            .map_err(|e| format!("running {} --version: {e}", program.display()))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let version = text
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if !version.starts_with(NONO_VERSION) {
            return Err(format!(
                "{} is nono {version:?}; casca's policies are written for {NONO_VERSION}x",
                program.display()
            ));
        }
        Ok(Nono {
            program,
            version,
            user_home,
            search,
        })
    }

    fn dir(home: &Path, name: &str) -> PathBuf {
        home.join(SANDBOX_DIR).join(name)
    }

    /// Write `text` to `path`, readable by the user alone.
    fn write_private(path: &Path, text: &str) -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        // `mode` applies only to a new file.
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .and_then(|()| file.write_all(text.as_bytes()))
            .map_err(|e| format!("writing {}: {e}", path.display()))
    }
}

impl Launch for Nono {
    fn prepare(&self, start: &Start) -> Result<Prepared, String> {
        let place = Place {
            home: &start.home,
            socket: &start.socket,
            user_home: &self.user_home,
            search: &self.search,
        };
        let policy = Policy::build(
            &start.name,
            &start.run.command,
            start.manifest.permissions.as_ref(),
            &place,
        )?;
        let own = serde_json::to_string_pretty(&start.manifest).map_err(|e| e.to_string())?;
        Self::write_private(&policy.state.join(OWN_MANIFEST), &own)?;
        let dir = Self::dir(&start.home, start.name.as_str());
        let nono_dir = dir.join("nono");
        // A fresh state per run: the audit record read afterwards is this run's.
        match std::fs::remove_dir_all(nono_dir.join("state")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("clearing {}: {e}", nono_dir.display()));
            }
            _ => {}
        }
        for sub in ["config", "state", "cache", "tmp"] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(nono_dir.join(sub))
                .map_err(|e| format!("creating {}: {e}", nono_dir.display()))?;
        }
        let policy_file = dir.join(POLICY_FILE);
        let profile = policy.profile(&format!("{}.json", start.name));
        let text = serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?;
        Self::write_private(&policy_file, &text)?;
        let mut command = Command::new(&self.program);
        command
            .args(["run", "--silent", "--diagnostics-json", "--profile"])
            .arg(&policy_file)
            .args(["--", "/bin/sh", "-c", JOIN_STDERR])
            .arg(&start.run.command)
            .args(&start.run.args);
        let path = std::env::join_paths(&policy.path).map_err(|e| format!("its PATH: {e}"))?;
        let mut env: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), path),
            ("HOME".into(), self.user_home.clone().into()),
            ("TMPDIR".into(), nono_dir.join("tmp").into()),
            ("XDG_CONFIG_HOME".into(), nono_dir.join("config").into()),
            ("XDG_STATE_HOME".into(), nono_dir.join("state").into()),
            ("XDG_CACHE_HOME".into(), nono_dir.join("cache").into()),
        ];
        env.extend(NONO_QUIET.iter().map(|k| ((*k).into(), "1".into())));
        let stderr = dir.join(STDERR_FILE);
        let findings = NonoReport {
            stderr: stderr.clone(),
            audit: nono_dir.join("state").join("nono").join("audit"),
        };
        Ok(Prepared {
            command,
            env,
            cwd: policy.state.clone(),
            launcher: Launcher::Nono,
            policy: Some(policy_file.clone()),
            stderr: Some(stderr),
            findings: Some(Box::new(findings)),
            note: format!(
                "sandboxed by nono {}; policy {}",
                self.version,
                policy_file.display()
            ),
        })
    }
}
