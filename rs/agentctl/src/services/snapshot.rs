//! Snapshots: compiled release binaries a team's services run, one directory per source commit.
//!
//! ```text
//! ROOT/snapshots/COMMIT12/
//!   snapshot.json                         what was built, from where, and each file's SHA-256
//!   bin/agentctl                          the service binary
//!   bin/agentctl-slack-outbound           the Slack outbound helper
//!   bin/agentctl-discord-outbound         the Discord outbound helper
//!   home/plugins/slack/manifest.json      a plugin home for AGENTCTL_HOME
//!   home/plugins/slack/agentctl-slack-plugin
//!   home/plugins/discord/manifest.json
//!   home/plugins/discord/agentctl-discord-plugin
//! ```
//!
//! The Discord files are present when the built revision has that package, so an older
//! revision still builds the Slack-only snapshot it always did. Discovery is manifest-only;
//! a bridge launches only the plugin its own configuration names. A complete Slack-only
//! snapshot of a revision that already carried Discord (an older builder's work) is refused
//! with its recovery, never reused and never completed in place.
//!
//! A snapshot is written once, under a staging name, and renamed into place only after its
//! binary reports the commit it was built from and its plugin home passes plugin discovery. It is
//! never changed afterwards, so a running service's binary is never replaced under it.
//!
//! Creation is exclusive per snapshot (#2110): the builder holds
//! `ROOT/snapshot-COMMIT12.lock` from its first completeness check until
//! the rename into place, so two builders of the same commit (for
//! example a turnover and a host-wide build on the same timer) cannot
//! interleave. Under that lock a complete snapshot of the same commit
//! is success, not an error, and an incomplete directory left by a dead
//! builder is moved aside under a dot name instead of blocking every
//! later build.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde_json::{json, Value};

use super::host::Host;

/// Schema of `snapshot.json`.
pub const SNAPSHOT_SCHEMA: &str = "agentctl-services-snapshot/v1";
/// The service binary, relative to a snapshot.
pub const AGENTCTL: &str = "bin/agentctl";
/// The Slack outbound helper, relative to a snapshot.
pub const OUTBOUND: &str = "bin/agentctl-slack-outbound";
/// The plugin home, relative to a snapshot.
pub const HOME: &str = "home";
/// The Slack plugin executable, relative to a snapshot.
pub const PLUGIN: &str = "home/plugins/slack/agentctl-slack-plugin";
/// The Slack plugin manifest, relative to a snapshot.
pub const MANIFEST: &str = "home/plugins/slack/manifest.json";
/// The Discord outbound helper, relative to a snapshot.
pub const DISCORD_OUTBOUND: &str = "bin/agentctl-discord-outbound";
/// The Discord plugin executable, relative to a snapshot.
pub const DISCORD_PLUGIN: &str = "home/plugins/discord/agentctl-discord-plugin";
/// The Discord plugin manifest, relative to a snapshot.
pub const DISCORD_MANIFEST: &str = "home/plugins/discord/manifest.json";

/// The files of one chat plugin a snapshot can carry.
#[derive(Clone, Copy)]
pub(super) struct ChatPlugin {
    /// The plugin executable, relative to a snapshot.
    pub(super) plugin: &'static str,
    /// The plugin executable, relative to a plugin home.
    pub(super) home_plugin: &'static str,
    /// The plugin manifest, relative to a snapshot.
    pub(super) manifest: &'static str,
    /// The outbound helper, relative to a snapshot.
    pub(super) outbound: &'static str,
}

/// The snapshot files of the chat plugin `name` names; `None` for a plugin
/// no snapshot carries.
pub(super) fn chat_plugin(name: &str) -> Option<ChatPlugin> {
    match name {
        "slack" => Some(ChatPlugin {
            plugin: PLUGIN,
            home_plugin: "plugins/slack/agentctl-slack-plugin",
            manifest: MANIFEST,
            outbound: OUTBOUND,
        }),
        "discord" => Some(ChatPlugin {
            plugin: DISCORD_PLUGIN,
            home_plugin: "plugins/discord/agentctl-discord-plugin",
            manifest: DISCORD_MANIFEST,
            outbound: DISCORD_OUTBOUND,
        }),
        _ => None,
    }
}

