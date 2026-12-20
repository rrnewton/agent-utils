//! The on-disk layout a runner upgrades inside: immutable version
//! directories, one pointer at the current one, and the small state
//! file that remembers the floor and any unfinished transaction.
//!
//! ```text
//! ROOT/
//!   state.json                 floor, current release, journal, deferred cleanup
//!   current -> versions/7-…    the pointer (a link, or a file naming the directory)
//!   versions/
//!     6-0123456789ab/          one release, read-only, never edited in place
//!       manifest.json          the exact signed bytes it was staged from
//!       bin/…
//!     7-…
//! ```
//!
//! Versions get their own directory because they grow with use, and a
//! version directory is never overwritten: a candidate always stages
//! under a name no running process is executing from. That one rule
//! is most of the Windows story too. A running executable there is
//! locked, so the upgrade points the pointer file at the new directory,
//! restarts, and leaves deleting the old directory to the next start,
//! when nothing holds it open.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manifest::{hex, Manifest};

/// Schema of `state.json`.
pub const STATE_SCHEMA: &str = "runner-upgrade/state/v1";

/// How the current-version pointer works on this platform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Layout {
    /// A symbolic link, swapped by renaming a new link over the old
    /// one and syncing the parent — the move agentctl's services
    /// refresh already makes for its snapshot links. The old directory
    /// can go as soon as the new process is healthy, because a Unix
    /// process keeps its unlinked executable.
    Symlink,
    /// A regular file naming the current directory, replaced
    /// atomically. Links on Windows need privileges a runner shouldn't
    /// ask for, and a running executable can't be deleted at all, so
    /// cleanup of the old version is deferred to the next start.
    PointerFile,
}

impl Layout {
    /// The layout for the platform this binary was built for.
    #[must_use]
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::PointerFile
        } else {
            Self::Symlink
        }
    }
}

/// A release as the store remembers it, without its file list.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledRelease {
    /// The signer's release sequence.
    pub release_sequence: u64,
    /// The full commit it was built from.
    pub commit: String,
    /// Its semantic version, for people.
    pub version: String,
    /// Its directory name under `versions/`.
    pub directory: String,
}

impl From<&Manifest> for InstalledRelease {
    fn from(manifest: &Manifest) -> Self {
        Self {
            release_sequence: manifest.release_sequence,
            commit: manifest.commit.clone(),
            version: manifest.version.clone(),
            directory: manifest.directory_name(),
        }
    }
}

/// Where an unfinished transaction stopped. The journal records each
/// step before the engine takes it, so a crash leaves a statement of
/// intent beside the pointer's own testimony, and recovery believes
/// the pointer about which version is current.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// The manifest verified; nothing has been fetched yet.
    Verified,
    /// The candidate is staged and immutable; the runner hasn't moved.
    Staged,
    /// The runner is draining: taking no new work, finishing what's
    /// in flight. Only drain-eligible runners ever stand here.
    Draining,
    /// The listener is being handed to the candidate. Only a runner
    /// whose adapter really passes its listening socket stands here.
    HandingOff,
    /// The pointer is about to flip, or just did. Recovery reads the
    /// pointer to learn which.
    Flipping,
    /// The pointer names the candidate and the runner is restarting.
    Restarting,
    /// The candidate is running and hasn't proved its health yet.
    HealthChecking,
    /// Health failed or never answered, and the old version is coming
    /// back. The old directory still exists, because nothing deletes
    /// it before the health gate passes.
    RollingBack,
}

/// One unfinished transaction, as `state.json` holds it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    /// The step the engine was taking.
    pub phase: Phase,
    /// The version that was current when the transaction began.
    pub old: InstalledRelease,
    /// The candidate.
    pub new: InstalledRelease,
}

/// The store's whole memory, in `state.json`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// [`STATE_SCHEMA`], exactly.
    pub schema: String,
    /// The highest release sequence whose pointer flip ever happened
    /// here. Nothing at or below it may install again — including the
    /// release that just failed its health gate, which is what stops
    /// a runner from retrying a bad release in a loop, and including
    /// anything older a source might offer after a rollback.
    pub floor: u64,
    /// The release the pointer should name.
    pub current: InstalledRelease,
    /// An unfinished transaction, when one stands.
    pub journal: Option<Journal>,
    /// Version directories whose deletion is owed to the next start.
    pub pending_cleanup: Vec<String>,
}

