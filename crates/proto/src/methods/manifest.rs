//! `manifest.*`: the manifests the core has loaded from
//! `<home>/manifests/`, and reloading them. A reload applies to
//! participants that say `hello` after it.

use serde::{Deserialize, Serialize};

use super::Method;
use crate::manifest::Manifest;

#[derive(Debug)]
pub struct List;
#[derive(Debug)]
pub struct Reload;

impl Method for List {
    const NAME: &'static str = "manifest.list";
    type Params = ();
    type Output = ManifestsResult;
}

impl Method for Reload {
    const NAME: &'static str = "manifest.reload";
    type Params = ();
    type Output = ManifestsResult;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestsResult {
    pub manifests: Vec<Manifest>,
    /// One line per file that was not loaded, and why.
    pub rejected: Vec<String>,
}
