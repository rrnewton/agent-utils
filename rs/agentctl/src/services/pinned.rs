//! `services team-pin`: one registry on the commit its
//! own repository pins (#3109 team-pinned-agentctl, first slice).
//!
//! The committed submodule gitlink decides the version. A mirror or
//! clone may supply the objects, and the shared snapshot cache may
//! already hold the bytes, but neither one chooses what runs. This
//! command proves the gitlink from the superproject's committed
//! tree, builds or reuses the exact snapshot, and, with `--apply`,
//! refreshes only that registry's units on this host before it flips
//! that team's `current` link for command-line use. It never
//! discovers another registry for mutation, never moves the global
//! binary, and never runs a host-wide turnover.
//!
//! Ownership is a marker, `REGISTRY/team-pin.json`, written before
//! the first unit moves. Host-wide turnover reads it in its planning
//! pins and again in the fresh pin check before each unit, so a
//! turnover that read its pins before the marker still leaves a newly pinned
//! registry alone. The marker is not `turnover.pin`: that file also
//! holds watch unit repair, and a pinned team still wants its dead
//! bridge repaired. A turnover binary older than this command does
//! not know the marker, which is why the migration in the services
//! guide moves the turnover executor first, or disables its timer.
//!
//! A bridge's outbound helper is the pinned snapshot's canonical
//! file, never the team's `current` link: the runtime seals its
//! helper at startup and refuses a symlink spelling, and `current`
//! flips after the restart in any case. The census judges only that
//! spelling on the pin, and refresh moves a helper the snapshots
//! own inside the bridge's own transaction.
//!
//! The slice is deliberately narrow about what a snapshot carries:
//! agentctl, its Slack plugin, and the Slack outbound helper. The
//! census names units and overrides outside that boundary instead
//! of calling silence coverage. The issue keeps the full toolset,
//! the bumper, and the global link's removal.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::discover::{self, Kind, OptionTables, Service};
use super::host::Host;
use super::refresh::{self, RefreshOptions};
use super::snapshot::{self, BuildOptions, Snapshot};
use super::unit::UnitText;

/// Schema of `REGISTRY/team-pin.json`.
pub const MARKER_SCHEMA: &str = "agentctl-team-pin/v1";

/// Why turnover and prune leave a marked registry's services alone.
/// One line with no paths, because a turnover notify may carry it.
pub(crate) const TEAM_PIN_REASON: &str = "team-pinned-agentctl: this registry deploys from its committed submodule pin (services team-pin), so host-wide turnover leaves it alone";

/// What one `services team-pin` run does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TeamPinMode {
    /// Read-only census: pin, snapshot, links, units, and drift.
    Status,
    /// Write the ownership marker only, so turnover skips the
    /// registry while its migration window is still being arranged.
    Declare,
    /// Build or reuse the pinned snapshot; touch no unit or link.
    Build,
    /// Build, declare, refresh this registry's units on this host,
    /// and flip the team's `current` only after every unit passes.
    Apply,
}

impl TeamPinMode {
    fn label(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Declare => "declare",
            Self::Build => "build",
            Self::Apply => "apply",
        }
    }
}

/// What `services team-pin` needs.
#[derive(Clone)]
pub struct TeamPinOptions {
    /// The one registry this run may move.
    pub registry: PathBuf,
    /// The services root holding the shared snapshot cache.
    pub root: PathBuf,
    /// The harness repository whose committed tree holds the pin.
    pub superproject: PathBuf,
    /// The submodule carrying this tool, relative to the superproject.
    pub submodule: PathBuf,
    /// Where the pinned objects come from; `None` is the submodule
    /// checkout itself. A bare mirror is the usual answer.
    pub source: Option<PathBuf>,
    /// Status, declare, build, or apply.
    pub mode: TeamPinMode,
    /// Uncovered units the operator named, one by one.
    pub allow_uncovered: Vec<String>,
    /// Where drop-ins for unit-file services go.
    pub drop_in_dir: PathBuf,
    /// The cargo executable, needed only when a snapshot is built.
    pub cargo: Option<PathBuf>,
    /// Parent of the snapshot build's temporary directory.
    pub work_dir: PathBuf,
    /// Keep the build's temporary directory.
    pub keep_work: bool,
    /// How long a restarted service has to pass its health check.
    pub health_timeout: Duration,
    /// Explicit per-unit health timeouts; see `RefreshOptions`.
    pub health_timeouts: BTreeMap<String, Duration>,
    /// How long to wait for a busy headless agent to go idle.
    pub headless_wait: Duration,
    /// Run a daemon-reload where a unit-file move needs one. Off by
    /// default, and such a unit then blocks the `current` flip.
    pub allow_reload: bool,
    /// Restart a service that already runs the pinned snapshot.
    pub force: bool,
    /// Signal flag passed through to the refresh.
    pub interrupted: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// This host's name, for `ConditionHost=`; tests name their own.
    pub hostname: Option<String>,
}

/// One team-pin run's outcome.
pub struct TeamPinReport {
    /// The JSON document, schema `agentctl-services-team-pin/v1`.
    pub document: Value,
    /// The same report as text.
    pub text: String,
    /// 0 converged or done, 74 status drift, 1 refused, blocked, or
    /// a refresh that did not converge, 4 a failed rollback.
    pub exit_code: i32,
}

/// The proved pin: a commit the superproject committed, never a
/// revision somebody resolved by hand.
struct Pin {
    superproject: PathBuf,
    superproject_commit: String,
    /// The branch `HEAD` sits on, or `None` for a detached head.
    /// A detached or unpushed head still deploys: the code proves
    /// the committed gitlink, and publishing it first is the team's
    /// workflow rule, so the report names the state instead.
    branch: Option<String>,
    submodule: String,
    commit: String,
    source: PathBuf,
    /// Ways the checkout disagrees with the committed gitlink. The
    /// census still reports the pin; declare, build, and apply
    /// refuse while any of these stands.
    problems: Vec<String>,
}

/// Where a registry's ownership marker lives.
#[must_use]
pub fn marker_path(registry: &Path) -> PathBuf {
    registry.join("team-pin.json")
}

/// One team's mutable pointers under the shared root:
/// `ROOT/teams/<registry-key>/`, a collection directory of its own.
/// Snapshots stay shared by commit; only the pointers are private.
#[must_use]
pub fn team_dir(root: &Path, registry: &Path) -> PathBuf {
    root.join("teams").join(crate::restore::team_key(registry))
}

fn git(checkout: &Path, args: &[&str]) -> Result<String, String> {
    let output = snapshot::git_command(checkout)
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

fn canonical(path: &Path, what: &str) -> Result<PathBuf, String> {
    fs::canonicalize(path).map_err(|error| format!("{what} {}: {error}", path.display()))
}

/// Read and validate the marker. Absent is `None`; anything present
/// that cannot be proved is an error, because the readers are
/// turnover and prune, and both must fail closed on a marker they
/// cannot understand rather than move or delete under it. The shared
/// checked reader judges the file it opened (#3437 review), so a
/// marker swapped for a pipe after a stat can't hang the run that
/// stat meant to protect, and a dangling link isn't absence.
pub(crate) fn read_marker(registry: &Path) -> Result<Option<Value>, String> {
    let path = marker_path(registry);
    let bytes = match crate::subagents::read_regular_file(&path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error) => {
            return Err(format!(
                "team pin {} cannot be read: {error}",
                path.display()
            ))
        }
    };
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("team pin {} is not JSON: {error}", path.display()))?;
    let proved = document["schema"] == MARKER_SCHEMA
        && document["superproject"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
        && document["submodule"]
            .as_str()
            .is_some_and(|value| !value.is_empty());
    if !proved {
        return Err(format!(
            "team pin {} does not hold schema {MARKER_SCHEMA} with a superproject and a submodule; fix it or remove it",
            path.display()
        ));
    }
    Ok(Some(document))
}

/// The marker as a pin reason for turnover and prune.
pub(crate) fn marker_reason(registry: &Path) -> Result<Option<String>, String> {
    Ok(read_marker(registry)?.map(|_| TEAM_PIN_REASON.to_owned()))
}

fn marker_matches(marker: &Value, pin: &Pin) -> bool {
    marker["superproject"].as_str() == Some(pin.superproject.to_string_lossy().as_ref())
        && marker["submodule"].as_str() == Some(pin.submodule.as_str())
}