/// Where the Discord plugin manifest lives in a source revision.
const DISCORD_MANIFEST_SOURCE: &str = "rs/chat-subscription-discord/manifest.json";

/// The plugin manifests of the revision being installed.
pub struct PluginManifests<'a> {
    /// The Slack plugin manifest's bytes.
    pub slack: &'a [u8],
    /// The Discord plugin manifest's bytes, absent for a revision without that package.
    pub discord: Option<&'a [u8]>,
}

/// The binaries every build copies, as (cargo output name, place in the snapshot).
const BINARIES: [(&str, &str); 3] = [
    ("agentctl", AGENTCTL),
    ("agentctl-slack-outbound", OUTBOUND),
    ("agentctl-slack-plugin", PLUGIN),
];

/// The Discord binaries, copied when the built revision has that package.
const DISCORD_BINARIES: [(&str, &str); 2] = [
    ("agentctl-discord-outbound", DISCORD_OUTBOUND),
    ("agentctl-discord-plugin", DISCORD_PLUGIN),
];

/// One snapshot on disk.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Its directory.
    pub path: PathBuf,
    /// The full commit it was built from.
    pub commit: String,
    /// When it was built, in Unix seconds.
    pub built_at: u64,
    /// The parsed `snapshot.json`.
    pub document: Value,
}

impl Snapshot {
    /// The service binary.
    #[must_use]
    pub fn agentctl(&self) -> PathBuf {
        self.path.join(AGENTCTL)
    }

    /// The plugin home for `AGENTCTL_HOME`.
    #[must_use]
    pub fn home(&self) -> PathBuf {
        self.path.join(HOME)
    }

    /// The SHA-256 `snapshot.json` records for a file of the snapshot.
    #[must_use]
    pub fn sha256(&self, relative: &str) -> Option<&str> {
        self.document["files"][relative]["sha256"].as_str()
    }

    /// The first 8 characters of the commit.
    #[must_use]
    pub fn short(&self) -> &str {
        self.commit.get(..8).unwrap_or(&self.commit)
    }
}

/// The directory holding every snapshot.
#[must_use]
pub fn snapshots_dir(root: &Path) -> PathBuf {
    root.join("snapshots")
}

/// Where per-unit services links live (#2441): `ROOT/links/UNIT` is a symbolic link to the
/// snapshot directory a link-form unit runs, so moving the unit only repoints the link.
#[must_use]
pub fn links_dir(root: &Path) -> PathBuf {
    root.join(LINKS)
}

/// The directory name of [`links_dir`] under the services root.
pub const LINKS: &str = "links";

/// Every complete snapshot under `root`, oldest build first.
#[must_use]
pub fn list(root: &Path) -> Vec<Snapshot> {
    let mut snapshots = Vec::new();
    let Ok(entries) = fs::read_dir(snapshots_dir(root)) else {
        return snapshots;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        // Staging directories start with a dot and are never a snapshot.
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if let Some(snapshot) = read(&entry.path()) {
            snapshots.push(snapshot);
        }
    }
    // Newest by commit time, so building an older commit later never makes it the default.
    snapshots.sort_by_key(|snapshot| {
        (
            snapshot.document["source"]["committed_at"]
                .as_u64()
                .unwrap_or(0),
            snapshot.built_at,
            snapshot.commit.clone(),
        )
    });
    snapshots
}

/// Read one snapshot directory; `None` when it has no readable `snapshot.json`.
#[must_use]
pub fn read(path: &Path) -> Option<Snapshot> {
    let bytes = fs::read(path.join("snapshot.json")).ok()?;
    let document: Value = serde_json::from_slice(&bytes).ok()?;
    if document["schema"] != SNAPSHOT_SCHEMA {
        return None;
    }
    let commit = document["commit"].as_str()?.to_owned();
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some(Snapshot {
        path: path.to_path_buf(),
        commit,
        built_at: document["built_at"].as_u64()?,
        document,
    })
}

