//! An agent's standing as the adapter needs it: its manifest (found in the
//! casca home by name), its profile and knowledge index, its card, and the
//! directory it keeps its state in. Must not know how a model is run.

use std::path::{Path, PathBuf};

use casca_plugin::Name;
use casca_plugin::proto::manifest::{MANIFEST_DIR, Manifest, expand_path};
use casca_plugin::proto::methods::agent::CardResult;

/// Largest profile and largest index read.
pub const MAX_PROFILE_BYTES: u64 = 32 * 1024;
pub const MAX_INDEX_BYTES: u64 = 32 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub name: Name,
    pub manifest: Manifest,
    pub profile: String,
    pub index: String,
    /// The directory of the index; the model may read its files.
    pub knowledge: Option<PathBuf>,
    pub card: CardResult,
    /// `<home>/state/<name>`: the directory the runtime creates and grants.
    pub state: PathBuf,
}

fn read_capped(path: &Path, max: u64) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if size > max {
        return Err(format!("{} is over {max} bytes", path.display()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

impl Config {
    /// Find the manifest of `name` and read what it names: the copy the
    /// runtime writes to `<home>/state/<name>/manifest.json` (a confined
    /// agent cannot read `<home>/manifests/`), else `<home>/manifests/`.
    /// `user_home` expands `~/` paths.
    pub fn load(home: &Path, user_home: &Path, name: &Name) -> Result<Config, String> {
        let state = home.join(STATE_DIR).join(name.as_str());
        let own = state.join(OWN_MANIFEST);
        let manifest = match std::fs::read(&own) {
            Ok(bytes) => Manifest::parse(&bytes)
                .map_err(|e| format!("{}: {e}", own.display()))
                .and_then(|m| {
                    (m.name == *name)
                        .then_some(m)
                        .ok_or_else(|| format!("{} is not the manifest of {name}", own.display()))
                })?,
            Err(_absent) => Self::find(home, name)?,
        };
        let model = manifest
            .model
            .as_ref()
            .ok_or_else(|| format!("manifest {name} has no `model`"))?;
        let expand = |p: &String| expand_path(p, home, user_home);
        let profile_path = model.profile.as_ref().map(expand);
        let index_path = model.knowledge.as_ref().map(expand);
        let profile = match &profile_path {
            Some(p) => read_capped(p, MAX_PROFILE_BYTES)?,
            None => String::new(),
        };
        let index = match &index_path {
            Some(p) => read_capped(p, MAX_INDEX_BYTES)?,
            None => String::new(),
        };
        // An optional `card.json` beside the profile gives example asks.
        let asks = profile_path
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(|d| read_capped(&d.join("card.json"), MAX_PROFILE_BYTES).ok())
            .and_then(|text| serde_json::from_str::<CardResult>(&text).ok())
            .map(|c| c.asks)
            .unwrap_or_default();
        Ok(Config {
            name: name.clone(),
            card: CardResult {
                role: manifest.role.clone(),
                asks,
            },
            knowledge: index_path.and_then(|p| p.parent().map(Path::to_path_buf)),
            profile,
            index,
            state,
            manifest,
        })
    }

    fn find(home: &Path, name: &Name) -> Result<Manifest, String> {
        let dir = home.join(MANIFEST_DIR);
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| std::fs::read(&p).ok())
            .filter_map(|bytes| Manifest::parse(&bytes).ok())
            .find(|m| m.name == *name)
            .ok_or_else(|| format!("no valid manifest named {name} in {}", dir.display()))
    }
}

/// Where the runtime keeps each participant's own directory, and the copy
/// of its manifest in it (`casca_runtime::{STATE_DIR, OWN_MANIFEST}`).
pub const STATE_DIR: &str = "state";
pub const OWN_MANIFEST: &str = "manifest.json";
