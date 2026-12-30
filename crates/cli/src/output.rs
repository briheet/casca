//! The CLI's standard output: writing lines, and recognising that the reader
//! of a pipe went away. Must not know what is printed.

use std::fmt::Display;
use std::io::{self, ErrorKind, Write};

pub(crate) struct Output(io::Stdout);

impl Output {
    pub(crate) fn stdout() -> Output {
        Output(io::stdout())
    }

    /// Print one line. A write error (for example a closed pipe in
    /// `casca tail | head`) is returned, so that `main` decides the exit code.
    pub(crate) fn line(&mut self, line: impl Display) -> io::Result<()> {
        writeln!(self.0, "{line}")
    }

    /// Whether `error` only says that our reader closed the pipe, which is
    /// not a failure of the command.
    pub(crate) fn reader_gone(error: &anyhow::Error) -> bool {
        error
            .downcast_ref()
            .is_some_and(|e: &io::Error| e.kind() == ErrorKind::BrokenPipe)
    }
}