/// Find a snapshot by a commit prefix of at least 7 characters, or the newest with `None`.
pub fn select(root: &Path, commit: Option<&str>) -> Result<Snapshot, String> {
    let snapshots = list(root);
    match commit {
        None => snapshots.into_iter().next_back().ok_or_else(|| {
            format!(
                "no snapshot under {}; run `agentctl services build` first",
                snapshots_dir(root).display()
            )
        }),
        Some(prefix) => {
            let prefix = prefix.to_ascii_lowercase();
            if prefix.len() < 7 {
                return Err("--snapshot needs at least 7 characters of the commit".to_owned());
            }
            let mut matching: Vec<Snapshot> = snapshots
                .into_iter()
                .filter(|snapshot| snapshot.commit.starts_with(&prefix))
                .collect();
            match matching.len() {
                1 => Ok(matching.remove(0)),
                0 => Err(format!(
                    "no snapshot of commit {prefix} under {}",
                    snapshots_dir(root).display()
                )),
                _ => Err(format!("commit prefix {prefix} matches several snapshots")),
            }
        }
    }
}

/// What `services build` needs.
#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// Where snapshots live.
    pub root: PathBuf,
    /// The Git checkout to build from.
    pub checkout: PathBuf,
    /// The revision to build (default HEAD).
    pub revision: String,
    /// The cargo executable.
    pub cargo: PathBuf,
    /// Parent of the temporary source and target directories.
    pub work_dir: PathBuf,
    /// Keep the temporary directory after the build, for inspection.
    pub keep_work: bool,
}

fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// A suffix no other live builder of this process is using, so staging
/// and moved-aside names never collide (#2110).
fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

/// Take the per-snapshot lock (#2110): held from the completeness check
/// until the snapshot is renamed into place, it proves that any
/// incomplete directory found at the destination was left by a dead
/// builder. The returned file keeps the lock; dropping it releases it.
fn snapshot_lock(root: &Path, commit: &str) -> Result<fs::File, String> {
    let snapshots = snapshots_dir(root);
    private_dir(&snapshots).map_err(|error| format!("{}: {error}", snapshots.display()))?;
    let path = root.join(format!("snapshot-{}.lock", &commit[..12]));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.lock_exclusive()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(file)
}

/// Run git in a checkout (shared with turnover's changed-paths test).
pub(crate) fn git_in(checkout: &Path, args: &[&str]) -> Result<String, String> {
    git(checkout, args)
}

fn git(checkout: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git -C {} {} failed: {}",
            checkout.display(),
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The full commit a revision names in a checkout.
pub fn resolve_commit(checkout: &Path, revision: &str) -> Result<String, String> {
    let commit = git(
        checkout,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    if commit.len() != 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("git named {commit:?} for {revision}"));
    }
    Ok(commit.to_ascii_lowercase())
}

/// Whether a commit's tree carries the Discord plugin manifest, asked of
/// Git before any archive or build. `ls-tree` prints nothing for a path
/// the tree does not hold, so an older revision is an answer, not an error.
fn revision_has_discord(checkout: &Path, commit: &str) -> Result<bool, String> {
    let entry = git(
        checkout,
        &["ls-tree", commit, "--", DISCORD_MANIFEST_SOURCE],
    )?;
    Ok(entry.split_whitespace().nth(1) == Some("blob"))
}

/// Extract `commit` from `checkout` into `destination` with `git archive | tar -x`: the
/// committed tree only, never the working tree's edits or untracked files.
fn archive(checkout: &Path, commit: &str, destination: &Path) -> Result<(), String> {
    private_dir(destination).map_err(|error| error.to_string())?;
    let mut git = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["archive", "--format=tar", commit])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run git archive: {error}"))?;
    let stdout = git.stdout.take().expect("piped");
    let tar = Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(destination)
        .stdin(stdout)
        .status()
        .map_err(|error| format!("cannot run tar: {error}"))?;
    let archived = git
        .wait()
        .map_err(|error| format!("git archive: {error}"))?;
    if !archived.success() || !tar.success() {
        return Err(format!(
            "git archive {commit} | tar -x failed (git {archived}, tar {tar})"
        ));
    }
    Ok(())
}

