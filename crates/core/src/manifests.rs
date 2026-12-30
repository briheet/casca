//! Loading the manifests in `<home>/manifests/`: every `*.json` file, in
//! name order, within the caps, each checked by `Manifest::parse`. Two
//! manifests with the same name, or that own the same plugin, are a
//! conflict: the later file is rejected. Must not know what a manifest
//! grants (the registry decides that at `hello`).

use std::path::Path;
use std::sync::Arc;

use casca_proto::manifest::{MAX_MANIFEST_BYTES, MAX_MANIFESTS};
use casca_proto::{Manifest, Name};

/// The manifests loaded, and one line per file that was not.
#[derive(Debug, Default, Clone)]
pub(crate) struct Manifests {
    pub(crate) loaded: Vec<Arc<Manifest>>,
    pub(crate) rejected: Vec<String>,
}

impl Manifests {
    /// Read `dir`. A missing directory is no manifests, not an error.
    pub(crate) fn load(dir: &Path) -> Manifests {
        let mut manifests = Manifests::default();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return manifests,
            Err(e) => {
                manifests
                    .rejected
                    .push(format!("{}: cannot read: {e}", dir.display()));
                return manifests;
            }
        };
        let mut files: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for path in files {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            if manifests.loaded.len() == MAX_MANIFESTS {
                manifests
                    .rejected
                    .push(format!("{name}: more than {MAX_MANIFESTS} manifests"));
                continue;
            }
            match Self::read(&path).and_then(|m| manifests.conflict(m)) {
                Ok(manifest) => manifests.loaded.push(Arc::new(manifest)),
                Err(why) => manifests.rejected.push(format!("{name}: {why}")),
            }
        }
        manifests
    }

    fn read(path: &Path) -> Result<Manifest, String> {
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if size > MAX_MANIFEST_BYTES as u64 {
            return Err(format!("over the {MAX_MANIFEST_BYTES}-byte cap"));
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        Manifest::parse(&bytes)
    }

    /// `manifest` if it conflicts with none loaded so far.
    fn conflict(&self, manifest: Manifest) -> Result<Manifest, String> {
        for other in &self.loaded {
            if other.name == manifest.name {
                return Err(format!("{} is already defined", manifest.name));
            }
            if let Some(plugin) = manifest.owns.iter().find(|p| other.owns.contains(p)) {
                return Err(format!("{plugin} is already owned by {}", other.name));
            }
        }
        Ok(manifest)
    }

    pub(crate) fn find(&self, name: &Name) -> Option<&Arc<Manifest>> {
        self.loaded.iter().find(|m| m.name == *name)
    }

    /// The agent whose manifest owns `plugin`.
    pub(crate) fn owner(&self, plugin: &Name) -> Option<&Arc<Manifest>> {
        self.loaded.iter().find(|m| m.owns.contains(plugin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts_and_bad_files_are_rejected_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "a.json",
            r#"{"name": "agent.a", "kind": "agent", "owns": ["tmux"]}"#,
        );
        write(
            "b.json",
            r#"{"name": "agent.b", "kind": "agent", "owns": ["tmux"]}"#,
        );
        write("c.json", r#"{"name": "agent.a", "kind": "agent"}"#);
        write("d.json", "not json");
        write("e.txt", "ignored");
        let m = Manifests::load(dir.path());
        assert_eq!(m.loaded.len(), 1);
        assert_eq!(m.rejected.len(), 3, "{:?}", m.rejected);
        assert!(m.rejected[0].starts_with("b.json: tmux is already owned by agent.a"));
        assert_eq!(
            m.owner(&"tmux".into()).map(|a| a.name.as_str()),
            Some("agent.a")
        );
        assert!(
            Manifests::load(&dir.path().join("missing"))
                .loaded
                .is_empty()
        );
    }
}
