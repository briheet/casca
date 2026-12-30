//! The shipped model-backed agent manifest parses, grants no keychain, and
//! names a backend this adapter has.

use casca_agent::backends::{CLAUDE_CODE, CODEX};
use casca_plugin::proto::Manifest;

#[test]
fn the_ghostty_agent_manifest_is_valid_and_has_no_keychain_grant() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins/ghostty/manifests/agent.ghostty.json"
    );
    let bytes = std::fs::read(path).expect("manifest file");
    let manifest = Manifest::parse(&bytes).expect("valid manifest");
    let model = manifest.model.as_ref().expect("a model-backed agent");
    assert!([CLAUDE_CODE, CODEX].contains(&model.backend.as_str()));
    let permissions = manifest.permissions.as_ref().expect("a permission block");
    assert!(
        permissions.keychain.is_empty(),
        "credentials come from a token, not the keychain"
    );
    assert!(permissions.unconfined.is_none());
    assert!(manifest.run.is_some());
}
