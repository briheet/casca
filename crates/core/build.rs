//! Records what the daemon is built from, for `core.started` and `status`:
//! the git revision of the source tree (if it is a git checkout with a
//! commit) and the rustc version. Runs `git` and `rustc` with argument
//! vectors (SEC-9).

use std::process::Command;

/// The trimmed stdout of a successful, non-empty run. A free function: a
/// build script has no types to own it.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

fn main() {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let version = output(&rustc, &["--version"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=CASCA_RUSTC={version}");
    let rev = output("git", &["rev-parse", "--short=12", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=CASCA_GIT_REV={rev}");
    // A new commit moves HEAD or the branch it names.
    for path in ["../../.git/HEAD", "../../.git/refs/heads"] {
        println!("cargo:rerun-if-changed={path}");
    }
}