/// Copy `source` to `destination` (created new) with `mode`.
fn install(source: &Path, destination: &Path, mode: u32) -> Result<(), String> {
    let bytes = fs::read(source).map_err(|error| format!("{}: {error}", source.display()))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .map_err(|error| format!("{}: {error}", destination.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", destination.display()))?;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("{}: {error}", destination.display()))
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Refuse an existing snapshot of a revision that carries Discord when
/// the snapshot does not: an older builder's Slack-only snapshot, or one
/// whose Discord files or records are gone. It is never completed or
/// replaced in place, because a running service's binary must not change
/// under it; the error names the recovery instead.
fn complete_discord(existing: &Snapshot, revision_has_discord: bool) -> Result<(), String> {
    if !revision_has_discord {
        return Ok(());
    }
    let discord = chat_plugin("discord").expect("a snapshot chat plugin");
    let missing: Vec<&str> = [discord.plugin, discord.manifest, discord.outbound]
        .into_iter()
        .filter(|relative| {
            !existing.path.join(relative).is_file()
                || existing.sha256(relative).is_none_or(str::is_empty)
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} already holds a complete snapshot of {} without the Discord files that revision carries (missing or unrecorded: {}); an older builder may have written it before snapshots carried Discord. A snapshot is never changed in place, so it cannot be completed or replaced while a service may run it: move every service off it first, and once no unit, services link, pin, or rollback record needs it (`agentctl services prune` reports what needs each snapshot), remove that directory by hand and run the build again, or build a newer commit",
        existing.path.display(),
        existing.commit,
        missing.join(", ")
    ))
}

/// Install compiled binaries into a new snapshot: stage, verify, describe, and rename into place.
/// `release` holds the cargo outputs; `manifests` holds the revision's plugin manifests.
pub fn install_snapshot(
    host: &dyn Host,
    root: &Path,
    commit: &str,
    release: &Path,
    manifests: &PluginManifests<'_>,
    source: &Value,
) -> Result<Snapshot, String> {
    let _lock = snapshot_lock(root, commit)?;
    install_snapshot_locked(host, root, commit, release, manifests, source)
}

/// [`install_snapshot`] with the per-snapshot lock already held.
fn install_snapshot_locked(
    host: &dyn Host,
    root: &Path,
    commit: &str,
    release: &Path,
    manifests: &PluginManifests<'_>,
    source: &Value,
) -> Result<Snapshot, String> {
    let snapshots = snapshots_dir(root);
    private_dir(&snapshots).map_err(|error| format!("{}: {error}", snapshots.display()))?;
    let destination = snapshots.join(&commit[..12]);
    // #2110: under the lock, a complete snapshot of this commit is
    // success (the other builder finished first), and an incomplete
    // leftover is a dead builder's, moved aside rather than blocking.
    if let Some(existing) = read(&destination) {
        if existing.commit == commit {
            complete_discord(&existing, manifests.discord.is_some())?;
            return Ok(existing);
        }
        return Err(format!(
            "{} already holds a complete snapshot of a different commit",
            destination.display()
        ));
    }
    if destination.exists() {
        let aside = snapshots.join(format!(".incomplete-{}-{}", &commit[..12], unique_suffix()));
        fs::rename(&destination, &aside).map_err(|error| {
            format!(
                "cannot move the incomplete snapshot {} aside to {}: {error}",
                destination.display(),
                aside.display()
            )
        })?;
    }
    let staging = snapshots.join(format!(".staging-{}-{}", &commit[..12], unique_suffix()));
    let result = stage(host, &staging, commit, release, manifests, source).and_then(|()| {
        match fs::rename(&staging, &destination) {
            Ok(()) => Ok(()),
            Err(error) => {
                // A builder that ignores the lock landed first: its
                // complete snapshot is still success, when it carries
                // every plugin this revision does.
                if let Some(existing) =
                    read(&destination).filter(|snapshot| snapshot.commit == commit)
                {
                    complete_discord(&existing, manifests.discord.is_some())
                } else {
                    Err(format!(
                        "cannot rename {} to {}: {error}",
                        staging.display(),
                        destination.display()
                    ))
                }
            }
        }
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result?;
    let _ = fs::remove_dir_all(&staging);
    read(&destination).ok_or_else(|| format!("{} is unreadable", destination.display()))
}

fn stage(
    host: &dyn Host,
    staging: &Path,
    commit: &str,
    release: &Path,
    manifests: &PluginManifests<'_>,
    source: &Value,
) -> Result<(), String> {
    let mut directories = vec!["bin", "home/plugins/slack"];
    let mut binaries = BINARIES.to_vec();
    let mut manifest_files = vec![(MANIFEST, manifests.slack)];
    let mut expected = vec!["slack"];
    if let Some(discord) = manifests.discord {
        directories.push("home/plugins/discord");
        binaries.extend(DISCORD_BINARIES);
        manifest_files.push((DISCORD_MANIFEST, discord));
        expected.push("discord");
    }
    for directory in directories {
        private_dir(&staging.join(directory)).map_err(|error| error.to_string())?;
    }
    for (name, place) in &binaries {
        install(&release.join(name), &staging.join(place), 0o500)?;
    }
    for (relative, bytes) in &manifest_files {
        let manifest_path = staging.join(relative);
        fs::write(&manifest_path, bytes)
            .and_then(|()| fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o400)))
            .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    }
    let reported = host.binary_commit(&staging.join(AGENTCTL));
    if reported.as_deref() != Some(commit) {
        return Err(format!(
            "the built agentctl reports commit {} instead of {commit}",
            reported.as_deref().unwrap_or("(none)")
        ));
    }
    let inventory = crate::plugins::discover_at(staging.join(HOME));
    let missing: Vec<&str> = expected
        .into_iter()
        .filter(|name| {
            !inventory
                .discovered
                .iter()
                .any(|plugin| plugin.name == *name)
        })
        .collect();
    if !inventory.refused.is_empty() || !missing.is_empty() {
        let mut problems: Vec<String> = inventory
            .refused
            .iter()
            .map(|refusal| format!("{}: {}", refusal.entry, refusal.detail))
            .collect();
        if !missing.is_empty() {
            problems.push(format!("missing {}", missing.join(", ")));
        }
        return Err(format!(
            "plugin discovery refuses the snapshot's plugin home: {}",
            problems.join("; ")
        ));
    }
    let mut files = serde_json::Map::new();
    let recorded = binaries
        .iter()
        .map(|(_, place)| *place)
        .chain(manifest_files.iter().map(|(relative, _)| *relative));
    for relative in recorded {
        let path = staging.join(relative);
        // A file that cannot be hashed or measured is not recorded with a
        // null: the snapshot would claim a file nobody can compare.
        let sha256 = host
            .file_sha256(&path)
            .ok_or_else(|| format!("cannot hash staged snapshot file {}", path.display()))?;
        let bytes = fs::metadata(&path)
            .map(|metadata| metadata.len())
            .map_err(|error| format!("{}: {error}", path.display()))?;
        files.insert(
            relative.to_owned(),
            json!({"sha256": sha256, "bytes": bytes}),
        );
    }
    let built_at = unix_seconds(host.now());
    let document = json!({
        "schema": SNAPSHOT_SCHEMA,
        "commit": commit,
        "built_at": built_at,
        "built_at_utc": super::utc(built_at),
        "source": source,
        "files": files,
    });
    let path = staging.join("snapshot.json");
    let mut bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    fs::write(&path, bytes)
        .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o400)))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(())
}

