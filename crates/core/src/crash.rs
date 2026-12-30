//! The crash file: a panic hook writes the panic's message, location and
//! backtrace to `<home>/crash.txt` before the process aborts, and the next
//! start reads it, reports it and moves it aside as `crash-<unix ms>.txt`.
//! Must not know about the event log or the wire.

use std::backtrace::Backtrace;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// Name of the crash file in the daemon's home.
pub const CRASH_FILE: &str = "crash.txt";
/// Most bytes of a crash file that are read back. The file is written by
/// the daemon itself, but a deep backtrace must not become a huge event.
const MAX_CRASH_BYTES: u64 = 64 * 1024;
/// Most archived `crash-<unix ms>.txt` files kept; older ones are deleted.
const MAX_ARCHIVED_CRASHES: usize = 5;

/// A crash report found at start.
#[derive(Debug)]
pub struct Crash {
    /// The first line: where it panicked and with what message.
    pub(crate) headline: String,
    pub(crate) text: String,
    /// Where the file was moved to.
    pub(crate) archived: PathBuf,
}

impl Crash {
    /// Make every later panic in this process write the crash file in
    /// `home`, then run the hook that was installed before (which prints it).
    pub fn install_hook(home: &Path) {
        let file = home.join(CRASH_FILE);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Best effort: the process is about to abort, and there is no one
            // left to tell if the file cannot be written.
            let _ = Self::write(&file, info);
            previous(info);
        }));
    }

    fn write(file: &Path, info: &PanicHookInfo<'_>) -> std::io::Result<()> {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(not a string)".into());
        let location = info
            .location()
            .map_or_else(|| "unknown location".into(), ToString::to_string);
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();
        let mut out = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(file)?;
        writeln!(out, "panic at {location} on thread {thread}: {message}")?;
        writeln!(out, "backtrace:\n{}", Backtrace::force_capture())?;
        out.sync_all()
    }

    /// Delete all but the newest [`MAX_ARCHIVED_CRASHES`] archived files.
    fn prune(home: &Path) -> Result<()> {
        let mut archived: Vec<(u128, PathBuf)> = std::fs::read_dir(home)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name();
                let ms = name
                    .to_str()?
                    .strip_prefix("crash-")?
                    .strip_suffix(".txt")?
                    .parse()
                    .ok()?;
                Some((ms, entry.path()))
            })
            .collect();
        archived.sort_unstable_by_key(|(ms, _)| std::cmp::Reverse(*ms));
        for (_, old) in archived.iter().skip(MAX_ARCHIVED_CRASHES) {
            std::fs::remove_file(old).with_context(|| format!("removing {}", old.display()))?;
        }
        Ok(())
    }

    /// The crash file in `home`, if there is one: read (at most
    /// [`MAX_CRASH_BYTES`]) and moved aside so that it is reported once.
    pub(crate) fn take(home: &Path) -> Result<Option<Crash>> {
        let file = home.join(CRASH_FILE);
        let mut bytes = Vec::new();
        match std::fs::File::open(&file) {
            Ok(f) => f
                .take(MAX_CRASH_BYTES)
                .read_to_end(&mut bytes)
                .with_context(|| format!("reading {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("opening {}", file.display())),
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let archived = home.join(format!("crash-{ms}.txt"));
        std::fs::rename(&file, &archived)
            .with_context(|| format!("moving {} to {}", file.display(), archived.display()))?;
        Self::prune(home)?;
        let headline = text
            .lines()
            .next()
            .unwrap_or("panic (empty crash file)")
            .to_owned();
        Ok(Some(Crash {
            headline,
            text,
            archived,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_archived_crash_files_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for ms in 1..=7 {
            std::fs::write(dir.path().join(format!("crash-{ms}.txt")), "old").unwrap();
        }
        std::fs::write(dir.path().join(CRASH_FILE), "panic at x: y\n").unwrap();
        let crash = Crash::take(dir.path()).unwrap().unwrap();
        assert_eq!(crash.headline, "panic at x: y");
        let mut kept: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept.len(), MAX_ARCHIVED_CRASHES);
        assert!(
            kept.contains(
                &crash
                    .archived
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert!(
            !kept.contains(&"crash-1.txt".to_string())
                && !kept.contains(&"crash-3.txt".to_string())
        );
    }
}
