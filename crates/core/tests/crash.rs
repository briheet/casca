//! The panic hook, alone in its own test binary: the hook is process-wide,
//! so a panic in a concurrent test would write the file too.

use casca_core::{CRASH_FILE, Crash};

#[test]
fn a_panic_writes_the_crash_file_before_the_process_ends() {
    let home = tempfile::tempdir().unwrap();
    Crash::install_hook(home.path());
    let unwound = std::panic::catch_unwind(|| panic!("boom {}", 7));
    assert!(unwound.is_err());
    let report = std::fs::read_to_string(home.path().join(CRASH_FILE)).unwrap();
    let headline = report.lines().next().unwrap();
    assert!(
        headline.starts_with("panic at crates/core/tests/crash.rs:"),
        "{headline}"
    );
    assert!(headline.ends_with(": boom 7"), "{headline}");
    assert!(report.contains("\nbacktrace:\n"), "{report}");
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(home.path().join(CRASH_FILE))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
}
