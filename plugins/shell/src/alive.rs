//! Which shells still run: one `pgrep -l -x <shell>` per shell name. A pid
//! counts as alive only if it still runs a program of that name (a reused
//! pid is not). `pgrep`, not `ps`: `/bin/ps` is setuid and cannot run in
//! the sandbox; `pgrep` can, and lists other processes.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::time::Duration;

use tokio::process::Command;

/// How long one `pgrep` may take.
pub const PGREP_TIMEOUT: Duration = Duration::from_secs(2);
/// Most bytes of `pgrep` output read.
pub const MAX_PGREP_BYTES: usize = 256 * 1024;

/// The pids of `shells` (`(pid, shell name)`) that are still running.
pub async fn alive(shells: &[(u32, String)]) -> io::Result<HashSet<u32>> {
    let names: BTreeSet<&str> = shells.iter().map(|(_, name)| name.as_str()).collect();
    let mut running = HashSet::new();
    for name in names {
        let mut pgrep = Command::new("pgrep");
        pgrep.args(["-l", "-x", name]).kill_on_drop(true);
        let output = tokio::time::timeout(PGREP_TIMEOUT, pgrep.output())
            .await
            .map_err(|_elapsed| {
                io::Error::new(io::ErrorKind::TimedOut, "pgrep did not answer")
            })??;
        // Exit 1: no process of that name; 2 and up: pgrep failed.
        if output.status.code().is_none_or(|code| code > 1) {
            return Err(io::Error::other(format!("pgrep failed: {}", output.status)));
        }
        let text = output
            .stdout
            .get(..MAX_PGREP_BYTES)
            .unwrap_or(&output.stdout);
        running.extend(
            parse(&String::from_utf8_lossy(text))
                .into_iter()
                .filter(|(_, found)| found == name),
        );
    }
    Ok(shells
        .iter()
        .filter(|(pid, shell)| running.iter().any(|(p, c)| p == pid && c == shell))
        .map(|(pid, _)| *pid)
        .collect())
}

/// `pgrep -l` lines as `(pid, process name)`.
fn parse(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|line| {
            let (pid, name) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, name.trim().to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pgrep_output() {
        let text = "123 nu\n 45 zsh\nbad\n6 fish\n";
        assert_eq!(
            parse(text),
            [
                (123, "nu".into()),
                (45, "zsh".into()),
                (6, "fish".to_string())
            ]
        );
    }

    #[tokio::test]
    async fn a_running_process_is_alive_under_its_own_name_only() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .expect("spawn sleep");
        let pid = child.id().expect("pid");
        // Right after the fork the child may not have become `sleep` yet.
        let found = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let found = alive(&[(pid, "sleep".into())]).await.expect("pgrep");
                if !found.is_empty() {
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("sleep is seen running");
        assert_eq!(found, HashSet::from([pid]));
        let renamed = alive(&[(pid, "nu".into())]).await.expect("pgrep");
        assert!(
            renamed.is_empty(),
            "a pid running another program is not that shell"
        );
        child.kill().await.expect("kill");
        let _ = child.wait().await;
        let gone = alive(&[(pid, "sleep".into())]).await.expect("pgrep");
        assert!(gone.is_empty());
    }
}