/// One runner's upgrade store.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    layout: Layout,
}

impl Store {
    /// Open a store whose root needn't exist yet. Opening writes
    /// nothing; [`Store::initialize`] enrolls the release a runner
    /// already runs.
    #[must_use]
    pub fn new(root: &Path, layout: Layout) -> Self {
        Self {
            root: root.to_path_buf(),
            layout,
        }
    }

    /// The store's root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// How this store points at the current version.
    #[must_use]
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// The directory holding every version.
    #[must_use]
    pub fn versions_dir(&self) -> PathBuf {
        self.root.join("versions")
    }

    /// One version's directory, by name.
    #[must_use]
    pub fn version_dir(&self, directory: &str) -> PathBuf {
        self.versions_dir().join(directory)
    }

    fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    fn pointer_path(&self) -> PathBuf {
        self.root.join("current")
    }

    /// Enroll the release a runner already runs. The operator (or an
    /// installer) places that release under `versions/` first; this
    /// records it as both current and the floor, and points the
    /// pointer at it. Enrolling twice refuses, because a second
    /// enrollment would silently reset the floor.
    pub fn initialize(&self, current: InstalledRelease) -> Result<State, String> {
        plain_directory_name(&current.directory)?;
        if self.state_path().exists() {
            return Err(format!(
                "{} already holds upgrade state, so enrolling again would reset its floor",
                self.root.display()
            ));
        }
        let directory = self.version_dir(&current.directory);
        if !directory.is_dir() {
            return Err(format!(
                "{} does not exist; place the running release there before enrolling it",
                directory.display()
            ));
        }
        let state = State {
            schema: STATE_SCHEMA.to_owned(),
            floor: current.release_sequence,
            current: current.clone(),
            journal: None,
            pending_cleanup: Vec::new(),
        };
        self.flip_pointer(&current.directory)?;
        self.save(&state)?;
        Ok(state)
    }

    /// Read the state, refusing a schema this code doesn't know.
    pub fn load(&self) -> Result<State, String> {
        let bytes = fs::read(self.state_path())
            .map_err(|error| format!("{}: {error}", self.state_path().display()))?;
        let state: State = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: {error}", self.state_path().display()))?;
        if state.schema != STATE_SCHEMA {
            return Err(format!(
                "upgrade state schema is {:?}, not {STATE_SCHEMA}",
                state.schema
            ));
        }
        plain_directory_name(&state.current.directory)?;
        if let Some(journal) = &state.journal {
            plain_directory_name(&journal.old.directory)?;
            plain_directory_name(&journal.new.directory)?;
        }
        for directory in &state.pending_cleanup {
            plain_directory_name(directory)?;
        }
        Ok(state)
    }

    /// Write the state atomically and sync it, the way every durable
    /// writer in this repository already works: a temporary beside the
    /// target, fsync, rename, then sync the parent.
    pub fn save(&self, state: &State) -> Result<(), String> {
        create_private_dir(&self.root)?;
        let mut bytes = serde_json::to_vec_pretty(state).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        write_atomically(&self.state_path(), &bytes)
    }

