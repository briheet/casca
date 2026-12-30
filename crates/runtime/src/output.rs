//! An agent's output: stdout and stderr share one pipe, copied into
//! `<home>/runtime/logs/<agent>.log` (0600) up to a byte cap. The previous
//! run's log is kept as `<agent>.log.1`. Past the cap the pipe is still
//! drained, so the agent never blocks on a full pipe. Must not know about
//! processes or the protocol.

use std::io::{PipeWriter, Result};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use tokio::fs::{DirBuilder, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe::Receiver;
use tokio::task::JoinHandle;

/// The directory of the logs, under the casca home.
pub const LOG_DIR: &str = "runtime/logs";

/// The pipe ends an agent writes to, and the task that copies the other end.
#[derive(Debug)]
pub(crate) struct Capture {
    pub(crate) stdout: PipeWriter,
    pub(crate) stderr: PipeWriter,
    pub(crate) copier: JoinHandle<()>,
}

#[derive(Debug)]
pub(crate) struct AgentLog;

impl AgentLog {
    pub(crate) fn path(home: &Path, agent: &str) -> PathBuf {
        home.join(LOG_DIR).join(format!("{agent}.log"))
    }

    /// Open a fresh log for `agent` and start copying into it, at most
    /// `max_bytes`.
    pub(crate) async fn capture(home: &Path, agent: &str, max_bytes: u64) -> Result<Capture> {
        let path = Self::path(home, agent);
        if let Some(dir) = path.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .await?;
        }
        match tokio::fs::rename(&path, path.with_extension("log.1")).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .await?;
        let (reader, stdout) = std::io::pipe()?;
        let stderr = stdout.try_clone()?;
        let reader = Receiver::from_owned_fd(OwnedFd::from(reader))?;
        let copier = tokio::spawn(Self::copy(reader, file, max_bytes));
        Ok(Capture {
            stdout,
            stderr,
            copier,
        })
    }

    /// Until every writer has closed the pipe. A write error ends the
    /// copying into the file, not the draining.
    async fn copy(mut reader: Receiver, mut file: File, max_bytes: u64) {
        let mut buf = vec![0; 16 * 1024];
        let mut written = 0u64;
        let mut writing = true;
        while let Ok(n @ 1..) = reader.read(&mut buf).await {
            if !writing {
                continue;
            }
            let room = usize::try_from(max_bytes.saturating_sub(written)).unwrap_or(usize::MAX);
            let chunk = buf.get(..n.min(room)).unwrap_or_default();
            writing = file.write_all(chunk).await.is_ok();
            written = written.saturating_add(chunk.len() as u64);
            if writing && n > room {
                let note = format!(
                    "\n[casca-runtime: log cap of {max_bytes} bytes reached; later output dropped]\n"
                );
                // Best effort: the cap holds whether or not the note is written.
                let _ = file.write_all(note.as_bytes()).await;
                writing = false;
            }
        }
        // Nothing is left to report a failed flush to.
        let _ = file.flush().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn output_is_capped_and_private_and_the_last_run_is_kept() {
        let home = tempfile::tempdir().unwrap();
        for run in [&b"first run\n"[..], &[b'x'; 5000][..]] {
            let mut capture = AgentLog::capture(home.path(), "a", 1000).await.unwrap();
            capture.stdout.write_all(run).unwrap();
            capture.stderr.write_all(b"err").unwrap();
            drop((capture.stdout, capture.stderr));
            capture.copier.await.unwrap();
        }
        let path = AgentLog::path(home.path(), "a");
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(log.starts_with(&"x".repeat(1000)), "{log}");
        assert!(log.contains("log cap of 1000 bytes reached"));
        assert!(log.len() < 1200);
        let previous = std::fs::read_to_string(path.with_extension("log.1")).unwrap();
        assert_eq!(previous, "first run\nerr");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