/// Prove the pin. The gitlink comes from `HEAD`'s tree; the index
/// and the working tree may only disagree as named problems, and
/// the object source must be the repository it claims to be, since
/// an uninitialised submodule directory would otherwise resolve as
/// the superproject around it.
fn read_pin(options: &TeamPinOptions) -> Result<Pin, String> {
    let mut parts: Vec<String> = Vec::new();
    for component in options.submodule.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or("--submodule is not valid UTF-8")?
                    .to_owned(),
            ),
            _ => {
                return Err(
                    "--submodule must be a plain relative path inside the superproject, such as tools/agent-utils"
                        .to_owned(),
                )
            }
        }
    }
    if parts.is_empty() {
        return Err("--submodule must name the submodule, such as tools/agent-utils".to_owned());
    }
    let submodule = parts.join("/");
    let superproject = canonical(&options.superproject, "superproject")?;
    let toplevel = git(&superproject, &["rev-parse", "--show-toplevel"])?;
    if canonical(Path::new(&toplevel), "superproject top level")? != superproject {
        return Err(format!(
            "--superproject {} is inside the repository at {toplevel}; name that repository",
            superproject.display()
        ));
    }
    let superproject_commit = snapshot::resolve_commit(&superproject, "HEAD")?;
    let tree = git(
        &superproject,
        &[
            "ls-tree",
            "--full-tree",
            "--abbrev=40",
            "HEAD",
            "--",
            &submodule,
        ],
    )?;
    let fields: Vec<&str> = tree
        .split_once('\t')
        .map(|(head, _)| head.split_whitespace().collect())
        .unwrap_or_default();
    if fields.len() != 3 || fields[0] != "160000" || fields[1] != "commit" {
        return Err(format!(
            "{} at HEAD holds no submodule gitlink at {submodule} (git ls-tree said {:?}); add the submodule and commit it first",
            superproject.display(),
            tree
        ));
    }
    let commit = fields[2].to_ascii_lowercase();
    if commit.len() != 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("the gitlink at {submodule} names {commit:?}"));
    }
    let mut problems = Vec::new();
    let index = git(
        &superproject,
        &["ls-files", "-s", "--abbrev=40", "--", &submodule],
    )?;
    let index_fields: Vec<&str> = index
        .split_once('\t')
        .map(|(head, _)| head.split_whitespace().collect())
        .unwrap_or_default();
    if index_fields.len() != 3
        || index_fields[0] != "160000"
        || index_fields[1] != commit
        || index_fields[2] != "0"
    {
        problems.push(format!(
            "the index does not hold the committed gitlink {commit} at {submodule} (git ls-files said {index:?}); commit or unstage the pin move first"
        ));
    }
    // The flags own the answer: submodule.<name>.ignore=all and
    // diff.ignoreSubmodules=all otherwise hide a moved submodule
    // head and dirty or untracked content from this proof.
    let status = git(
        &superproject,
        &[
            "status",
            "--porcelain=v1",
            "--ignore-submodules=none",
            "--untracked-files=all",
            "--",
            &submodule,
        ],
    )?;
    if !status.is_empty() {
        problems.push(format!(
            "the submodule checkout disagrees with the committed gitlink ({}); initialise it at the pin or put its changes away first",
            status.lines().collect::<Vec<_>>().join("; ")
        ));
    }
    let source = match &options.source {
        Some(source) => canonical(source, "object source")?,
        None => canonical(&superproject.join(&submodule), "submodule checkout")?,
    };
    if git(&source, &["rev-parse", "--is-bare-repository"])? == "true" {
        let git_dir = git(&source, &["rev-parse", "--absolute-git-dir"])?;
        if canonical(Path::new(&git_dir), "object source")? != source {
            return Err(format!(
                "object source {} is inside the bare repository at {git_dir}",
                source.display()
            ));
        }
    } else {
        let toplevel = git(&source, &["rev-parse", "--show-toplevel"])?;
        if canonical(Path::new(&toplevel), "object source")? != source {
            return Err(format!(
                "object source {} is not a checkout of its own (git resolves it as {toplevel}); initialise the submodule or pass --from a mirror or clone",
                source.display()
            ));
        }
    }
    if snapshot::resolve_commit(&source, &commit)? != commit {
        return Err(format!(
            "object source {} does not hold the pinned commit {commit}",
            source.display()
        ));
    }
    let branch = git(
        &superproject,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .ok()
    .filter(|branch| !branch.is_empty());
    Ok(Pin {
        superproject,
        superproject_commit,
        branch,
        submodule,
        commit,
        source,
        problems,
    })
}

/// A wildcard match with `*` and `?`, as `ConditionHost=` values
/// use them. Byte-wise and case-sensitive, as fnmatch is by default.
fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = p;
            mark = t;
            p += 1;
        } else if star != usize::MAX {
            p = star + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// Whether one kind of host line lets a unit run here. No line
/// means every host, and every line must pass, so a unit directory
/// shared across hosts cannot hand this run another host's restore
/// oneshot. A triggering (`|`) line, a machine or boot ID (plain
/// or UUID-shaped), or a name this cannot read is an error rather
/// than a guess: the census names the unit unjudgeable and an
/// apply stops before anything moves.
fn host_values_match(label: &str, values: &[&str], hostname: Option<&str>) -> Result<bool, String> {
    if values.is_empty() {
        return Ok(true);
    }
    let hostname = hostname
        .ok_or_else(|| format!("this host's name cannot be read, so {label} cannot be judged"))?;
    for value in values {
        if value.starts_with('|') {
            return Err(format!(
                "{label}={value} is a triggering condition this run does not judge"
            ));
        }
        let (negated, pattern) = match value.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, *value),
        };
        if pattern.is_empty()
            || !pattern
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-*?".contains(&byte))
        {
            return Err(format!("{label}={value} cannot be read as a host name"));
        }
        let compact: String = pattern.chars().filter(|c| *c != '-').collect();
        let uuid = pattern.len() == 36
            && [8, 13, 18, 23]
                .iter()
                .all(|at| pattern.as_bytes()[*at] == b'-');
        if compact.len() == 32
            && compact.bytes().all(|byte| byte.is_ascii_hexdigit())
            && (pattern.len() == 32 || uuid)
        {
            return Err(format!(
                "{label}={value} names a machine ID this run does not judge"
            ));
        }
        if glob_matches(pattern.as_bytes(), hostname.as_bytes()) == negated {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
fn condition_host_matches(values: &[&str], hostname: Option<&str>) -> Result<bool, String> {
    host_values_match("ConditionHost", values, hostname)
}

/// A unit's `ConditionHost=` and `AssertHost=` lines, with
/// systemd's reset: an empty condition of any kind clears every
/// condition before it, and an empty assertion clears every
/// assertion, so a drop-in that resets the list is judged as the
/// manager judges it.
fn host_lines(parsed: &UnitText) -> (Vec<&str>, Vec<&str>) {
    let mut conditions = Vec::new();
    let mut asserts = Vec::new();
    for assignment in parsed
        .assignments
        .iter()
        .filter(|assignment| assignment.section == "Unit")
    {
        if assignment.key.starts_with("Condition") {
            if assignment.value.is_empty() {
                conditions.clear();
            } else if assignment.key == "ConditionHost" {
                conditions.push(assignment.value.as_str());
            }
        } else if assignment.key.starts_with("Assert") {
            if assignment.value.is_empty() {
                asserts.clear();
            } else if assignment.key == "AssertHost" {
                asserts.push(assignment.value.as_str());
            }
        }
    }
    (conditions, asserts)
}

/// Whether a parsed unit may run on this host. `AssertHost=`
/// counts exactly as `ConditionHost=` does here: the manager
/// fails the job instead of skipping it, but either way this
/// host must not rewrite another host's unit (#3109).
fn host_matches(parsed: &UnitText, hostname: Option<&str>) -> Result<bool, String> {
    let (conditions, asserts) = host_lines(parsed);
    Ok(host_values_match("ConditionHost", &conditions, hostname)?
        && host_values_match("AssertHost", &asserts, hostname)?)
}

/// [`host_matches`] for a unit only its name is known for, such as
/// an unknown or unreadable candidate. A definition that cannot
/// be read is unjudgeable, never this host's by default.
fn unit_host_matches(host: &dyn Host, unit: &str, hostname: Option<&str>) -> Result<bool, String> {
    let text = host.cat(unit).map_err(|error| {
        format!(
            "its unit definition cannot be read, so its host condition cannot be judged: {error}"
        )
    })?;
    host_matches(&UnitText::parse(&text), hostname)
}

/// Whether `text` names `path` itself, not a longer path that starts
/// with it. Unit `ExecStart` properties are the only text searched,
/// so no process command line is ever read.
fn names_path(text: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let path_char = |byte: u8| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte);
    text.match_indices(path).any(|(at, _)| {
        let before_ok = at == 0 || !path_char(bytes[at - 1]);
        let after = at + path.len();
        // A slash after it is a path under the registry, which still
        // names the registry; a name character is a different path.
        let after_ok = after >= bytes.len()
            || !(bytes[after].is_ascii_alphanumeric() || b"._-".contains(&bytes[after]));
        before_ok && after_ok
    })
}

fn unit_name(name: &str) -> String {
    if name.ends_with(".service") {
        name.to_owned()
    } else {
        format!("{name}.service")
    }
}

/// The commit a team link points at, proved: the link is a
/// symbolic link to a healthy snapshot of this root, or it is an
/// error naming what stands there instead. A real directory
/// holding a `snapshot.json`, a dangling link, a snapshot of
/// another root, and a truncated snapshot all used to read as a
/// commit or as nothing, and a flip onto any of them fails only
/// after units have moved (#3109).
pub(crate) fn team_link(
    host: &dyn Host,
    root: &Path,
    link: &Path,
    name: &str,
) -> Result<Option<String>, String> {
    match fs::symlink_metadata(link) {
        Ok(metadata) if metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(format!(
                "the team {name} {} is not a symbolic link; move it aside so the deploy can point it at a snapshot",
                link.display()
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "the team {name} link {} cannot be read: {error}",
                link.display()
            ))
        }
    }
    let target = fs::canonicalize(link).map_err(|error| {
        format!(
            "the team {name} link {} does not resolve ({error}); point it at a snapshot of this root or remove it",
            link.display()
        )
    })?;
    let Some(snapshot) = snapshot::read(&target) else {
        return Err(format!(
            "the team {name} link {} points at {}, which holds no readable snapshot; point it at one or remove it",
            link.display(),
            target.display()
        ));
    };
    let expected = snapshot::snapshots_dir(root).join(&snapshot.commit[..12]);
    if !refresh::same_file(&target, &expected) {
        return Err(format!(
            "the team {name} link {} points at {}, outside this root's snapshots; point it at {} or remove it",
            link.display(),
            target.display(),
            expected.display()
        ));
    }
    snapshot::prove(host, &snapshot).map_err(|error| {
        format!(
            "the team {name} link {} is not healthy: {error}",
            link.display()
        )
    })?;
    Ok(Some(snapshot.commit))
}

fn link_commit(host: &dyn Host, root: &Path, link: &Path, name: &str) -> Option<String> {
    team_link(host, root, link, name).ok().flatten()
}

