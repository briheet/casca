//! The seam between the plugin and a tmux server: run one command, get its
//! output lines. The real implementation is [`crate::server::Server`] (a
//! control-mode client that reconnects); tests use a fake that records the
//! commands and answers from a script. Must not know about casca.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use casca_proto::{RpcError, codes};

pub(crate) type Reply<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<String>, TmuxError>> + Send + 'a>>;

pub(crate) trait Tmux: Send + Sync + fmt::Debug {
    /// Run one command line (arguments already quoted).
    fn run<'a>(&'a self, line: &'a str) -> Reply<'a>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TmuxError {
    /// No server, or tmux cannot be run: why.
    Unavailable(String),
    /// The connection ended while the command was in flight.
    Closed,
    Timeout,
    /// tmux answered with an error, or the command was not sent: why.
    Refused(String),
}

impl fmt::Display for TmuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TmuxError::Unavailable(why) => write!(f, "tmux is not available: {why}"),
            TmuxError::Closed => f.write_str("the tmux server went away"),
            TmuxError::Timeout => write!(
                f,
                "tmux did not answer within {}s",
                crate::connection::COMMAND_TIMEOUT.as_secs()
            ),
            TmuxError::Refused(why) => write!(f, "tmux: {why}"),
        }
    }
}

impl From<TmuxError> for RpcError {
    fn from(e: TmuxError) -> RpcError {
        let code = match e {
            TmuxError::Refused(_) => codes::INVALID_PARAMS,
            TmuxError::Timeout => codes::CALL_TIMEOUT,
            TmuxError::Unavailable(_) | TmuxError::Closed => codes::PROVIDER_GONE,
        };
        RpcError::new(code, e.to_string())
    }
}
