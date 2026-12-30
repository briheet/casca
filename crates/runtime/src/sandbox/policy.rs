//! What one participant may touch, decided from its manifest's
//! `permissions` and the casca home's layout, in casca's own terms (paths,
//! sockets, hosts, keychain, executables), not any sandbox's. Paths are
//! checked and resolved against the file system as it is at the start.
//! Must not know how a sandbox enforces it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use casca_proto::Name;
use casca_proto::manifest::{MANIFEST_DIR, Permissions, expand_path};

use crate::process::WORK_DIR;

/// The participants' own directories, under the casca home:
/// `<home>/state/<name>`, with its temporary directory `tmp` in it.
pub const STATE_DIR: &str = "state";
/// The temporary directory in a participant's state directory; its TMPDIR.
const TEMP_DIR: &str = "tmp";
/// The placeholder for the user id in manifest paths, as in tmux's
/// `/tmp/tmux-<uid>`.
pub const UID_PLACEHOLDER: &str = "<uid>";

/// What every process needs to start and run system tools: the system's
/// own programs, libraries and data, read only. Nothing here holds the
/// person's data. Narrower than nono's `system_read_macos` group, which
/// also reads all of `/private`, `/tmp`, `/var`, `/opt` and `/nix`.
const SYSTEM_READ: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/share",
    "/System/Library",
    "/System/Cryptexes",
    "/System/Volumes/Preboot/Cryptexes",
    "/private/var/db/dyld",
    "/private/var/db/timezone",
    // Which shell /bin/sh runs.
    "/private/var/select",
    // Through the link, so that /etc/ssl/cert.pem and the like resolve.
    "/etc",
    // Read by the logging system in every process.
    "/Library/Preferences/Logging",
    "/dev",
    // Nix's immutable, world-readable builds: programs from the flake,
    // casca's own binaries built in its shell included, link libraries
    // there.
    "/nix/store",
];
/// Files every process may write.
const SYSTEM_WRITE: &[&str] = &["/dev/null"];
/// Where the user's temporary files and other programs' sockets live.
/// Denied outright, so that a grant elsewhere can never reach them.
const SHARED_TEMP: &[&str] = &["/private/tmp", "/private/var/folders"];
/// The login keychain: the only way nono can let a process read keychain
/// items is to let it read these files.
const KEYCHAIN_FILES: &[&str] = &[
    "Library/Keychains/login.keychain-db",
    "Library/Keychains/metadata.keychain-db",
];

/// A path grant: a directory covers what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    Dir,
    File,
}

/// What one participant may use, resolved. Every path is canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) name: Name,
    /// Read only.
    pub(crate) read: BTreeMap<PathBuf, Entry>,
    /// Read and write.
    pub(crate) write: BTreeMap<PathBuf, Entry>,
    /// Unix sockets it may connect to.
    pub(crate) sockets: BTreeSet<PathBuf>,
    /// Directories any socket directly in which it may connect to.
    pub(crate) socket_dirs: BTreeSet<PathBuf>,
    /// Hosts it may reach through the sandbox's proxy; empty: no network.
    pub(crate) hosts: BTreeSet<String>,
    /// Keychain services asked for; reading them reads the whole keychain.
    pub(crate) keychain: Vec<String>,
    /// Denied even where a broader grant would cover them; only the exact
    /// grants inside them are let through.
    pub(crate) deny: BTreeSet<PathBuf>,
    /// The child's `PATH`: where its granted executables are, then the
    /// system's.
    pub(crate) path: Vec<PathBuf>,
    /// Its own directory and its TMPDIR.
    pub(crate) state: PathBuf,
    pub(crate) temp: PathBuf,
    /// Declared paths that did not exist at the start, so were not granted.
    pub(crate) absent: Vec<String>,
}

/// Where a policy is decided: the casca home and its socket, the user's
/// home (for `~/...`) and the runtime's `PATH` (for executables by name).
#[derive(Debug, Clone)]
pub(crate) struct Place<'a> {
    pub(crate) home: &'a Path,
    pub(crate) socket: &'a Path,
    pub(crate) user_home: &'a Path,
    pub(crate) search: &'a [PathBuf],
}