/// What stands where the deploy must write, judged before any unit
/// moves: the team directory and its deploy records are
/// directories or can be made in a writable parent, and both links
/// are proved. The census only reads, so writability is the mode
/// bits; an apply also makes the directories under the lock, and a
/// flip that still fails keeps its report (#3109).
fn team_directory_blockers(host: &dyn Host, options: &TeamPinOptions, team: &Path) -> Vec<String> {
    let mut blockers = Vec::new();
    for (path, what) in [
        (options.root.clone(), "services root"),
        (options.root.join("teams"), "teams directory"),
        (team.to_path_buf(), "team directory"),
        (team.join("deploys"), "deploy records directory"),
    ] {
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => blockers.push(format!("the {what} {} is not a directory", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => blockers.push(format!(
                "the {what} {} cannot be read: {error}",
                path.display()
            )),
        }
    }
    let writable = |path: &Path, what: &str, blockers: &mut Vec<String>| {
        if fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_dir() && metadata.permissions().mode() & 0o222 == 0)
        {
            blockers.push(format!(
                "the {what} {} is not writable, so the deploy could not flip current or write its record there",
                path.display()
            ));
        }
    };
    if team.is_dir() {
        writable(team, "team directory", &mut blockers);
        writable(
            &team.join("deploys"),
            "deploy records directory",
            &mut blockers,
        );
    } else if let Some(ancestor) = team.ancestors().skip(1).find(|ancestor| ancestor.is_dir()) {
        writable(
            ancestor,
            "directory the team directory goes in",
            &mut blockers,
        );
    }
    for name in ["current", "previous"] {
        if let Err(error) = team_link(host, &options.root, &team.join(name), name) {
            blockers.push(error);
        }
    }
    blockers
}

/// What the census found. `services` is the exact refresh scope;
/// everything else is named with the reason it is not in it.
#[derive(Default)]
struct Census {
    services: Vec<Service>,
    services_on_pin: usize,
    units: Vec<Value>,
    other_host: Vec<Value>,
    uncovered: Vec<Value>,
    blockers: Vec<String>,
    notes: Vec<String>,
    /// In-scope bridges whose snapshot-owned helper an apply moves,
    /// by unit name. Empty when the snapshot is not built yet,
    /// because no canonical target stands there to prove.
    outbound_moves: BTreeMap<String, refresh::OutboundMove>,
    /// In-scope bridges whose helper is the snapshots' to move and
    /// is not the pinned file yet. Convergence waits for these even
    /// when every unit runs the pin, because the running bridge
    /// sealed whatever helper it started from.
    outbound_drift: Vec<String>,
}

impl Census {
    fn uncover(&mut self, allowed: &[String], unit: &str, category: &str, detail: String) {
        let named = allowed.iter().any(|allow| allow == unit);
        if !named {
            self.blockers.push(format!(
                "{unit}: {detail}; fix it, or name it with --allow-uncovered {unit} if this team accepts it outside the pin"
            ));
        }
        self.uncovered.push(json!({
            "unit": unit,
            "category": category,
            "detail": detail,
            "allowed": named,
        }));
    }

    /// An uncovered unit no `--allow-uncovered` can accept, such as
    /// one whose host condition cannot be judged: naming it would
    /// be guessing which host owns it.
    fn uncover_hard(&mut self, unit: &str, category: &str, detail: String) {
        self.blockers.push(format!("{unit}: {detail}"));
        self.uncovered.push(json!({
            "unit": unit,
            "category": category,
            "detail": detail,
            "allowed": false,
        }));
    }
}

/// Whether a helper spelling is the services snapshots' to move
/// (#3109): a snapshot's own helper under this root, this team's
/// `current` or `previous` link, this unit's services link, or any
/// spelling that resolves to a snapshot helper. The census reads
/// the spelling as well as the resolution, because a pruned old
/// snapshot resolves to nothing and its bridge still needs its
/// helper repaired before it can restart. Another team's link, a
/// content-addressed copy, and an operator's own helper are not
/// this deploy's, and an apply never rewrites them.
fn managed_outbound(root: &Path, team: &Path, unit: &str, helper: &Path) -> bool {
    let mut bases = vec![discover::normalize(root)];
    if let Ok(canonical) = fs::canonicalize(root) {
        if !bases.contains(&canonical) {
            bases.push(canonical);
        }
    }
    let mut candidates = vec![discover::normalize(helper)];
    if let Ok(canonical) = fs::canonicalize(helper) {
        if !candidates.contains(&canonical) {
            candidates.push(canonical);
        }
    }
    let key = team.file_name().and_then(|name| name.to_str());
    for base in &bases {
        for candidate in &candidates {
            let Ok(relative) = candidate.strip_prefix(base) else {
                continue;
            };
            let parts: Vec<&str> = relative
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => part.to_str(),
                    _ => None,
                })
                .collect();
            if parts.len() != relative.components().count() {
                continue;
            }
            let managed = match parts.as_slice() {
                ["snapshots", commit, "bin", "agentctl-slack-outbound"] => {
                    commit.len() == 12 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
                }
                ["teams", owner, "current" | "previous", "bin", "agentctl-slack-outbound"] => {
                    Some(*owner) == key
                }
                ["links", name, "bin", "agentctl-slack-outbound"] => *name == unit,
                _ => false,
            };
            if managed {
                return true;
            }
        }
    }
    false
}

/// The pinned snapshot's helper as `bridge.json` must spell it:
/// canonical, a real file the bridge runtime accepts, and really
/// under this root's snapshots. A root reached through a symlink
/// still yields the canonical spelling, while a snapshot directory
/// linked elsewhere blocks by name instead of handing a bridge a
/// helper prune does not own.
fn pinned_outbound(root: &Path, pin: &Pin) -> Result<PathBuf, String> {
    let expected = snapshot::snapshots_dir(root)
        .join(&pin.commit[..12])
        .join(snapshot::OUTBOUND);
    let canonical = super::canonical_outbound_helper(&expected)?;
    let own = fs::canonicalize(root)
        .map_err(|error| format!("services root {}: {error}", root.display()))?
        .join("snapshots")
        .join(&pin.commit[..12])
        .join(snapshot::OUTBOUND);
    if canonical != own {
        return Err(format!(
            "the pinned snapshot's outbound helper {} resolves to {}, outside this root's snapshots; rebuild the snapshot as a real directory",
            expected.display(),
            canonical.display()
        ));
    }
    if canonical.to_str().is_none() {
        return Err(format!(
            "the pinned snapshot's outbound helper {} is not valid UTF-8, so bridge.json cannot name it",
            canonical.display()
        ));
    }
    Ok(canonical)
}

/// One bridge's helper, judged against the pin.
#[derive(Default)]
struct OutboundJudgement {
    /// `None` when the bridge configures no helper.
    on_pin: Option<bool>,
    /// The snapshots own it and it is not the pinned file yet.
    managed_drift: bool,
    /// The move an apply makes, when the target stands proved.
    planned: Option<refresh::OutboundMove>,
    /// The canonical pinned helper, when the snapshot proves one.
    target: Option<PathBuf>,
    /// Drift the operator must fix or accept by name.
    uncovered: Option<String>,
    /// A pinned helper that cannot be proved: no flag accepts it.
    blocker: Option<String>,
}

/// Judge one helper (#3109). Only the canonical pinned file, spelled
/// exactly, is on the pin. That strictness is the runtime's, not a
/// taste: `chat run` seals its helper at startup and refuses a path
/// with a symlink anywhere in it, so a census that accepted the
/// team's `current` link called a bridge converged that could not
/// restart, and `current` flips after the bridge restarts in any
/// case, so the link would have loaded the old helper even where the
/// runtime allowed it. A snapshot-owned spelling is drift an apply
/// repairs with the bridge's own restart; anything else stays the
/// operator's and blocks by name.
fn judge_outbound(
    options: &TeamPinOptions,
    team: &Path,
    service: &Service,
    pin: &Pin,
    snapshot: Option<&Snapshot>,
    command: Option<&super::OutboundCommand>,
    error: Option<&str>,
) -> OutboundJudgement {
    if let Some(error) = error {
        return OutboundJudgement {
            on_pin: Some(false),
            uncovered: Some(format!(
                "its outbound helper cannot be proved: {error}; fix bridge.json, because an unreadable one is not a bridge with no outbound helper"
            )),
            ..OutboundJudgement::default()
        };
    }
    let Some(command) = command else {
        return OutboundJudgement::default();
    };
    let helper = &command.executable;
    // No snapshot, or one that did not prove: the census already
    // names that, and no canonical target stands there to write.
    let target = snapshot.map(|_| pinned_outbound(&options.root, pin));
    let proved = match &target {
        Some(Ok(target)) => Some(target.clone()),
        _ => None,
    };
    if proved.as_deref() == Some(helper.as_path()) {
        return OutboundJudgement {
            on_pin: Some(true),
            target: proved,
            ..OutboundJudgement::default()
        };
    }
    if managed_outbound(&options.root, team, &service.unit, helper) {
        let mut judgement = OutboundJudgement {
            on_pin: Some(false),
            managed_drift: true,
            target: proved.clone(),
            ..OutboundJudgement::default()
        };
        match (target, service.bridge_state.clone()) {
            (Some(Ok(new)), Some(bridge_state)) => {
                // A standing gap retry or boundary acceptance pins
                // bridge.json by digest. Rewriting the helper would
                // break that authority, and no rollback could give
                // the bytes back, so the operator resolves it first.
                match crate::chat_runtime::BridgeState::configuration_authority(&bridge_state) {
                    Ok(None) => {}
                    Ok(Some(authority)) => {
                        judgement.blocker = Some(format!(
                            "{authority} pins bridge.json by digest, so this deploy will not rewrite its outbound helper; resolve it, then run the deploy again"
                        ));
                        return judgement;
                    }
                    Err(error) => {
                        judgement.blocker = Some(format!(
                            "whether bridge.json is pinned by digest cannot be proved: {error}; the helper was not moved"
                        ));
                        return judgement;
                    }
                }
                judgement.planned = Some(refresh::OutboundMove {
                    bridge_state,
                    old: helper.clone(),
                    // The old spelling may be the current link or a
                    // pruned snapshot. A rollback names the real
                    // file it resolved to at the census, before any
                    // link swaps, and keeps the pinned helper when
                    // nothing old still proves.
                    rollback: super::canonical_outbound_helper(helper)
                        .ok()
                        .filter(|path| path.to_str().is_some())
                        .unwrap_or_else(|| new.clone()),
                    new,
                });
            }
            (Some(Err(error)), _) => judgement.blocker = Some(error),
            (Some(Ok(_)), None) => {
                judgement.blocker = Some(
                    "its outbound helper cannot be moved, because its bridge state is unknown"
                        .to_owned(),
                );
            }
            (None, _) => {}
        }
        return judgement;
    }
    let fix = match &target {
        Some(Ok(target)) => format!(
            "point bridge.json at {} in a bridge window, and later pins carry it from there",
            target.display()
        ),
        Some(Err(error)) => format!("the pinned helper cannot be proved either: {error}"),
        None => "build the pinned snapshot first, then run the census again for the canonical path to point bridge.json at".to_owned(),
    };
    OutboundJudgement {
        on_pin: Some(false),
        target: proved,
        uncovered: Some(format!(
            "its outbound helper is {}, which the services snapshots do not own, so this deploy will not rewrite it; {fix}",
            helper.display()
        )),
        ..OutboundJudgement::default()
    }
}