    /// Which directory the pointer names right now. Recovery trusts
    /// this over the journal, because the pointer is what a supervisor
    /// would actually start.
    pub fn pointer(&self) -> Result<Option<String>, String> {
        match self.layout {
            Layout::Symlink => match fs::read_link(self.pointer_path()) {
                Ok(target) => Ok(target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(format!("{}: {error}", self.pointer_path().display())),
            },
            Layout::PointerFile => match fs::read_to_string(self.pointer_path()) {
                Ok(text) => Ok(Some(text.trim().to_owned()).filter(|name| !name.is_empty())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(format!("{}: {error}", self.pointer_path().display())),
            },
        }
    }

    /// Point the current-version pointer at a version directory, in
    /// one atomic move, and sync the parent so the flip survives the
    /// power loss a rename alone doesn't.
    pub fn flip_pointer(&self, directory: &str) -> Result<(), String> {
        create_private_dir(&self.root)?;
        match self.layout {
            Layout::Symlink => {
                let temporary = self.root.join(format!(".current.new.{}", std::process::id()));
                let _ = fs::remove_file(&temporary);
                symlink(&Path::new("versions").join(directory), &temporary)?;
                fs::rename(&temporary, self.pointer_path()).map_err(|error| {
                    let _ = fs::remove_file(&temporary);
                    format!("{}: {error}", self.pointer_path().display())
                })?;
                sync_dir(&self.root)
            }
            Layout::PointerFile => {
                write_atomically(&self.pointer_path(), format!("{directory}\n").as_bytes())
            }
        }
    }
}

/// Create a directory the runner's own account alone can read, where
/// the platform has such a notion.
pub(crate) fn create_private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Sync a directory itself. Windows doesn't offer a directory fsync
/// through the standard library, so there the file syncs and the
/// atomic rename are what the code can promise, and it says so rather
/// than pretending otherwise.
pub(crate) fn sync_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        fs::File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("{}: {error}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Write `bytes` to `path` atomically: temporary beside it, fsync,
/// rename over, sync the parent.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("the path has no directory")?;
    create_private_dir(parent)?;
    let name = path
        .file_name()
        .ok_or("the path has no name")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.new.{}", std::process::id()));
    let result = (|| -> Result<(), String> {
        let mut file = fs::File::create(&temporary)
            .map_err(|error| format!("{}: {error}", temporary.display()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("{}: {error}", temporary.display()))?;
        drop(file);
        fs::rename(&temporary, path).map_err(|error| format!("{}: {error}", path.display()))?;
        sync_dir(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, link)
        .map_err(|error| format!("{}: {error}", link.display()))
}

#[cfg(not(unix))]
fn symlink(_target: &Path, link: &Path) -> Result<(), String> {
    Err(format!(
        "{}: this platform's store points with a file, not a link",
        link.display()
    ))
}

/// Make a staged file read-only, and executable when the manifest
/// says so. A version directory nobody can edit by accident is the
/// snapshot rule agentctl's services already follow.
pub(crate) fn seal_file(path: &Path, executable: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o500 } else { 0o400 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| format!("{}: {error}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = executable;
        let mut permissions = fs::metadata(path)
            .map_err(|error| format!("{}: {error}", path.display()))?
            .permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("{}: {error}", path.display()))
    }
}

/// Delete one version directory, unsealing it first. Only ever called
/// on a directory under `versions/` whose name the state recorded.
pub(crate) fn delete_version(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    unseal(path)?;
    fs::remove_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Restore write permission through a sealed tree, so deletion isn't
/// refused by our own sealing.
fn unseal(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        if let Ok(metadata) = fs::metadata(path) {
            let mut permissions = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    if path.is_dir() {
        let entries =
            fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("{}: {error}", path.display()))?;
            unseal(&entry.path())?;
        }
    }
    Ok(())
}

/// Prove a staged directory still holds exactly what its manifest
/// signed: same manifest bytes, every file present at its signed size
/// with its signed digest. Reuse after a crash owes this proof, the
/// way a reused services snapshot owes its own — except that nothing
/// here executes a file to ask it for a commit, because the signature
/// already said which commit these bytes are.
pub(crate) fn prove_staged(
    directory: &Path,
    manifest: &Manifest,
    manifest_bytes: &[u8],
) -> Result<(), String> {
    let stored = fs::read(directory.join("manifest.json"))
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    if stored != manifest_bytes {
        return Err(format!(
            "{} was staged from a different manifest, and a version directory is never overwritten",
            directory.display()
        ));
    }
    for file in &manifest.files {
        let path = directory.join(&file.path);
        let mut opened =
            fs::File::open(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut digest = Sha256::new();
        let mut size = 0u64;
        let mut buffer = [0u8; 65536];
        loop {
            let read = opened
                .read(&mut buffer)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if read == 0 {
                break;
            }
            size += read as u64;
            digest.update(&buffer[..read]);
        }
        if size != file.size || hex(&digest.finalize()) != file.sha256 {
            return Err(format!(
                "{} does not match its signed size and digest",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Refuse a version directory name that isn't one plain component.
/// State is local and trusted, but deletion follows these names, so
/// a hand-edited file shouldn't be able to aim it outside `versions/`.
fn plain_directory_name(directory: &str) -> Result<(), String> {
    let plain = !directory.is_empty()
        && directory.len() <= 128
        && directory
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
        && !directory.starts_with('.');
    if plain {
        Ok(())
    } else {
        Err(format!(
            "version directory {directory:?} is not one plain directory name"
        ))
    }
}
