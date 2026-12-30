//! Which launcher a participant gets: the sandbox by default; the plain
//! executable only when its manifest is marked `unconfined` and the person
//! started the runtime allowing that. A manifest marked unconfined under a
//! runtime that does not allow it is refused, never sandboxed instead (it
//! says it cannot work confined). Must not know how either launcher works.

use std::os::unix::fs::DirBuilderExt;

use crate::launch::{Direct, Launch, Prepared, Start};
use crate::sandbox::STATE_DIR;

#[derive(Debug)]
pub struct Choice {
    sandbox: Box<dyn Launch>,
    allow_unconfined: bool,
}

impl Choice {
    /// `allow_unconfined`: the person's `--allow-unconfined`.
    pub fn new(sandbox: Box<dyn Launch>, allow_unconfined: bool) -> Choice {
        Choice {
            sandbox,
            allow_unconfined,
        }
    }
}

impl Launch for Choice {
    fn prepare(&self, start: &Start) -> Result<Prepared, String> {
        let unconfined = start
            .manifest
            .permissions
            .as_ref()
            .and_then(|p| p.unconfined.as_ref());
        match (unconfined, self.allow_unconfined) {
            (None, _) => self.sandbox.prepare(start),
            (Some(mark), true) => {
                // Its own directory, as when confined, but nothing keeps it there.
                let state = start.home.join(STATE_DIR).join(start.name.as_str());
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&state)
                    .map_err(|e| format!("creating {}: {e}", state.display()))?;
                Ok(Direct::prepared(
                    &start.run,
                    state,
                    format!(
                        "unconfined: its manifest says {:?} and the runtime allows unconfined participants",
                        mark.reason
                    ),
                ))
            }
            (Some(mark), false) => Err(format!(
                "its manifest marks it unconfined ({:?}) and the runtime was not started with --allow-unconfined",
                mark.reason
            )),
        }
    }
}