/// Build a snapshot of `options.revision`: `git archive` into a fresh directory, then a normal
/// `cargo build --release --locked` of agentctl and the revision's chat plugin packages with the commit
/// recorded in the binary. Returns the snapshot and whether it was built now (an existing complete
/// snapshot of the same commit is reused, unless the revision carries Discord and it does not).
pub fn build(host: &dyn Host, options: &BuildOptions) -> Result<(Snapshot, bool), String> {
    let commit = resolve_commit(&options.checkout, &options.revision)?;
    // #2110: one builder per snapshot at a time, from the completeness
    // check until the rename into place.
    let _lock = snapshot_lock(&options.root, &commit)?;
    if let Some(existing) = read(&snapshots_dir(&options.root).join(&commit[..12])) {
        if existing.commit == commit {
            // Before any archive or cargo run: an older builder's
            // Slack-only snapshot of this commit is not this revision's
            // snapshot when the revision already carried Discord.
            complete_discord(&existing, revision_has_discord(&options.checkout, &commit)?)?;
            return Ok((existing, false));
        }
    }
    let work = options.work_dir.join(format!(
        "agentctl-services-build-{}-{}",
        &commit[..12],
        unique_suffix()
    ));
    DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .map_err(|error| format!("{}: {error}", work.display()))?;
    let result = build_in(host, options, &commit, &work);
    if !options.keep_work {
        let _ = fs::remove_dir_all(&work);
    }
    result.map(|snapshot| (snapshot, true))
}