/// Discover and classify this registry's units on this host.
///
/// Discovery is host-wide, because the standard `restore-teams`
/// unit names no registry and a registry-filtered census cannot
/// see it at all (#3109); its teams are proved from its teams file
/// instead. The refresh scope is then the known service kinds
/// whose registry is this one and whose host lines pass here:
/// active bridges, watchers, the watch, and headless wrappers,
/// plus a restore oneshot in any state, because its next boot is
/// the point. A `restore-teams` oneshot that restores this team,
/// or whose teams cannot be proved, is never in scope and blocks
/// by name, since one team must not choose the binary that
/// restores every team. Inactive long-running units, unreadable
/// units, a bridge whose outbound helper the snapshots do not own
/// (an unreadable `bridge.json` included), and any other service
/// whose `ExecStart` names this registry and agentctl are
/// uncovered: blockers until the operator names each one. A helper
/// the snapshots do own is neither: only the pinned snapshot's
/// canonical file counts as on the pin, and an apply moves any
/// other snapshot-owned spelling with the bridge's own restart, so
/// status reports it as drift the apply will repair rather than
/// calling a `current` link converged. Every candidate is
/// host-judged first, known, unknown, and unreadable alike, so
/// another host's unit neither moves here nor blocks here, and an
/// unjudgeable one blocks explicitly. That last census reads unit
/// definitions only, and only an absolute registry spelling, so
/// it names candidates rather than proving none exist.
///
/// "On the pin" judges the running process as well as the
/// definition. A daemon whose link was swapped before a crash
/// stopped its restart still runs the old binary, and calling it
/// current would make every rerun a false convergence claim. A
/// bridge's process must also carry the definition's plugin home,
/// because a drop-in edit plus a reload can leave the executable
/// on the pin while the process still starts the old plugin.
fn census(
    host: &dyn Host,
    tables: &dyn OptionTables,
    options: &TeamPinOptions,
    pin: &Pin,
    snapshot: Option<&Snapshot>,
) -> Result<Census, String> {
    let allowed: Vec<String> = options
        .allow_uncovered
        .iter()
        .map(|name| unit_name(name))
        .collect();
    let team = team_dir(&options.root, &options.registry);
    let mut census = Census::default();
    census
        .blockers
        .extend(team_directory_blockers(host, options, &team));
    let ours = discover::registry_identity(&options.registry);
    let (services, unreadable) = discover::discover_all(host, tables)?;
    let mut seen: Vec<String> = Vec::new();
    for service in services {
        seen.push(service.unit.clone());
        // A cross-team restore is judged by the teams it restores,
        // proved now; every other kind by its own registry.
        let restore_teams = service
            .restore_teams
            .as_ref()
            .map(|unit| unit.registries(host));
        match &restore_teams {
            Some(Ok(registries))
                if !registries
                    .iter()
                    .any(|registry| discover::registry_identity(registry) == ours) =>
            {
                continue;
            }
            Some(_) => {}
            None if discover::registry_identity(&service.registry) != ours => continue,
            None => {}
        }
        let (conditions, asserts) = host_lines(&service.parsed);
        let (outbound, outbound_error) = if service.kind == Kind::Bridge {
            match super::outbound_state(host, &service) {
                super::Outbound::Helper(command) => (Some(command), None),
                super::Outbound::Absent => (None, None),
                super::Outbound::Unreadable(error) => (None, Some(error)),
            }
        } else {
            (None, None)
        };
        let judgement = judge_outbound(
            options,
            &team,
            &service,
            pin,
            snapshot,
            outbound.as_ref(),
            outbound_error.as_deref(),
        );
        let warm_socket = outbound
            .as_ref()
            .and_then(|command| command.warm_socket().map(str::to_owned));
        let definition_home = service.run_plugin_home();
        let definition_on_pin = snapshot.is_some_and(|snapshot| {
            refresh::same_file(&service.run_binary(), &snapshot.agentctl())
                && (service.kind != Kind::Bridge
                    || definition_home
                        .as_ref()
                        .is_some_and(|home| refresh::same_file(home, &snapshot.home())))
        });
        let running = super::running_process(host, &service);
        let running_binary = running.as_ref().ok().cloned().flatten().map(|(_, exe)| exe);
        // #3109: a bridge's plugin home is process state too. The
        // definition already requires that home to be the
        // snapshot's, so comparing the process with the
        // definition's resolved home is what proves the running
        // bridge starts the pinned plugin rather than the one a
        // drop-in edit left behind. An unreadable environment
        // leaves the process unproved, which blocks below by name.
        let (running_home, plugin_error) = match &running {
            Ok(Some((pid, _))) => match super::running_plugin_home(host, &service, *pid) {
                Some(Ok(home)) if definition_home.is_none() => (
                    Some(home),
                    Some(
                        "its definition names no plugin home, so what the process runs cannot be judged against it"
                            .to_owned(),
                    ),
                ),
                Some(Ok(home)) => (Some(home), None),
                Some(Err(error)) => (None, Some(error)),
                None => (None, None),
            },
            _ => (None, None),
        };
        let plugin_matches = match (&running_home, &definition_home) {
            (Some(running), Some(definition)) => Some(refresh::same_file(running, definition)),
            _ => None,
        };
        let needs_process = matches!(service.state.active_state.as_str(), "active" | "reloading")
            || service.state.main_pid.is_some();
        let process_on_pin = match &running {
            Ok(Some(_)) if plugin_error.is_some() => None,
            Ok(Some((_, exe))) => Some(
                !exe.to_string_lossy().ends_with(" (deleted)")
                    && snapshot
                        .is_some_and(|snapshot| refresh::same_file(exe, &snapshot.agentctl()))
                    && plugin_matches.unwrap_or(true),
            ),
            _ => None,
        };
        let on_pin = definition_on_pin && (!needs_process || process_on_pin == Some(true));
        // An unproved plugin home is a blocker only for a current
        // claim: the definition and the executable already on
        // the pin, with nothing left to move. When a move is
        // already due it sets `AGENTCTL_HOME` itself, so refresh
        // judges the old process and the final census proves the
        // new one; status still isn't converged, because the
        // unit isn't on the pin and its row names the error. A
        // missing or unreadable process isn't this case and
        // still blocks below.
        let plugin_move_due = plugin_error.is_some()
            && snapshot.is_some_and(|snapshot| match &running {
                Ok(Some((_, exe))) => {
                    !definition_on_pin
                        || exe.to_string_lossy().ends_with(" (deleted)")
                        || !refresh::same_file(exe, &snapshot.agentctl())
                        // A helper move restarts the bridge too, so
                        // it is a move already due on the same terms.
                        || judgement.planned.is_some()
                }
                _ => false,
            });
        let wrkslots = service.env("AGENTCTL_WRKSLOTS_BIN").map(str::to_owned);
        if let Some(path) = &wrkslots {
            census.notes.push(format!(
                "{} sets AGENTCTL_WRKSLOTS_BIN={path}; the snapshot does not carry wrkslots, so that call stays outside the pin",
                service.unit
            ));
        }
        let row = json!({
            "unit": service.unit,
            "kind": service.kind.label(),
            "subcommand": service.subcommand,
            "active_state": service.state.active_state,
            "transient": service.state.transient,
            "binary": service.binary,
            "definition_commit": host.binary_commit(&service.binary),
            "running_binary": running_binary.clone(),
            "running_commit": running_binary
                .filter(|exe| !exe.to_string_lossy().ends_with(" (deleted)"))
                .and_then(|exe| host.binary_commit(&exe)),
            "process_error": running.as_ref().err(),
            "definition_plugin_home": definition_home,
            "running_plugin_home": running_home,
            "plugin_home_matches": plugin_matches,
            "plugin_home_error": plugin_error.clone(),
            "definition_on_pin": definition_on_pin,
            "process_on_pin": process_on_pin,
            "on_pin": on_pin,
            "condition_host": conditions,
            "assert_host": asserts,
            "outbound_helper": outbound.as_ref().map(|command| command.executable.clone()),
            "outbound_error": outbound_error.clone(),
            "outbound_on_pin": judgement.on_pin,
            "outbound_managed_drift": judgement.managed_drift,
            "outbound_target": judgement.target.clone(),
            "outbound_warm_socket": warm_socket.clone(),
            "wrkslots_bin": wrkslots,
            "restore_teams": restore_teams.as_ref().map(|proved| match proved {
                Ok(registries) => json!({"registries": registries, "error": Value::Null}),
                Err(error) => json!({"registries": Value::Null, "error": error}),
            }),
        });
        match host_matches(&service.parsed, options.hostname.as_deref()) {
            Err(error) => {
                census.blockers.push(format!("{}: {error}", service.unit));
                census.units.push(row);
                continue;
            }
            Ok(false) => {
                census.other_host.push(row);
                continue;
            }
            Ok(true) => {}
        }
        census.units.push(row);
        if let Some(proved) = &restore_teams {
            let detail = match proved {
                Ok(registries) => format!(
                    "it restores {} at boot, this team included, so one team's pin never moves it",
                    registries
                        .iter()
                        .map(|registry| registry.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Err(error) => format!(
                    "it restores every team its command names, but those teams cannot be proved: {error}"
                ),
            };
            census.uncover(&allowed, &service.unit, "cross-team", detail);
            continue;
        }
        if !matches!(service.state.active_state.as_str(), "active" | "reloading")
            && service.kind != Kind::Restore
        {
            census.uncover(
                &allowed,
                &service.unit,
                "inactive",
                format!(
                    "the unit is {}, and refresh cannot prove an inactive long-running unit on the pin",
                    service.state.active_state
                ),
            );
            continue;
        }
        if let Some(detail) = judgement.uncovered {
            census.uncover(&allowed, &service.unit, "outbound-drift", detail);
        }
        if let Some(blocker) = judgement.blocker {
            census.blockers.push(format!("{}: {blocker}", service.unit));
        }
        if judgement.managed_drift {
            census.outbound_drift.push(service.unit.clone());
            census.notes.push(match &judgement.target {
                Some(target) => format!(
                    "{} outbound helper {} is not the pinned {}; an apply moves it with the bridge's restart, because the bridge seals its helper at startup and refuses a symlink spelling",
                    service.unit,
                    outbound
                        .as_ref()
                        .map_or_else(String::new, |command| command.executable.display().to_string()),
                    target.display()
                ),
                None => format!(
                    "{} outbound helper {} is the snapshots' to move, and the pinned snapshot is not built yet; an apply builds it, then moves the helper with the bridge's restart",
                    service.unit,
                    outbound
                        .as_ref()
                        .map_or_else(String::new, |command| command.executable.display().to_string())
                ),
            });
            if let Some(planned) = judgement.planned {
                census.outbound_moves.insert(service.unit.clone(), planned);
            }
        }
        if let Some(socket) = &warm_socket {
            // The worker is its own unit running the same executable
            // with --role=warm-worker. No refresh kind owns it, so
            // naming it is the whole honesty available here: a new
            // helper falls back to its own client run where the
            // worker's protocol differs, and the worker stays on
            // whatever commit its unit names.
            census.notes.push(format!(
                "{} names warm socket {socket}; the warm worker behind it is its own unit and stays outside the pin, so move it to the pinned helper by hand",
                service.unit
            ));
        }
        if needs_process && process_on_pin.is_none() && !plugin_move_due {
            census.blockers.push(format!(
                "{}: the unit is {}, but {}; it cannot count as running the pin",
                service.unit,
                service.state.active_state,
                match &running {
                    Err(error) => error.clone(),
                    _ => plugin_error
                        .clone()
                        .unwrap_or_else(|| "systemd reports no main process".to_owned()),
                }
            ));
        }
        if on_pin {
            census.services_on_pin += 1;
        }
        census.services.push(service);
    }
    for (unit, error) in &unreadable {
        seen.push(unit.clone());
        let detail =
            format!("it runs agentctl but cannot be read, so its registry is unproved: {error}");
        match unit_host_matches(host, unit, options.hostname.as_deref()) {
            Ok(false) => census
                .other_host
                .push(json!({"unit": unit, "kind": "unreadable", "detail": detail})),
            Ok(true) => census.uncover(&allowed, unit, "unreadable", detail),
            Err(host_error) => {
                census.uncover_hard(unit, "unreadable", format!("{detail}; {host_error}"))
            }
        }
    }
    let registry = options.registry.to_string_lossy().into_owned();
    let canonical_registry = ours.to_string_lossy().into_owned();
    let units = host.service_units()?;
    for state in host.show(&units)? {
        if seen.contains(&state.id) || !state.exec_start.contains("agentctl") {
            continue;
        }
        if names_path(&state.exec_start, &registry)
            || names_path(&state.exec_start, &canonical_registry)
        {
            let detail = format!(
                "its ExecStart names this registry and agentctl, but it is no service kind refresh knows ({}); a scheduled turnover or team-pin oneshot, a shepherd, and tick delivery all land here",
                state.active_state
            );
            match unit_host_matches(host, &state.id, options.hostname.as_deref()) {
                Ok(false) => census
                    .other_host
                    .push(json!({"unit": state.id, "kind": "unknown-service", "detail": detail})),
                Ok(true) => census.uncover(&allowed, &state.id, "unknown-service", detail),
                Err(host_error) => census.uncover_hard(
                    &state.id,
                    "unknown-service",
                    format!("{detail}; {host_error}"),
                ),
            }
        }
    }
    for allow in &allowed {
        if !census
            .uncovered
            .iter()
            .any(|row| row["unit"].as_str() == Some(allow.as_str()))
        {
            census.notes.push(format!(
                "--allow-uncovered {allow} named nothing uncovered in this census"
            ));
        }
    }
    Ok(census)
}

fn private_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Write the marker when it is absent. It records where the pin is
/// read from, never a commit: the gitlink stays the only version,
/// so a marker can never go stale against it.
fn declare(options: &TeamPinOptions, pin: &Pin, host: &dyn Host) -> Result<bool, String> {
    if let Some(marker) = read_marker(&options.registry)? {
        if !marker_matches(&marker, pin) {
            return Err(format!(
                "the marker {} declares another superproject or submodule",
                marker_path(&options.registry).display()
            ));
        }
        return Ok(false);
    }
    let path = marker_path(&options.registry);
    let seconds = host
        .now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let document = json!({
        "schema": MARKER_SCHEMA,
        "superproject": pin.superproject,
        "submodule": pin.submodule,
        "declared_at_utc": super::utc(seconds),
    });
    let mut bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let temporary = options
        .registry
        .join(format!(".team-pin.json.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    drop(file);
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("{}: {error}", path.display())
    })?;
    refresh::sync_parent(&path)?;
    Ok(true)
}

/// The pinned snapshot as it stands now: proved, absent, or
/// present and unproved with the reason named.
struct SnapshotState {
    snapshot: Option<Snapshot>,
    error: Option<String>,
}

fn snapshot_state(host: &dyn Host, options: &TeamPinOptions, pin: &Pin) -> SnapshotState {
    let path = snapshot::snapshots_dir(&options.root).join(&pin.commit[..12]);
    match snapshot::read(&path) {
        Some(snapshot) if snapshot.commit != pin.commit => SnapshotState {
            snapshot: None,
            error: Some(format!(
                "{} holds a snapshot of {}, not the pin {}",
                path.display(),
                snapshot.commit,
                pin.commit
            )),
        },
        Some(snapshot) => match snapshot::prove(host, &snapshot) {
            Ok(()) => SnapshotState {
                snapshot: Some(snapshot),
                error: None,
            },
            Err(error) => SnapshotState {
                snapshot: None,
                error: Some(error),
            },
        },
        None if fs::symlink_metadata(&path).is_ok() => SnapshotState {
            snapshot: None,
            error: Some(format!(
                "{} holds no readable snapshot.json",
                path.display()
            )),
        },
        None => SnapshotState {
            snapshot: None,
            error: None,
        },
    }
}

fn existing_snapshot(host: &dyn Host, options: &TeamPinOptions, pin: &Pin) -> Option<Snapshot> {
    snapshot_state(host, options, pin).snapshot
}

/// Why a pin re-read under a lock is not the pin in hand, if it is
/// not. The superproject may have taken other commits; the
/// gitlink, where it is read from, and a clean checkout are the
/// deploy.
fn pin_moved(pin: &Pin, again: &Pin) -> Option<String> {
    (again.commit != pin.commit
        || again.superproject != pin.superproject
        || again.submodule != pin.submodule
        || !again.problems.is_empty())
    .then(|| {
        format!(
            "the pin moved or broke while this run worked ({} then {}: {}); nothing more was declared or moved, so run it again against the pin that stands",
            pin.commit,
            again.commit,
            again.problems.join("; ")
        )
    })
}

/// The marker mismatch blocker, read now. Ownership is re-proved
/// under the refresh lock in every mode that writes it, because a
/// marker appearing during a build is precisely the race the
/// re-proof exists for (#3109).
fn marker_blocker(options: &TeamPinOptions, pin: &Pin) -> Result<Option<String>, String> {
    Ok(read_marker(&options.registry)?
        .filter(|marker| !marker_matches(marker, pin))
        .map(|_| {
            format!(
                "the marker {} declares another superproject or submodule; remove it by hand only when this registry really changes where its pin is read from",
                marker_path(&options.registry).display()
            )
        }))
}

fn build_snapshot(
    host: &dyn Host,
    options: &TeamPinOptions,
    pin: &Pin,
) -> Result<(Snapshot, bool), String> {
    let state = snapshot_state(host, options, pin);
    if let Some(snapshot) = state.snapshot {
        return Ok((snapshot, false));
    }
    let cargo = options.cargo.clone().ok_or_else(|| {
        format!(
            "cargo is not on PATH or in ~/.cargo/bin, and the pinned snapshot {}; pass --cargo",
            state
                .error
                .as_deref()
                .map(|error| format!("is not healthy ({error})"))
                .unwrap_or_else(|| "is not built yet".to_owned())
        )
    })?;
    snapshot::build(
        host,
        &BuildOptions {
            root: options.root.clone(),
            checkout: pin.source.clone(),
            revision: pin.commit.clone(),
            cargo,
            work_dir: options.work_dir.clone(),
            keep_work: options.keep_work,
        },
    )
}

/// The document every mode starts from, updated as the run proves
/// more. `refresh`, `converged`, and the deploy record stay null
/// until a mode earns them.
fn base_document(
    host: &dyn Host,
    options: &TeamPinOptions,
    pin: &Pin,
    marker: Option<&Value>,
) -> Value {
    let team = team_dir(&options.root, &options.registry);
    let snapshot = snapshot_state(host, options, pin);
    json!({
        "schema": "agentctl-services-team-pin/v1",
        "mode": options.mode.label(),
        "registry": options.registry,
        "root": options.root,
        "superproject": pin.superproject,
        "superproject_commit": pin.superproject_commit,
        "superproject_branch": pin.branch,
        "submodule": pin.submodule,
        "source": pin.source,
        "pinned_commit": pin.commit,
        "pin_problems": pin.problems,
        "marker": {
            "path": marker_path(&options.registry),
            "present": marker.is_some(),
            "matches": marker.map(|marker| marker_matches(marker, pin)),
            "written": false,
        },
        "snapshot": {
            "path": snapshot::snapshots_dir(&options.root).join(&pin.commit[..12]),
            "present": snapshot.snapshot.is_some(),
            "proved": snapshot.snapshot.is_some(),
            "error": snapshot.error,
            "built": Value::Null,
        },
        "team_dir": team,
        "current": {
            "path": team.join("current"),
            "commit": link_commit(host, &options.root, &team.join("current"), "current"),
            "agentctl": team.join("current").join(snapshot::AGENTCTL),
        },
        "previous": {
            "path": team.join("previous"),
            "commit": link_commit(host, &options.root, &team.join("previous"), "previous"),
        },
        "discovered": false,
        "units": [],
        "other_host_units": [],
        "uncovered": [],
        "outbound_drift": [],
        "blockers": [],
        "notes": if pin.branch.is_none() {
            vec!["the superproject head is detached; a detached or unpushed head still deploys its committed gitlink, because publishing the pin first is the team's workflow rule, not something this command enforces"]
        } else { Vec::new() },
        "uncovered_tools": ["wrkslots", "agent-teams", "tick-hub", "herdr-run", "dagrun", "farmd", "vibe-talk"],
        "global_binary": "untouched",
        "refresh": Value::Null,
        "final_census": Value::Null,
        "final_census_error": Value::Null,
        "current_flip_error": Value::Null,
        "converged": Value::Null,
        "deploy_record": Value::Null,
        "deploy_record_error": Value::Null,
        "exit_code": Value::Null,
    })
}

fn fill_census(document: &mut Value, census: &Census) {
    document["discovered"] = json!(true);
    document["units"] = json!(census.units);
    document["other_host_units"] = json!(census.other_host);
    document["uncovered"] = json!(census.uncovered);
    document["outbound_drift"] = json!(census.outbound_drift);
    let mut blockers = document["blockers"].as_array().cloned().unwrap_or_default();
    blockers.extend(census.blockers.iter().map(|blocker| json!(blocker)));
    document["blockers"] = Value::Array(blockers);
    let mut notes = document["notes"].as_array().cloned().unwrap_or_default();
    notes.extend(census.notes.iter().map(|note| json!(note)));
    document["notes"] = Value::Array(notes);
}

/// One census as a document, for the re-census that judges an
/// apply before current flips.
fn census_document(census: &Census) -> Value {
    json!({
        "services": census.services.iter().map(|service| service.unit.clone()).collect::<Vec<_>>(),
        "units": census.units,
        "other_host_units": census.other_host,
        "uncovered": census.uncovered,
        "outbound_drift": census.outbound_drift,
        "blockers": census.blockers,
        "notes": census.notes,
    })
}

fn refresh_links(host: &dyn Host, document: &mut Value, options: &TeamPinOptions) {
    let team = team_dir(&options.root, &options.registry);
    document["current"]["commit"] = json!(link_commit(
        host,
        &options.root,
        &team.join("current"),
        "current"
    ));
    document["previous"]["commit"] = json!(link_commit(
        host,
        &options.root,
        &team.join("previous"),
        "previous"
    ));
}

fn short(document: &Value) -> String {
    document.as_str().map_or_else(
        || "none".to_owned(),
        |commit| commit[..8.min(commit.len())].to_owned(),
    )
}

fn finish(mut document: Value, refresh_text: &str, exit_code: i32) -> TeamPinReport {
    document["exit_code"] = json!(exit_code);
    let mut text = String::new();
    let _ = writeln!(
        text,
        "services team-pin {}: {} pins {} at {} (superproject {})",
        document["mode"].as_str().unwrap_or("?"),
        document["registry"].as_str().unwrap_or("?"),
        document["submodule"].as_str().unwrap_or("?"),
        short(&document["pinned_commit"]),
        short(&document["superproject_commit"])
    );
    let _ = writeln!(
        text,
        "  source {}  snapshot {} ({})",
        document["source"].as_str().unwrap_or("?"),
        document["snapshot"]["path"].as_str().unwrap_or("?"),
        if document["snapshot"]["present"] == true {
            "proved"
        } else if document["snapshot"]["error"].is_string() {
            "not healthy"
        } else {
            "not built"
        }
    );
    let _ = writeln!(
        text,
        "  marker {}  current {}  previous {}  team CLI {}",
        if document["marker"]["written"] == true {
            "written now"
        } else if document["marker"]["present"] == true {
            "present"
        } else {
            "absent, so host-wide turnover may still move this registry"
        },
        short(&document["current"]["commit"]),
        short(&document["previous"]["commit"]),
        document["current"]["agentctl"].as_str().unwrap_or("?")
    );
    if let Some(error) = document["snapshot"]["error"].as_str() {
        let _ = writeln!(text, "  snapshot problem: {error}");
    }
    for problem in document["pin_problems"].as_array().into_iter().flatten() {
        let _ = writeln!(text, "  pin problem: {}", problem.as_str().unwrap_or("?"));
    }
    for row in document["units"].as_array().into_iter().flatten() {
        let _ = writeln!(
            text,
            "  {} ({}, {}) definition {} running {} {}",
            row["unit"].as_str().unwrap_or("?"),
            row["kind"].as_str().unwrap_or("?"),
            row["active_state"].as_str().unwrap_or("?"),
            short(&row["definition_commit"]),
            short(&row["running_commit"]),
            if row["on_pin"] == true {
                "on the pin"
            } else {
                "NOT on the pin"
            }
        );
    }
    for row in document["other_host_units"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let _ = writeln!(
            text,
            "  {} is conditioned for another host and stays untouched here",
            row["unit"].as_str().unwrap_or("?")
        );
    }
    for row in document["uncovered"].as_array().into_iter().flatten() {
        let _ = writeln!(
            text,
            "  uncovered {} ({}): {}{}",
            row["unit"].as_str().unwrap_or("?"),
            row["category"].as_str().unwrap_or("?"),
            row["detail"].as_str().unwrap_or("?"),
            if row["allowed"] == true {
                " [named with --allow-uncovered]"
            } else {
                ""
            }
        );
    }
    for blocker in document["blockers"].as_array().into_iter().flatten() {
        let _ = writeln!(text, "  blocker: {}", blocker.as_str().unwrap_or("?"));
    }
    for note in document["notes"].as_array().into_iter().flatten() {
        let _ = writeln!(text, "  note: {}", note.as_str().unwrap_or("?"));
    }
    text.push_str(
        "  the snapshot carries agentctl, the Slack plugin, and the Slack outbound helper only; wrkslots, agent-teams, tick-hub, herdr-run, dagrun, farmd, and vibe-talk stay outside the pin, and the global binary is untouched\n",
    );
    if !refresh_text.is_empty() {
        text.push_str(refresh_text);
    }
    match document["converged"].as_bool() {
        Some(true) => {
            let _ = writeln!(text, "converged on the pin; the team CLI is current");
        }
        Some(false) => {
            let _ = writeln!(
                text,
                "not converged; no claim that this team runs the pin, and current did not move past a failed or skipped unit"
            );
        }
        None => {}
    }
    if let Some(error) = document["current_flip_error"].as_str() {
        let _ = writeln!(text, "current did not flip: {error}");
    }
    if let Some(record) = document["deploy_record"].as_str() {
        let _ = writeln!(text, "deploy record: {record}");
    }
    if let Some(error) = document["deploy_record_error"].as_str() {
        let _ = writeln!(text, "warning: the deploy record was not written: {error}");
    }
    TeamPinReport {
        document,
        text,
        exit_code,
    }
}

/// Save one apply attempt under the team's own `deploys/`. A record
/// that cannot be written is a warning, never a reason to lose the
/// outcome of units that already moved.
fn write_record(
    host: &dyn Host,
    options: &TeamPinOptions,
    pin: &Pin,
    document: &Value,
) -> Result<PathBuf, String> {
    let directory = team_dir(&options.root, &options.registry).join("deploys");
    private_dir(&directory)?;
    let seconds = host
        .now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let stamp = super::utc(seconds).replace([':', '-'], "");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let path = directory.join(format!(
        "{stamp}-{}-{}-{nanos}.json",
        &pin.commit[..12],
        std::process::id()
    ));
    let mut bytes = serde_json::to_vec_pretty(document).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    drop(file);
    refresh::sync_parent(&path)?;
    Ok(path)
}

/// Run `services team-pin`.
///
/// An apply builds first, then takes the services refresh lock and
/// proves the gitlink again, because a pin that moved during a long
/// build is a different deploy. It writes the marker before the
/// census can block it and before any unit moves, so an in-flight
/// turnover re-checking its pins per unit skips this registry even
/// while the operator is still resolving a reload window. Refresh
/// keeps its own locks, backups, health checks, stop on failure,
/// and automatic rollback. `current` flips last, and only when
/// every in-scope unit is current, refreshed, or updated while
/// inactive: refresh exits 0 for a needs-reload or busy-headless
/// skip, and a team CLI that moved past such a unit would be the
/// skew this command exists to prevent.
pub fn team_pin(
    host: &dyn Host,
    tables: &dyn OptionTables,
    options: &TeamPinOptions,
) -> Result<TeamPinReport, String> {
    if !options.registry.is_dir() {
        return Err(format!(
            "registry {} is not a directory; a team pin never guesses one",
            options.registry.display()
        ));
    }
    let pin = read_pin(options)?;
    let marker = read_marker(&options.registry)?;
    let mut document = base_document(host, options, &pin, marker.as_ref());
    if marker
        .as_ref()
        .is_some_and(|marker| !marker_matches(marker, &pin))
    {
        document["blockers"] = json!([format!(
            "the marker {} declares another superproject or submodule; remove it by hand only when this registry really changes where its pin is read from",
            marker_path(&options.registry).display()
        )]);
    }
    let blocked_before = !pin.problems.is_empty()
        || document["blockers"]
            .as_array()
            .is_some_and(|blockers| !blockers.is_empty());
    match options.mode {
        TeamPinMode::Status => {
            let snapshot = existing_snapshot(host, options, &pin);
            let census = census(host, tables, options, &pin, snapshot.as_ref())?;
            fill_census(&mut document, &census);
            if let Some(error) = document["snapshot"]["error"].as_str().map(str::to_owned) {
                document["blockers"]
                    .as_array_mut()
                    .expect("blockers stay an array")
                    .push(json!(format!(
                        "the pinned snapshot is not healthy: {error}"
                    )));
            }
            let converged = pin.problems.is_empty()
                && document["blockers"]
                    .as_array()
                    .is_some_and(|blockers| blockers.is_empty())
                && document["marker"]["matches"] == true
                && snapshot.is_some()
                && document["current"]["commit"].as_str() == Some(pin.commit.as_str())
                && census.services_on_pin == census.services.len()
                && census.outbound_drift.is_empty();
            document["converged"] = json!(converged);
            return Ok(finish(document, "", if converged { 0 } else { 74 }));
        }
        TeamPinMode::Declare => {
            if blocked_before {
                return Ok(finish(document, "", 1));
            }
            let _lock = super::refresh_lock(&options.root)?;
            // Ownership and the pin are re-proved under the lock:
            // another run may have declared this registry for a
            // different superproject since the first read.
            let again = read_pin(options)?;
            if let Some(blocker) = pin_moved(&pin, &again).or(marker_blocker(options, &pin)?) {
                document["blockers"] = json!([blocker]);
                return Ok(finish(document, "", 1));
            }
            let written = declare(options, &pin, host)?;
            document["marker"]["present"] = json!(true);
            document["marker"]["matches"] = json!(true);
            document["marker"]["written"] = json!(written);
            return Ok(finish(document, "", 0));
        }
        TeamPinMode::Build => {
            if blocked_before {
                return Ok(finish(document, "", 1));
            }
            let (_snapshot, built) = build_snapshot(host, options, &pin)?;
            document["snapshot"]["present"] = json!(true);
            document["snapshot"]["proved"] = json!(true);
            document["snapshot"]["error"] = Value::Null;
            document["snapshot"]["built"] = json!(built);
            // The build ran outside the lock, so prune may have
            // deleted the snapshot and the pin or marker may have
            // moved since. All three are re-proved under it before
            // this mode claims the pin is built.
            let _lock = super::refresh_lock(&options.root)?;
            let again = read_pin(options)?;
            let state = snapshot_state(host, options, &pin);
            let blocker = pin_moved(&pin, &again)
                .or(marker_blocker(options, &pin)?)
                .or_else(|| state.snapshot.is_none().then(|| format!(
                    "the pinned snapshot is gone or not healthy after the build ({}); a prune between the build and the lock can delete it, so run the build again",
                    state.error.as_deref().unwrap_or("the snapshot directory is missing")
                )));
            if let Some(blocker) = blocker {
                document["snapshot"]["present"] = json!(state.snapshot.is_some());
                document["snapshot"]["proved"] = json!(state.snapshot.is_some());
                document["snapshot"]["error"] = json!(state.error);
                document["blockers"] = json!([blocker]);
                return Ok(finish(document, "", 1));
            }
            return Ok(finish(document, "", 0));
        }
        TeamPinMode::Apply => {}
    }
    if blocked_before {
        let snapshot = existing_snapshot(host, options, &pin);
        let census = census(host, tables, options, &pin, snapshot.as_ref())?;
        fill_census(&mut document, &census);
        document["converged"] = json!(false);
        return Ok(finish(document, "", 1));
    }
    let (snapshot, built) = build_snapshot(host, options, &pin)?;
    document["snapshot"]["present"] = json!(true);
    document["snapshot"]["proved"] = json!(true);
    document["snapshot"]["error"] = Value::Null;
    document["snapshot"]["built"] = json!(built);
    let _lock = super::refresh_lock(&options.root)?;
    // Everything the build left unguarded is re-proved under the
    // lock, before ownership or any unit moves: the gitlink, the
    // marker another run may have declared meanwhile, and the
    // snapshot itself, which an applying prune holding this same
    // lock may have deleted as unreferenced in the gap (#3109).
    let again = read_pin(options)?;
    let state = snapshot_state(host, options, &pin);
    let blocker = pin_moved(&pin, &again)
        .or(marker_blocker(options, &pin)?)
        .or_else(|| {
            state.snapshot.is_none().then(|| {
                format!(
                    "the pinned snapshot is gone or not healthy after the build ({}); nothing was declared or moved, so run it again",
                    state.error.as_deref().unwrap_or("the snapshot directory is missing")
                )
            })
        });
    if let Some(blocker) = blocker {
        document["snapshot"]["present"] = json!(state.snapshot.is_some());
        document["snapshot"]["proved"] = json!(state.snapshot.is_some());
        document["snapshot"]["error"] = json!(state.error);
        document["blockers"] = json!([blocker]);
        document["converged"] = json!(false);
        record(host, options, &pin, &mut document);
        return Ok(finish(document, "", 1));
    }
    let snapshot = state.snapshot.unwrap_or(snapshot);
    let written = declare(options, &pin, host)?;
    document["marker"]["present"] = json!(true);
    document["marker"]["matches"] = json!(true);
    document["marker"]["written"] = json!(written);
    refresh::reap_check_units(host);
    // The directories the flip and the record need are made now,
    // under the lock and before the census, so an unwritable team
    // directory blocks by name instead of losing the report after
    // units have moved. A directory that cannot be made is a
    // census blocker below, because the census judges what stands
    // there.
    let team = team_dir(&options.root, &options.registry);
    let _ = private_dir(&team.join("deploys"));
    let census = census(host, tables, options, &pin, Some(&snapshot))?;
    fill_census(&mut document, &census);
    if !census.blockers.is_empty() {
        document["converged"] = json!(false);
        record(host, options, &pin, &mut document);
        return Ok(finish(document, "", 1));
    }
    let mut refresh_text = String::new();
    let mut exit_code = 0;
    let mut converged = if census.services.is_empty() {
        document["notes"]
            .as_array_mut()
            .expect("notes stay an array")
            .push(json!(
                "no service of this registry runs on this host, so this deploy moves the team CLI alone"
            ));
        true
    } else {
        let report = refresh::refresh(
            host,
            &census.services,
            &RefreshOptions {
                snapshot: snapshot.clone(),
                only: Vec::new(),
                dry_run: false,
                force: options.force,
                health_timeout: options.health_timeout,
                health_timeouts: options.health_timeouts.clone(),
                continue_after_rollback: false,
                headless_wait: options.headless_wait,
                refreshes_dir: options.root.join("refreshes"),
                links_dir: snapshot::links_dir(&options.root),
                drop_in_dir: options.drop_in_dir.clone(),
                interrupted: options.interrupted.clone(),
                pin_check: None,
                defer_check: None,
                allow_reload: options.allow_reload,
                outbound_moves: census.outbound_moves.clone(),
            },
        )?;
        exit_code = report.exit_code;
        refresh_text = report.text.clone();
        let converged = report.exit_code == 0
            && report.document["services"].as_array().is_some_and(|rows| {
                !rows.is_empty()
                    && rows.iter().all(|row| {
                        matches!(
                            row["action"].as_str(),
                            Some("current" | "refreshed" | "updated-inactive")
                        )
                    })
            });
        document["refresh"] = report.document;
        converged
    };
    if converged {
        // The lock excludes refreshes, not unit installs, and a
        // refresh row is not a process proof on its own. The
        // census runs again before current flips: the scope must
        // be the scope that moved, with no new blocker, and every
        // unit in it must be proved on the pin, process included.
        // A unit installed mid-apply therefore holds the flip by
        // name instead of being silently outside it (#3109).
        // Units may already have moved, so a census that fails
        // here is a not-converged blocker in the report, exactly
        // as a failed flip is below. A bare error would lose the
        // refresh rows and the deploy record, which are the only
        // account of what moved (#3109).
        let final_blockers = match self::census(host, tables, options, &pin, Some(&snapshot)) {
            Ok(last) => {
                document["final_census"] = census_document(&last);
                let before: Vec<&str> = census.services.iter().map(|s| s.unit.as_str()).collect();
                let after: Vec<&str> = last.services.iter().map(|s| s.unit.as_str()).collect();
                let mut final_blockers = last.blockers.clone();
                for unit in &before {
                    if !after.contains(unit) {
                        final_blockers.push(format!(
                        "{unit}: it was in scope when the apply started and is no longer proved in scope, so current did not flip past it"
                    ));
                    }
                }
                for unit in &after {
                    if !before.contains(unit) {
                        final_blockers.push(format!(
                        "{unit}: it entered this registry's scope during the apply and was not moved, so current did not flip past it; run the apply again"
                    ));
                    }
                }
                for unit in &last.outbound_drift {
                    // The refresh moved the helper with the bridge, so
                    // drift here means bridge.json changed under the
                    // run or the restart never loaded the pin. Either
                    // way current must not flip past it (#3109).
                    let helper = last
                        .units
                        .iter()
                        .find(|row| row["unit"].as_str() == Some(unit.as_str()))
                        .and_then(|row| row["outbound_helper"].as_str())
                        .unwrap_or("(none)");
                    final_blockers.push(format!(
                        "{unit}: its outbound helper is {helper} after the refresh, not the pinned snapshot's canonical file, so current did not flip past it; run the apply again"
                    ));
                }
                for row in &last.units {
                    if row["on_pin"] != true && after.contains(&row["unit"].as_str().unwrap_or(""))
                    {
                        final_blockers.push(format!(
                        "{}: it is not proved on the pin after the refresh (definition {}, running {}{}), so current did not flip past it",
                        row["unit"].as_str().unwrap_or("?"),
                        short(&row["definition_commit"]),
                        short(&row["running_commit"]),
                        if row["plugin_home_matches"] == false {
                            format!(
                                ", plugin home {}",
                                row["running_plugin_home"].as_str().unwrap_or("?")
                            )
                        } else {
                            String::new()
                        }
                    ));
                    }
                }
                final_blockers
            }
            Err(error) => {
                document["final_census_error"] = json!(error);
                vec![format!(
                    "the final census failed before current could flip ({error}), so nothing proves the units that moved are on the pin and current did not flip; run status, then the apply again"
                )]
            }
        };
        if !final_blockers.is_empty() {
            converged = false;
            exit_code = 1;
            document["blockers"]
                .as_array_mut()
                .expect("blockers stay an array")
                .extend(final_blockers.into_iter().map(|blocker| json!(blocker)));
        }
    }
    if converged {
        // A flip that still fails keeps the whole report and the
        // deploy record below: units have moved, and a bare error
        // naming none of them is the one outcome an operator
        // cannot act on (#3109).
        match flip_current(host, options, &pin, &snapshot) {
            Ok(()) => {}
            Err(error) => {
                converged = false;
                exit_code = 1;
                document["current_flip_error"] = json!(error);
                document["blockers"]
                    .as_array_mut()
                    .expect("blockers stay an array")
                    .push(json!(format!(
                        "current did not flip after the units moved: {error}"
                    )));
            }
        }
        refresh_links(host, &mut document, options);
    } else if exit_code == 0 {
        // A skip refresh counts success is still a unit off the pin.
        exit_code = 1;
    }
    document["converged"] = json!(converged);
    record(host, options, &pin, &mut document);
    Ok(finish(document, &refresh_text, exit_code))
}

fn record(host: &dyn Host, options: &TeamPinOptions, pin: &Pin, document: &mut Value) {
    match write_record(host, options, pin, document) {
        Ok(path) => document["deploy_record"] = json!(path),
        Err(error) => document["deploy_record_error"] = json!(error),
    }
}

/// Point `previous` at what `current` held, then `current` at the
/// pin. Both swaps are atomic renames, and a running updater keeps
/// the inode it started from, so a timer can deploy its own next
/// binary.
fn flip_current(
    host: &dyn Host,
    options: &TeamPinOptions,
    pin: &Pin,
    snapshot: &Snapshot,
) -> Result<(), String> {
    let team = team_dir(&options.root, &options.registry);
    private_dir(&team)?;
    let current = team.join("current");
    // Both links are proved again at the flip itself; the census
    // preflighted them, and this catches a change since.
    team_link(host, &options.root, &team.join("previous"), "previous")?;
    match team_link(host, &options.root, &current, "current")? {
        Some(commit) if commit == pin.commit => return Ok(()),
        Some(_) => {
            let old = fs::canonicalize(&current)
                .map_err(|error| format!("{}: {error}", current.display()))?;
            refresh::swap_link(&team.join("previous"), Some(&old))?;
        }
        None => {}
    }
    refresh::swap_link(&current, Some(&snapshot.path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condition_host_keeps_another_hosts_unit_out() {
        // #3109: a shared unit directory hands discovery restore
        // oneshots for every host. Only this host's may move here.
        assert!(condition_host_matches(&[], None).unwrap());
        assert!(condition_host_matches(&["host-one*"], Some("host-one.example")).unwrap());
        assert!(!condition_host_matches(&["host-two*"], Some("host-one.example")).unwrap());
        assert!(condition_host_matches(
            &["!host-two*", "host-one.example"],
            Some("host-one.example")
        )
        .unwrap());
        assert!(!condition_host_matches(&["!host-one*"], Some("host-one.example")).unwrap());
        assert!(condition_host_matches(&["host-?ne.example"], Some("host-one.example")).unwrap());
        assert!(condition_host_matches(&["|host-one.example"], Some("host-one.example")).is_err());
        assert!(
            condition_host_matches(&["0123456789abcdef0123456789abcdef"], Some("host-one"))
                .is_err()
        );
        assert!(condition_host_matches(&["host-one"], None).is_err());
        assert!(condition_host_matches(&["host one"], Some("host-one")).is_err());
        assert!(
            condition_host_matches(&["01234567-89ab-cdef-0123-456789abcdef"], Some("host-one"))
                .is_err(),
            "a UUID-shaped machine ID is unjudgeable too"
        );
        // AssertHost counts as ConditionHost does, and an empty
        // line of either kind resets its whole list.
        let asserted = UnitText::parse("[Unit]\nAssertHost=host-two*\n[Service]\nExecStart=/x\n");
        assert!(!host_matches(&asserted, Some("host-one.example")).unwrap());
        let reset = UnitText::parse(
            "[Unit]\nConditionHost=host-two*\nConditionPathExists=\nAssertHost=host-two*\nAssertHost=\nConditionHost=host-one*\n[Service]\nExecStart=/x\n",
        );
        assert!(host_matches(&reset, Some("host-one.example")).unwrap());
    }

    #[test]
    fn the_uncovered_census_names_the_registry_itself() {
        assert!(names_path(
            "{ path=/x/agentctl ; argv[]=/x/agentctl --registry /team/.agentctl services turnover ; }",
            "/team/.agentctl"
        ));
        assert!(names_path(
            "--bridge-state /team/.agentctl/bridges/a",
            "/team/.agentctl"
        ));
        assert!(!names_path(
            "--registry /team/.agentctl-old watch",
            "/team/.agentctl"
        ));
        assert!(!names_path(
            "--registry /elsewhere/team/.agentctl watch",
            "/team/.agentctl"
        ));
    }

    #[test]
    fn only_this_teams_snapshot_helpers_are_managed() {
        // #3109: the spelling decides even where nothing stands
        // there any more, and another team's pointers are no more
        // this deploy's than an operator's own copy is.
        let root = Path::new("/state/agentctl/services");
        let team = root.join("teams/0123456789abcdef");
        let managed =
            |helper: &str| managed_outbound(root, &team, "bridge.service", Path::new(helper));
        assert!(managed(
            "/state/agentctl/services/snapshots/0123456789ab/bin/agentctl-slack-outbound"
        ));
        assert!(managed(
            "/state/agentctl/services/teams/0123456789abcdef/current/bin/agentctl-slack-outbound"
        ));
        assert!(managed(
            "/state/agentctl/services/teams/0123456789abcdef/previous/bin/agentctl-slack-outbound"
        ));
        assert!(managed(
            "/state/agentctl/services/links/bridge.service/bin/agentctl-slack-outbound"
        ));
        assert!(!managed(
            "/state/agentctl/services/teams/fedcba9876543210/current/bin/agentctl-slack-outbound"
        ));
        assert!(!managed(
            "/state/agentctl/services/links/other.service/bin/agentctl-slack-outbound"
        ));
        assert!(!managed(
            "/state/agentctl/services/snapshots/not-a-commit/bin/agentctl-slack-outbound"
        ));
        assert!(!managed(
            "/home/u/.local/libexec/agentctl-slack-outbound-abc/helper"
        ));
        assert!(!managed(
            "/state/agentctl/services/snapshots/0123456789ab/bin/agentctl"
        ));
    }

    #[test]
    fn a_piped_or_dangling_team_pin_refuses_by_name() {
        // #3437 review: the marker was statted and then read plain,
        // so a pipe swapped in between hung turnover and prune
        // behind the check that meant to stop it. Absence alone is
        // still no marker, and a sound marker still reads.
        let registry = std::env::temp_dir().join(format!(
            "agentctl-team-pin-marker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&registry).unwrap();
        assert_eq!(read_marker(&registry), Ok(None));
        let path = marker_path(&registry);
        crate::restore::pipe_at(&path);
        let read_registry = registry.clone();
        let error = crate::restore::without_hanging(
            "team pin marker",
            std::slice::from_ref(&path),
            move || read_marker(&read_registry).unwrap_err(),
        );
        assert!(
            error.contains(&format!(
                "team pin {} cannot be read: not a regular file",
                path.display()
            )),
            "{error}"
        );
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(registry.join("gone"), &path).unwrap();
        let error = read_marker(&registry).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        fs::remove_file(&path).unwrap();
        fs::write(
            &path,
            json!({
                "schema": MARKER_SCHEMA,
                "superproject": "/harness",
                "submodule": "tools/agent-utils"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            read_marker(&registry).unwrap().unwrap()["submodule"],
            "tools/agent-utils"
        );
        let _ = fs::remove_dir_all(&registry);
    }
}
