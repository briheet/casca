//! Which shells still run: one `ps` for all of them. A pid counts as alive
//! only if its command is still that shell (a reused pid is not).

use std::collections::HashSet;
use std::io;
use std::time::Duration;

use tokio::process::Command;

/// How long one `ps` may take.
pub const PS_TIMEOUT: Duration = Duration::from_secs(2);
/// Most bytes of `ps` output read.
pub const MAX_PS_BYTES: usize = 64 * 1024;

/// The `(pid, shell)` pairs of `shells` that are still running.
pub async fn alive(shells: &[(u32, String)]) -> io::Result<HashSet<u32>> {
    if shells.is_empty() {
        return Ok(HashSet::new());
    }
    let pids = shells
        .iter()
        .map(|(pid, _)| pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut ps = Command::new("ps");
    ps.args(["-o", "pid=,comm=", "-p", &pids])
        .kill_on_drop(true);
    let output = tokio::time::timeout(PS_TIMEOUT, ps.output())
        .await
        .map_err(|_elapsed| io::Error::new(io::ErrorKind::TimedOut, "ps did not answer"))??;
    // `ps` exits 1 when some pid is gone; what it printed is still right.
    let text = output.stdout.get(..MAX_PS_BYTES).unwrap_or(&output.stdout);
    let running = parse(&String::from_utf8_lossy(text));
    Ok(shells
        .iter()
        .filter(|(pid, shell)| running.iter().any(|(p, c)| p == pid && c == shell))
        .map(|(pid, _)| *pid)
        .collect())
}

/// `ps -o pid=,comm=` lines as `(pid, command name)`: the last path part,
/// without the leading `-` of a login shell.
fn parse(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|line| {
            let (pid, command) = line.trim().split_once(char::is_whitespace)?;
            let name = command.trim().rsplit('/').next()?.trim_start_matches('-');
            Some((pid.parse().ok()?, name.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps_output() {
        let text = "  123 /etc/profiles/per-user/me/bin/nu\n 45 -zsh\n 6 fish\nbad\n";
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
    async fn this_process_is_alive_under_its_own_name_only() {
        let me = std::process::id();
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .expect("exe name");
        let found = alive(&[(me, name)]).await.expect("ps");
        assert_eq!(found, HashSet::from([me]));
        let renamed = alive(&[(me, "nu".into())]).await.expect("ps");
        assert!(
            renamed.is_empty(),
            "a pid running another command is not that shell"
        );
        let gone = alive(&[(u32::MAX - 1, "nu".into())]).await.expect("ps");
        assert!(gone.is_empty());
    }
}
