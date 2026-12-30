//! The model backends, and the choice between them by the manifest's
//! `model.backend`. Each backend is one module implementing `Model`.

pub mod claude;
pub mod codex;
pub mod script;

pub use claude::Claude;
pub use codex::Codex;
pub use script::Script;

/// The backend names a manifest may give.
pub const CLAUDE_CODE: &str = "claude-code";
pub const CODEX: &str = "codex";
pub const SCRIPT: &str = "script";