impl Policy {
    /// The policy for participant `name`, whose program is `command`.
    /// Creates its state and temporary directories (0700), and any
    /// `write` directory of its own under the casca home.
    pub(crate) fn build(
        name: &Name,
        command: &str,
        permissions: Option<&Permissions>,
        place: &Place<'_>,
    ) -> Result<Policy, String> {
        let none = Permissions::default();
        let p = permissions.unwrap_or(&none);
        let home = canonical(place.home)?;
        let user_home = canonical(place.user_home)?;
        let uid = std::fs::metadata(&home)
            .map_err(|e| format!("reading {}: {e}", home.display()))?
            .uid()
            .to_string();
        let state = home.join(STATE_DIR).join(name.as_str());
        let temp = state.join(TEMP_DIR);
        make_dir(&temp)?;
        // `<home>/<name>` too, unless the name is one of the home's own.
        let reserved = [MANIFEST_DIR, WORK_DIR, STATE_DIR].contains(&name.as_str())
            || name.as_str().starts_with("casca");
        let mut own = vec![state.clone()];
        if !reserved {
            own.push(home.join(name.as_str()));
        }
        let mut policy = Policy {
            name: name.clone(),
            read: BTreeMap::new(),
            write: BTreeMap::new(),
            sockets: BTreeSet::new(),
            socket_dirs: BTreeSet::new(),
            hosts: BTreeSet::new(),
            keychain: p.keychain.clone(),
            deny: BTreeSet::new(),
            path: Vec::new(),
            state: state.clone(),
            temp,
            absent: Vec::new(),
        };
        policy.write.insert(state, Entry::Dir);
        let socket = canonical(place.socket)?;
        policy.sockets.insert(socket.clone());
        // As written, not canonical: through a symlink such as /etc, nono
        // also lets the link itself be read.
        for system in SYSTEM_READ {
            if let Ok(meta) = std::fs::metadata(system) {
                let entry = if meta.is_dir() {
                    Entry::Dir
                } else {
                    Entry::File
                };
                policy.read.insert(PathBuf::from(system), entry);
            }
        }
        for system in SYSTEM_WRITE {
            policy.write.insert(PathBuf::from(system), Entry::File);
        }
        policy.deny.insert(home.clone());
        policy.deny.insert(user_home.clone());
        for shared in SHARED_TEMP {
            if let Some((path, _)) = existing(Path::new(shared))? {
                policy.deny.insert(path);
            }
        }
        let expand = |declared: &str| {
            expand_path(
                &declared.replace(UID_PLACEHOLDER, &uid),
                place.home,
                place.user_home,
            )
        };
        for (declared, writable) in p
            .read
            .iter()
            .map(|d| (d, false))
            .chain(p.write.iter().map(|d| (d, true)))
        {
            let path = expand(declared);
            let under_own = own
                .iter()
                .any(|o| lexically_under(&path, o, place.home, &home));
            if writable && under_own {
                make_dir(&path)?;
            }
            let Some((path, entry)) = existing(&path)? else {
                policy.absent.push(declared.clone());
                continue;
            };
            check_home(&path, &home, &own, declared)?;
            let grants = if writable {
                &mut policy.write
            } else {
                &mut policy.read
            };
            grants.insert(path, entry);
        }
        for declared in &p.sockets {
            let Some((path, entry)) = existing(&expand(declared))? else {
                policy.absent.push(declared.clone());
                continue;
            };
            if path != socket {
                check_home(&path, &home, &own, declared)?;
            }
            match entry {
                Entry::Dir => policy.socket_dirs.insert(path),
                Entry::File => policy.sockets.insert(path),
            };
        }
        for host in &p.network {
            policy.hosts.insert(Self::host(host)?);
        }
        if !p.keychain.is_empty() {
            for file in KEYCHAIN_FILES {
                if let Some((path, entry)) = existing(&user_home.join(file))? {
                    policy.read.insert(path, entry);
                }
            }
        }
        let program =
            canonical(Path::new(command)).map_err(|e| format!("its program {command}: {e}"))?;
        policy.grant_program(&program);
        for exec in &p.exec {
            let found = Self::find(exec, place.search)?;
            if let Some(dir) = found.parent()
                && !policy.path.iter().any(|p| p == dir)
            {
                policy.path.push(dir.to_owned());
            }
            policy.grant_program(&found);
        }
        for dir in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            policy.path.push(PathBuf::from(dir));
        }
        Ok(policy)
    }

    /// Let it read and so run `program`.
    fn grant_program(&mut self, program: &Path) {
        if !self.read.keys().any(|dir| program.starts_with(dir)) {
            self.read.insert(program.to_owned(), Entry::File);
        }
    }

    /// An executable by absolute path, or by name on the runtime's `PATH`.
    fn find(exec: &str, search: &[PathBuf]) -> Result<PathBuf, String> {
        if exec.contains('/') {
            return canonical(Path::new(exec))
                .map_err(|e| format!("permissions: exec {exec}: {e}"));
        }
        search
            .iter()
            .map(|dir| dir.join(exec))
            .find(|path| {
                std::fs::metadata(path)
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .ok_or_else(|| format!("permissions: exec {exec}: not found on the runtime's PATH"))
            .and_then(|path| canonical(&path))
    }

    /// A host name. nono 0.84 lets a host through on every port, so a port
    /// is refused rather than silently widened.
    fn host(declared: &str) -> Result<String, String> {
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '*';
        if declared.contains(':') {
            return Err(format!(
                "permissions: network {declared:?}: the sandbox cannot limit a host to a port; name the host alone"
            ));
        }
        if declared.is_empty() || !declared.chars().all(valid) {
            return Err(format!(
                "permissions: network {declared:?} is not a host name"
            ));
        }
        Ok(declared.to_ascii_lowercase())
    }
}

/// The canonical form of `path`, which must exist and be UTF-8 (a policy
/// is text; a lossy path would not match, and a lossy deny would not deny).
fn canonical(path: &Path) -> Result<PathBuf, String> {
    let found = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    utf8(found)
}

fn utf8(path: PathBuf) -> Result<PathBuf, String> {
    match path.to_str() {
        Some(_) => Ok(path),
        None => Err(format!("{} is not UTF-8", path.display())),
    }
}

/// The canonical form of `path` and whether it is a directory; `None` if
/// it does not exist.
fn existing(path: &Path) -> Result<Option<(PathBuf, Entry)>, String> {
    match std::fs::canonicalize(path) {
        Ok(found) => {
            let found = utf8(found)?;
            let dir = std::fs::metadata(&found)
                .map_err(|e| format!("{}: {e}", found.display()))?
                .is_dir();
            Ok(Some((found, if dir { Entry::Dir } else { Entry::File })))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Create `dir` and its parents, private to the user.
fn make_dir(dir: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))
}

/// Whether `path`, not yet canonical, is `own` or in it, with the casca
/// home as given (`given`) or canonical (`home`).
fn lexically_under(path: &Path, own: &Path, given: &Path, home: &Path) -> bool {
    let own_given = own.strip_prefix(home).map(|rel| given.join(rel));
    path.starts_with(own) || own_given.is_ok_and(|o| path.starts_with(o))
}

/// Under the casca home a participant may be granted only its own
/// directories: the core's database, the manifests, the runtime's files
/// and the other participants' directories are never granted.
fn check_home(path: &Path, home: &Path, own: &[PathBuf], declared: &str) -> Result<(), String> {
    if path.starts_with(home) && !own.iter().any(|o| path.starts_with(o)) {
        return Err(format!(
            "permissions: {declared} is in the casca home outside the participant's own directories; it is never granted"
        ));
    }
    Ok(())
}
