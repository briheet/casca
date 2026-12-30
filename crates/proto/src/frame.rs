//! Framing: cutting a byte stream into lines under a length cap, and handing
//! each line to the message decoder. Does no I/O: the caller reads bytes into
//! the buffer. Must not know about any method or about sockets.
//!
//! Hot path: the protocol codec (framing and JSON)

use crate::message::{Message, RpcError};

/// Longest accepted line, excluding the newline. One message is one line, so
/// this caps the size of any request, response or event payload. 1 MiB is far
/// above any message the protocol defines and bounds per-connection memory.
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// Free space kept ahead of each read, so that one read can take a whole
/// burst of small messages.
const READ_CHUNK: usize = 8 * 1024;

/// A peer sent more than [`MAX_LINE_BYTES`] without a newline. The stream
/// cannot be resynchronised; the caller closes the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineTooLong;

impl std::fmt::Display for LineTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line longer than {MAX_LINE_BYTES} bytes")
    }
}

impl std::error::Error for LineTooLong {}

/// Reassembles lines from reads of arbitrary size, reusing one buffer.
#[derive(Debug, Default)]
pub struct LineBuffer {
    buf: Vec<u8>,
    /// Start of the first line not yet returned.
    start: usize,
    /// Bytes before this offset contain no unreturned newline.
    scanned: usize,
}

impl LineBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The buffer to append newly read bytes to (append only). Call after
    /// [`next_line`](Self::next_line) has returned `None`.
    pub fn spare(&mut self) -> &mut Vec<u8> {
        if self.start > 0 {
            self.buf.drain(..self.start.min(self.buf.len()));
            self.scanned = self.scanned.saturating_sub(self.start);
            self.start = 0;
        }
        self.buf.reserve(READ_CHUNK);
        &mut self.buf
    }

    /// The next complete line, without its newline; `None` when more bytes
    /// are needed.
    pub fn next_line(&mut self) -> Result<Option<&[u8]>, LineTooLong> {
        let unscanned = self.buf.get(self.scanned..).unwrap_or_default();
        let Some(offset) = unscanned.iter().position(|&b| b == b'\n') else {
            self.scanned = self.buf.len();
            let partial = self.buf.len().saturating_sub(self.start);
            return if partial > MAX_LINE_BYTES {
                Err(LineTooLong)
            } else {
                Ok(None)
            };
        };
        let (line_start, end) = (self.start, self.scanned.saturating_add(offset));
        self.start = end.saturating_add(1);
        self.scanned = self.start;
        if end.saturating_sub(line_start) > MAX_LINE_BYTES {
            return Err(LineTooLong);
        }
        Ok(Some(self.buf.get(line_start..end).unwrap_or_default()))
    }

    /// The next message: the next non-blank line, parsed. The inner error is
    /// a malformed line, ready to be sent back; the connection can continue.
    pub fn next_message(&mut self) -> Result<Option<Result<Message, RpcError>>, LineTooLong> {
        loop {
            let Some(line) = self.next_line()?.map(<[u8]>::trim_ascii) else {
                return Ok(None);
            };
            if !line.is_empty() {
                return Ok(Some(Message::parse(line)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8], chunk: usize) -> Result<Vec<Vec<u8>>, LineTooLong> {
        let mut buffer = LineBuffer::new();
        let mut out = Vec::new();
        for piece in input.chunks(chunk) {
            buffer.spare().extend_from_slice(piece);
            while let Some(line) = buffer.next_line()? {
                out.push(line.to_vec());
            }
        }
        Ok(out)
    }

    #[test]
    fn lines_are_the_same_for_every_way_of_splitting_the_stream() {
        let input = b"first\n\nsecond line\nthird\npartial";
        let expected: Vec<Vec<u8>> = ["first", "", "second line", "third"]
            .iter()
            .map(|l| l.as_bytes().to_vec())
            .collect();
        for chunk in 1..=input.len() {
            assert_eq!(lines(input, chunk).unwrap(), expected, "chunk size {chunk}");
        }
    }

    #[test]
    fn a_line_at_the_cap_passes_and_one_byte_more_fails() {
        let mut at_cap = vec![b'x'; MAX_LINE_BYTES];
        at_cap.push(b'\n');
        assert_eq!(lines(&at_cap, 4096).unwrap().len(), 1);
        at_cap.insert(0, b'x');
        assert_eq!(lines(&at_cap, 4096), Err(LineTooLong));
    }

    #[test]
    fn an_endless_line_fails_without_buffering_it_all() {
        let mut buffer = LineBuffer::new();
        let mut fed = 0;
        let error = loop {
            buffer.spare().extend_from_slice(&[b'x'; 4096]);
            fed += 4096;
            if let Err(e) = buffer.next_line() {
                break e;
            }
            assert!(fed <= MAX_LINE_BYTES + 4096, "no error after {fed} bytes");
        };
        assert_eq!(error, LineTooLong);
        assert!(buffer.buf.capacity() <= 2 * MAX_LINE_BYTES + 2 * READ_CHUNK);
    }

    #[test]
    fn messages_skip_blank_lines_and_report_malformed_ones() {
        let mut buffer = LineBuffer::new();
        buffer
            .spare()
            .extend_from_slice(b"\n  \r\n{\"method\":\"a\"}\r\nnope\n");
        assert!(matches!(
            buffer.next_message(),
            Ok(Some(Ok(Message::Notification { .. })))
        ));
        assert!(matches!(buffer.next_message(), Ok(Some(Err(_)))));
        assert!(matches!(buffer.next_message(), Ok(None)));
    }
}
