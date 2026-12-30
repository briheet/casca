//! What counts as a problem: the kinds, and the record an event carries to
//! report one. The code that sees a failure builds the record; the store
//! keeps one entry per distinct problem. Must not know how problems are
//! stored or read.

use std::fmt;

/// Every kind of problem the core reports (docs/debugging.md lists them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProblemKind {
    /// A routed call was answered with an error, by its provider or the core.
    CallFailed,
    /// A provider did not answer a routed call in time.
    CallTimeout,
    /// A routed call was answered after its caller had disconnected.
    CallOrphaned,
    /// A routed call was still open when the previous run ended uncleanly.
    CallAbandoned,
    /// A peer sent a line that is not a JSON-RPC message.
    MalformedLine,
    /// A subscriber has not read its stream for `STUCK_AFTER`.
    SubscriberStuck,
    /// A client was disconnected for not reading or for an oversize line.
    ClientDropped,
    /// A connection was refused before it was served.
    PeerRefused,
    /// A `hello` claimed a capability that is already held.
    CapabilityRejected,
    /// A provider disconnected while calls to it were pending.
    ProviderLost,
    /// A subscriber fell behind the live stream and is read from the store.
    SubscriberLag,
    /// The event log could not write a batch.
    StorageError,
    /// The previous run ended without `core.stopped`.
    UncleanShutdown,
    /// The previous run panicked; its crash file was found.
    Panic,
    /// The daemon logged an error through `tracing`.
    LogError,
    /// An `outward` call was denied, or not approved before its deadline.
    CallDenied,
    /// A task ended `failed` or `cannot_reach`, or its agent went away.
    TaskFailed,
    /// A task ran past its deadline or its tokens.
    TaskOverBudget,
    /// A quarter of a task's budget passed without an outlook.
    OutlookMissing,
    /// A manifest file was not loaded.
    ManifestRejected,
    /// A `hello` was refused by the manifest its name matches.
    ParticipantRejected,
    /// The runtime reported an agent process that failed to start, exited
    /// unasked, or was stopped at a limit (`runtime.failed`).
    AgentFailed,
    /// A plugin said what it depends on cannot be reached
    /// (`<plugin>.unavailable`).
    PluginUnavailable,
    /// The sandbox refused a started participant something its manifest
    /// does not grant (`runtime.denied`).
    SandboxDenied,
}

impl ProblemKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ProblemKind::CallFailed => "call.failed",
            ProblemKind::CallTimeout => "call.timeout",
            ProblemKind::CallOrphaned => "call.orphaned",
            ProblemKind::CallAbandoned => "call.abandoned",
            ProblemKind::MalformedLine => "peer.malformed",
            ProblemKind::SubscriberStuck => "subscriber.stuck",
            ProblemKind::ClientDropped => "client.dropped",
            ProblemKind::PeerRefused => "peer.refused",
            ProblemKind::CapabilityRejected => "capability.rejected",
            ProblemKind::ProviderLost => "provider.lost",
            ProblemKind::SubscriberLag => "subscriber.lag",
            ProblemKind::StorageError => "storage.error",
            ProblemKind::UncleanShutdown => "shutdown.unclean",
            ProblemKind::Panic => "panic",
            ProblemKind::LogError => "log.error",
            ProblemKind::CallDenied => "call.denied",
            ProblemKind::TaskFailed => "task.failed",
            ProblemKind::TaskOverBudget => "task.out_of_budget",
            ProblemKind::OutlookMissing => "task.outlook_missing",
            ProblemKind::ManifestRejected => "manifest.rejected",
            ProblemKind::ParticipantRejected => "participant.rejected",
            ProblemKind::AgentFailed => "agent.failed",
            ProblemKind::PluginUnavailable => "plugin.unavailable",
            ProblemKind::SandboxDenied => "sandbox.denied",
        }
    }
}

impl fmt::Display for ProblemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A problem reported by the event that carries it. Occurrences with the same
/// kind and subject are one entry: its count goes up and its summary and
/// pointers move to the newest occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) kind: ProblemKind,
    /// What repeats of this problem have in common, for example
    /// `window.list -32003`.
    pub(crate) subject: String,
    /// One line: what was attempted, for whom, and what went wrong.
    pub(crate) summary: String,
}

impl Problem {
    /// Boxed, because an event without a problem is the common case and
    /// should not carry its size through the storage queue.
    pub(crate) fn new(kind: ProblemKind, subject: impl Into<String>, summary: String) -> Box<Self> {
        Box::new(Problem {
            kind,
            subject: subject.into(),
            summary,
        })
    }

    /// The entry this occurrence counts toward.
    pub(crate) fn key(&self) -> String {
        format!("{} {}", self.kind, self.subject)
    }
}
