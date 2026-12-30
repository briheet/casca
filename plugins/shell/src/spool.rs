//! The spool: the directory `<home>/shell/` where hooks append report
//! lines, one file per shell (`<pid>.jsonl`). Its existence is the hooks'
//! sign that casca is running. Reading is blocking file I/O: call `read`
//! on a blocking thread.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// The spool's directory name inside the casca home.
pub const SPOOL_DIR: &str = "shell";
/// Most report files followed; more are left unread.
pub const MAX_FILES: usize = 256;
/// Most bytes read from one file per `read`; the rest comes next time.
pub const MAX_READ_BYTES: usize = 64 * 1024;
/// Longest line; a longer one is skipped whole.
pub const MAX_LINE_BYTES: usize = 16 * 1024;
/// A file read to its end once it is this long is removed (the hook
/// starts a new one); keeps the spool bounded.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Default)]
struct Followed {
    offset: u64,
    /// The start of a line whose end has not been written yet.
    partial: Vec<u8>,
    /// Inside a line over `MAX_LINE_BYTES`: drop bytes until its end.
    skipping: bool,
}

/// Lines read from one shell's file.
#[derive(Debug, PartialEq, Eq)]
pub struct Lines {
    pub pid: u32,
    pub lines: Vec<String>,
}

#[derive(Debug)]
pub struct Spool {
    dir: PathBuf,
    files: HashMap<u32, Followed>,
}

impl Spool {
    /// Create the directory (0700) if missing. Files already in it are read
    /// from their start: their shells may still be running.
    pub fn create(home: &Path) -> io::Result<Spool> {
        let dir = home.join(SPOOL_DIR);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        Ok(Spool {
            dir,
            files: HashMap::new(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// New complete lines from every file, at most `MAX_READ_BYTES` per file.
    pub fn read(&mut self) -> io::Result<Vec<Lines>> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let pid = name
                .to_str()
                .and_then(|n| n.strip_suffix(".jsonl"))
                .and_then(|n| n.parse::<u32>().ok());
            if let Some(pid) = pid
                && (self.files.contains_key(&pid) || self.files.len() < MAX_FILES)
            {
                found.push(pid);
            }
        }
        found.sort_unstable();
        let mut read = Vec::new();
        for pid in found {
            // A file that vanished or cannot be read now is tried again next time.
            if let Ok(lines) = self.read_file(pid)
                && !lines.is_empty()
            {
                read.push(Lines { pid, lines });
            }
        }
        Ok(read)
    }

    /// Stop following `pid` and remove its file: its shell exited.
    pub fn forget(&mut self, pid: u32) {
        self.files.remove(&pid);
        // Already gone is fine.
        let _ = std::fs::remove_file(self.path(pid));
    }

    /// Remove the directory: hooks stop writing.
    pub fn remove(&mut self) -> io::Result<()> {
        self.files.clear();
        std::fs::remove_dir_all(&self.dir)
    }

    fn path(&self, pid: u32) -> PathBuf {
        self.dir.join(format!("{pid}.jsonl"))
    }

    fn read_file(&mut self, pid: u32) -> io::Result<Vec<String>> {
        let path = self.path(pid);
        let mut file = File::open(&path)?;
        let length = file.metadata()?.len();
        let followed = self.files.entry(pid).or_default();
        if length < followed.offset {
            *followed = Followed::default();
        }
        file.seek(SeekFrom::Start(followed.offset))?;
        let mut chunk = Vec::with_capacity(MAX_READ_BYTES.min(64 * 1024));
        let cap = u64::try_from(MAX_READ_BYTES).unwrap_or(u64::MAX);
        file.take(cap).read_to_end(&mut chunk)?;
        followed.offset += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let lines = followed.split(&chunk);
        if followed.offset >= MAX_FILE_BYTES
            && followed.offset == length
            && followed.partial.is_empty()
        {
            // A line written between the read and the removal is lost; rare
            // (once per MAX_FILE_BYTES) and only history.
            std::fs::remove_file(&path)?;
            self.files.remove(&pid);
        }
        Ok(lines)
    }
}

impl Followed {
    fn split(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            let complete = piece.ends_with(b"\n");
            if !self.skipping {
                self.partial.extend_from_slice(piece);
                if self.partial.len() > MAX_LINE_BYTES + 1 {
                    self.partial.clear();
                    self.skipping = true;
                }
            }
            if complete {
                if !self.skipping {
                    let line = String::from_utf8_lossy(&self.partial);
                    lines.push(line.trim_end_matches(['\n', '\r']).to_owned());
                }
                self.partial.clear();
                self.skipping = false;
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn append(dir: &Path, name: &str, text: &str) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(name))
            .expect("open");
        file.write_all(text.as_bytes()).expect("write");
    }

    #[test]
    fn reads_complete_lines_once_and_waits_for_the_rest() {
        let home = tempfile::tempdir().expect("temp dir");
        let mut spool = Spool::create(home.path()).expect("spool");
        let dir = spool.dir().to_owned();
        append(&dir, "7.jsonl", "a\nb");
        append(&dir, "notes.txt", "ignored\n");
        let first = spool.read().expect("read");
        assert_eq!(
            first,
            [Lines {
                pid: 7,
                lines: vec!["a".into()]
            }]
        );
        append(&dir, "7.jsonl", "c\n");
        let second = spool.read().expect("read");
        assert_eq!(
            second,
            [Lines {
                pid: 7,
                lines: vec!["bc".into()]
            }]
        );
        assert!(spool.read().expect("read").is_empty());
        spool.forget(7);
        assert!(!dir.join("7.jsonl").exists());
        spool.remove().expect("remove");
        assert!(!dir.exists());
    }

    #[test]
    fn skips_an_overlong_line_and_bounds_each_read() {
        let home = tempfile::tempdir().expect("temp dir");
        let mut spool = Spool::create(home.path()).expect("spool");
        let dir = spool.dir().to_owned();
        let long = "x".repeat(MAX_LINE_BYTES + 10);
        append(&dir, "3.jsonl", &format!("{long}\nshort\n"));
        let lines: Vec<String> = spool
            .read()
            .expect("read")
            .into_iter()
            .flat_map(|l| l.lines)
            .collect();
        assert_eq!(lines, ["short"]);
        let many = "y\n".repeat(MAX_READ_BYTES);
        append(&dir, "4.jsonl", &many);
        let count = |spool: &mut Spool| -> usize {
            spool
                .read()
                .expect("read")
                .iter()
                .map(|l| l.lines.len())
                .sum()
        };
        assert_eq!(count(&mut spool), MAX_READ_BYTES / 2);
        assert_eq!(count(&mut spool), MAX_READ_BYTES / 2);
        assert_eq!(count(&mut spool), 0);
    }

    #[test]
    fn removes_a_long_file_once_read() {
        let home = tempfile::tempdir().expect("temp dir");
        let mut spool = Spool::create(home.path()).expect("spool");
        let dir = spool.dir().to_owned();
        let size = usize::try_from(MAX_FILE_BYTES).expect("fits");
        append(&dir, "9.jsonl", &"z\n".repeat(size / 2));
        let mut total = 0;
        for _ in 0..size / MAX_READ_BYTES + 1 {
            total += spool
                .read()
                .expect("read")
                .iter()
                .map(|l| l.lines.len())
                .sum::<usize>();
        }
        assert_eq!(total, size / 2);
        assert!(!dir.join("9.jsonl").exists());
        append(&dir, "9.jsonl", "again\n");
        assert_eq!(
            spool.read().expect("read"),
            [Lines {
                pid: 9,
                lines: vec!["again".into()]
            }]
        );
    }
}