fn build_in(
    host: &dyn Host,
    options: &BuildOptions,
    commit: &str,
    work: &Path,
) -> Result<Snapshot, String> {
    let source = work.join("src");
    archive(&options.checkout, commit, &source)?;
    // A revision from before the Discord package existed keeps its Slack-only snapshot.
    let discord_manifest_path = source.join(DISCORD_MANIFEST_SOURCE);
    let discord_manifest = if discord_manifest_path.is_file() {
        Some(
            fs::read(&discord_manifest_path)
                .map_err(|error| format!("{}: {error}", discord_manifest_path.display()))?,
        )
    } else {
        None
    };
    let mut packages = vec!["-p", "agentctl", "-p", "chat-subscription-slack"];
    if discord_manifest.is_some() {
        packages.extend(["-p", "chat-subscription-discord"]);
    }
    let target = work.join("target");
    // Cargo's progress goes to standard error; standard output stays for the JSON report.
    let progress = io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    let status = Command::new(&options.cargo)
        .current_dir(source.join("rs"))
        .env("CARGO_INCREMENTAL", "0")
        .env("AGENTCTL_SOURCE_COMMIT", commit)
        .env("AGENTCTL_SOURCE_DIRTY", "0")
        .env_remove("AGENTCTL_SOURCE_FP")
        .args(["build", "--release", "--locked", "--manifest-path"])
        .arg(source.join("rs/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .args(&packages)
        .arg("--bins")
        .stdin(Stdio::null())
        .stdout(Stdio::from(progress))
        .status()
        .map_err(|error| format!("cannot run {}: {error}", options.cargo.display()))?;
    if !status.success() {
        return Err(format!("cargo build failed ({status})"));
    }
    let manifest_path = source.join("rs/chat-subscription-slack/manifest.json");
    let slack_manifest = fs::read(&manifest_path)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let cargo_version = Command::new(&options.cargo)
        .arg("--version")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    let committed_at = git(&options.checkout, &["log", "-1", "--format=%ct", commit])
        .ok()
        .and_then(|seconds| seconds.parse::<u64>().ok());
    let description = json!({
        "committed_at": committed_at,
        "checkout": options.checkout,
        "revision": options.revision,
        "cargo": cargo_version,
        "command": format!("cargo build --release --locked {} --bins", packages.join(" ")),
    });
    install_snapshot_locked(
        host,
        &options.root,
        commit,
        &target.join("release"),
        &PluginManifests {
            slack: &slack_manifest,
            discord: discord_manifest.as_deref(),
        },
        &description,
    )
}
