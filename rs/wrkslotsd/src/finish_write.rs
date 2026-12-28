//! Writer: record a slot's finish handoff in its active record.
//!
//! Reproduces the existing `finish` mutation: owner authorization,
//! the seal and cleanup-journal guards, the handoff preconditions
//! (record paths, slot contents, and per-checkout Git safety:
//! worktree identity, branch, unfinished operations, ordinary
//! history and index, cache policy, clean status, remote
//! authority, fetch, containment, and landed ancestry), and the
//! single `handoff-recorded` active-state event. Its exact remote
//! fetch updates the checkout's tracking refs in place to the
//! advertised inventory rather than through an isolated repository, and
//! slot-image records stay with the Python edition: their presence
//! refuses here. Fixture registries only until the edition cutover
//! (see `ensure_states::require_fixture`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::active_state::{landed_ref_for_remote, load_cfg, Cfg};
use crate::canonical::canonical_sha256;
use crate::config_validate::{load_config, normalize_repository_url, validate_name};
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state_allow_seals,
    require_fixture, utc_now,
};
use crate::heartbeat_write::{assert_caller, refuse_seal_overlap_action, seal_paths};
use crate::hold_write::{
    acquire_mutation_locks, active_document, refuse_target_storage, validate_global,
};
use crate::journals_state::parse_journals;
use crate::status_state::{process_state, read_process_identity, Identity};
use crate::storage_state::py_repr;

type Result<T> = std::result::Result<T, String>;

pub(crate) const OPERATION_STATE_NAMES: [&str; 7] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-apply",
    "rebase-merge",
    "sequencer",
];

pub(crate) struct GitOutput {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    /// Stdout before the lossy decode, for byte-structural listings.
    pub(crate) stdout_bytes: Vec<u8>,
    pub(crate) stderr: String,
}

// When the GitHub credential helper's pacing bucket is full it tells Git
// to quit; a network Git command then waits, bounded, for a credential
// slot instead of refusing at once (#894).  On expiry the refusal says
// "retry later: credential pacing".
const CREDENTIAL_PACING_WAIT_SECONDS: u64 = 120;
const CREDENTIAL_PACING_POLL_SECONDS: u64 = 5;

fn credential_pacing_refused(output: &str) -> bool {
    let text = output.to_lowercase();
    text.contains("credential pacing") || (text.contains("credential") && text.contains("quit"))
}

// Foreign-common state for one command (#2948): common dirs inside
// another slot's checkout, their temp object stores, and the fetched
// tracking inventories answering containment without ref writes.
thread_local! {
    static FOREIGN_COMMONS: std::cell::RefCell<std::collections::BTreeSet<PathBuf>> =
        const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
    static TEMP_OBJECT_STORES: std::cell::RefCell<BTreeMap<PathBuf, PathBuf>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
    static FETCHED_TRACKING: std::cell::RefCell<
        BTreeMap<(PathBuf, String), BTreeMap<String, String>>,
    > = const { std::cell::RefCell::new(BTreeMap::new()) };
    static REMOTE_PROOFS: std::cell::RefCell<Vec<RemoteProof>> =
        const { std::cell::RefCell::new(Vec::new()) };
    // Set while recycle (or its recovery) or a slot-scoped status
    // read runs (#3137): the caller fetches first, so wrkslots' own
    // Git must do no network at all. The runners refuse
    // fetch/push/ls-remote outright and turn lazy fetching off, which
    // means a missed call site can't quietly reach a remote the
    // caller didn't authorize, or pull promisor objects during a
    // checkout or a census. Configured hooks are the caller's
    // scripts, not wrkslots' Git, and they don't inherit this. The
    // value names the operation a refusal blames.
    static GIT_NETWORK_FORBIDDEN: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// The no-network boundary, restored when the guard drops.
pub(crate) struct NoGitNetwork(Option<&'static str>);

pub(crate) fn no_git_network(operation: &'static str) -> NoGitNetwork {
    GIT_NETWORK_FORBIDDEN.with(|flag| NoGitNetwork(flag.replace(Some(operation))))
}

impl Drop for NoGitNetwork {
    fn drop(&mut self) {
        GIT_NETWORK_FORBIDDEN.with(|flag| flag.set(self.0));
    }
}

/// Refuse one network Git command under the boundary, and otherwise
/// keep a missing promisor object from turning an ordinary read or
/// checkout into a fetch.
pub(crate) fn judge_git_network(command: &mut Command, args: &[&str]) -> Result<()> {
    let Some(operation) = GIT_NETWORK_FORBIDDEN.with(std::cell::Cell::get) else {
        return Ok(());
    };
    if network_operation(args) {
        return Err(format!(
            "wrkslots {operation} does no network of its own, so it won't run git {}; \
             fetch the recorded remote first, then rerun {operation}",
            args[0]
        ));
    }
    command.env("GIT_NO_LAZY_FETCH", "1");
    Ok(())
}

/// A fresh `ls-remote` listing captured by wrkslots itself (#1876),
/// mirroring the Python `_RemoteProof`: containment is still proven
/// against the checkout's own objects; a tip the store does not hold
/// counts as not containing, never as containing.
#[derive(Clone)]
pub(crate) struct RemoteProof {
    pub(crate) url: String,
    pub(crate) captured_at: String,
    pub(crate) refs: BTreeMap<String, String>,
    pub(crate) sha256: String,
}

pub(crate) fn set_remote_proofs(proofs: Vec<RemoteProof>) {
    REMOTE_PROOFS.with(|slot| *slot.borrow_mut() = proofs);
}

pub(crate) fn clear_remote_proofs() {
    REMOTE_PROOFS.with(|slot| slot.borrow_mut().clear());
}

pub(crate) fn remote_proofs_active() -> bool {
    REMOTE_PROOFS.with(|slot| !slot.borrow().is_empty())
}

fn assert_provable_remote_url(url: &str) -> Result<()> {
    if url.starts_with("file:")
        || url.starts_with('/')
        || url.starts_with("./")
        || url.starts_with("../")
        || url.starts_with('~')
        || (!url.contains("://") && !url.contains('@'))
    {
        return Err(format!(
            "remote proof URL {url:?} is a local or file URL; capture the proof \
             from the exact network URL the removal names"
        ));
    }
    Ok(())
}

fn assert_remote_proof_fresh(proof: &RemoteProof) -> Result<()> {
    let captured =
        crate::schema::parse_timestamp_instant(&proof.captured_at, "remote proof.captured_at")
            .map_err(|error| format!("{error}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_secs() as i64)
        .unwrap_or_default();
    let age = (now - captured.timestamp()) as f64;
    if !(-60.0..=600.0).contains(&age) {
        return Err(format!(
            "remote proof captured at {} is {age:.0} seconds old; a proof must \
             be under 600 seconds old and not from the future; capture a fresh \
             one with 'wrkslots capture-remote-proof'",
            proof.captured_at
        ));
    }
    Ok(())
}

/// Load and bind one remote proof file; every defect refuses before
/// any write (mirrors the Python `_load_remote_proof` self-bound form).
pub(crate) fn load_remote_proof(path: &Path) -> Result<RemoteProof> {
    let raw =
        std::fs::read(path).map_err(|error| format!("remote proof {}: {error}", path.display()))?;
    let document: Value = serde_json::from_slice(&raw)
        .map_err(|error| format!("remote proof {} is not UTF-8 JSON: {error}", path.display()))?;
    let object = document
        .as_object()
        .ok_or_else(|| format!("remote proof {} is not a JSON object", path.display()))?;
    if object.get("schema").and_then(Value::as_i64) != Some(2)
        || object.get("kind").and_then(Value::as_str) != Some("wrkslots-remote-proof")
        || object.get("captured_by").and_then(Value::as_str)
            != Some("wrkslots capture-remote-proof")
    {
        return Err(format!(
            "remote proof {} is not a schema-2 proof written by \
             'wrkslots capture-remote-proof'",
            path.display()
        ));
    }
    let field = |key: &str| -> Result<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("remote proof.{key} must be a string"))
    };
    let url = field("remote_url")?;
    assert_provable_remote_url(&url)?;
    let captured_at = field("captured_at")?;
    let listing = field("ls_remote")?;
    let digest = field("ls_remote_sha256")?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(listing.as_bytes())) != digest {
        return Err("remote proof ls_remote_sha256 does not match its ls_remote text".to_string());
    }
    let mut refs = BTreeMap::new();
    for line in listing.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() != 2 {
            return Err("Git returned a malformed remote proof ref inventory".to_string());
        }
        let (head, reference) = (fields[0], fields[1]);
        if !is_sha(head) || refs.contains_key(reference) {
            return Err("Git returned an ambiguous remote proof ref inventory".to_string());
        }
        refs.insert(reference.to_string(), head.to_string());
    }
    let proof = RemoteProof {
        url,
        captured_at,
        refs,
        sha256: digest,
    };
    assert_remote_proof_fresh(&proof)?;
    Ok(proof)
}

/// The in-scope proof bound to `url_sha256`, freshness rechecked.
/// None when no proof is in scope; a scope covering other URLs
/// refuses by name (#2947).
pub(crate) fn proof_for_url_digest(url_sha256: &str) -> Result<Option<RemoteProof>> {
    let proofs = REMOTE_PROOFS.with(|slot| slot.borrow().clone());
    if proofs.is_empty() {
        return Ok(None);
    }
    use sha2::{Digest, Sha256};
    for proof in &proofs {
        if format!("{:x}", Sha256::digest(proof.url.as_bytes())) == url_sha256 {
            assert_remote_proof_fresh(proof)?;
            return Ok(Some(proof.clone()));
        }
    }
    let mut covered: Vec<&str> = proofs.iter().map(|proof| proof.url.as_str()).collect();
    covered.sort();
    covered.dedup();
    Err(format!(
        "remote proofs in scope cover {}, not the remote at URL digest \
         {url_sha256}; capture a proof for that URL or run where the tool \
         can reach it",
        covered.join(", ")
    ))
}

/// Tracking refs whose proof-listed tip provably contains `head`,
/// proven with the checkout's own objects (mirrors Python).
fn commit_present(checkout: &Path, commit: &str) -> Result<bool> {
    let result = git_run(
        checkout,
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
        false,
    )?;
    Ok(result.code == 0)
}

pub(crate) fn proof_heads_containing(
    checkout: &Path,
    remote: &str,
    head: &str,
    proof: &RemoteProof,
) -> Result<Vec<String>> {
    let mut containing = Vec::new();
    for (reference, tip) in &proof.refs {
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            continue;
        };
        let tracking = format!("refs/remotes/{remote}/{branch}");
        if tip == head {
            containing.push(tracking);
            continue;
        }
        if !commit_present(checkout, tip)? {
            continue;
        }
        if is_ancestor(checkout, head, tip)? {
            containing.push(tracking);
        }
    }
    Ok(containing)
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn common_is_foreign(cfg: &Cfg, record: &Value, common: &Path) -> bool {
    // Mirrors Python `_common_is_foreign` (#2948/#2698): judged under
    // agent, legacy-validate, configured-validate and recorded roots,
    // with the own slot resolved from the record, never hardcoded.
    let resolved = canonical(common);
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let recorded = if slot_type == "validate" {
        record
            .get("validate_root")
            .and_then(Value::as_str)
            .map(PathBuf::from)
    } else {
        None
    };
    let own_slot = canonical(
        &crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded.as_deref())
            .unwrap_or_else(|_| cfg.worktrees.join(slot)),
    );
    let mut roots = vec![
        cfg.worktrees.clone(),
        crate::storage_state::legacy_validate_slots_directory(cfg),
        crate::storage_state::validate_slots_directory_pub(cfg),
    ];
    roots.extend(recorded);
    if roots
        .iter()
        .any(|root| resolved.starts_with(canonical(root)))
        && !resolved.starts_with(&own_slot)
    {
        return true;
    }
    let own_checkouts: Vec<PathBuf> = record
        .get("checkouts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("path").and_then(Value::as_str))
                .map(|raw| canonical(&cfg.root.join(raw)))
                .collect()
        })
        .unwrap_or_default();
    let repository_root = resolved.parent().unwrap_or(&resolved);
    let project_root = canonical(&cfg.root);
    let mut parent = repository_root.parent();
    while let Some(candidate) = parent {
        if own_checkouts.contains(&candidate.to_path_buf()) || candidate == own_slot {
            return false;
        }
        if candidate == project_root {
            parent = candidate.parent();
            continue;
        }
        if candidate.join(".git").exists() || candidate.join(".wrkslots.yml").is_file() {
            return true;
        }
        parent = candidate.parent();
    }
    false
}

/// Mark this record's foreign common dirs for temp-store writes (#2948).
pub(crate) fn register_foreign_commons(cfg: &Cfg, record: &Value) {
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for checkout in &checkouts {
        if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
            continue;
        }
        let raw = checkout
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let path = cfg.root.join(raw);
        let Ok(common) = common_directory(&path) else {
            continue;
        };
        if common_is_foreign(cfg, record, &common) {
            FOREIGN_COMMONS.with(|set| {
                set.borrow_mut().insert(canonical(&common));
            });
        }
    }
}

fn temp_object_store(common: &Path) -> Option<PathBuf> {
    let resolved = canonical(common);
    let foreign = FOREIGN_COMMONS.with(|set| set.borrow().contains(&resolved));
    if !foreign {
        return None;
    }
    TEMP_OBJECT_STORES.with(|stores| {
        let mut stores = stores.borrow_mut();
        if let Some(existing) = stores.get(&resolved) {
            return Some(existing.clone());
        }
        let temporary = std::env::temp_dir().join(format!(
            "wrkslots-temp-objects-{}-{}",
            std::process::id(),
            stores.len()
        ));
        let store = temporary.join("objects");
        let _ = std::fs::create_dir_all(store.join("info"));
        let _ = std::fs::create_dir_all(store.join("pack"));
        stores.insert(resolved, store.clone());
        Some(store)
    })
}

fn filesystem_common(repo: &Path) -> Option<PathBuf> {
    let dotgit = repo.join(".git");
    let git_dir = if dotgit.is_dir() {
        dotgit
    } else if dotgit.is_file() {
        let text = std::fs::read_to_string(&dotgit).ok()?;
        let raw = text.trim().strip_prefix("gitdir:")?.trim();
        let named = PathBuf::from(raw);
        if named.is_absolute() {
            named
        } else {
            repo.join(named)
        }
    } else {
        return None;
    };
    let commondir = git_dir.join("commondir");
    if let Ok(text) = std::fs::read_to_string(&commondir) {
        let raw = text.trim();
        let named = PathBuf::from(raw);
        return Some(if named.is_absolute() {
            named
        } else {
            git_dir.join(named)
        });
    }
    Some(git_dir)
}

pub(crate) fn fetched_tracking_tip(checkout: &Path, reference: &str) -> Option<String> {
    if !reference.starts_with("refs/remotes/") {
        return None;
    }
    let remote = reference
        .strip_prefix("refs/remotes/")?
        .split('/')
        .next()?
        .to_string();
    let common = canonical(&common_directory(checkout).ok()?);
    FETCHED_TRACKING.with(|inventories| {
        inventories
            .borrow()
            .get(&(common, remote))
            .and_then(|refs| refs.get(reference).cloned())
    })
}

fn network_operation(args: &[&str]) -> bool {
    matches!(
        args.first(),
        Some(&"fetch") | Some(&"push") | Some(&"ls-remote")
    )
}

fn git_run_paced_ssh(
    repo: &Path,
    args: &[&str],
    dev_null_dir: bool,
    ssh_command: Option<&str>,
    proxy: Option<&CallerProxy>,
) -> Result<GitOutput> {
    git_run_paced_env(repo, args, dev_null_dir, ssh_command, None, false, proxy)
}

fn git_run_paced_env(
    repo: &Path,
    args: &[&str],
    dev_null_dir: bool,
    ssh_command: Option<&str>,
    object_directory: Option<&Path>,
    no_optional_locks: bool,
    proxy: Option<&CallerProxy>,
) -> Result<GitOutput> {
    let deadline = Instant::now() + Duration::from_secs(CREDENTIAL_PACING_WAIT_SECONDS);
    loop {
        let output = git_run_env(
            repo,
            args,
            dev_null_dir,
            ssh_command,
            object_directory,
            no_optional_locks,
            proxy,
        )?;
        if output.code == 0
            || !network_operation(args)
            || !credential_pacing_refused(&format!("{}\n{}", output.stderr, output.stdout))
        {
            return Ok(output);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "retry later: credential pacing: the GitHub credential helper is pacing requests and no credential slot freed within {CREDENTIAL_PACING_WAIT_SECONDS} seconds for git {} in {}",
                args.join(" "),
                repo.display()
            ));
        }
        std::thread::sleep(Duration::from_secs(CREDENTIAL_PACING_POLL_SECONDS).min(deadline - now));
    }
}

pub(crate) fn git_run(repo: &Path, args: &[&str], dev_null_dir: bool) -> Result<GitOutput> {
    git_run_env(repo, args, dev_null_dir, None, None, false, None)
}

fn git_run_env(
    repo: &Path,
    args: &[&str],
    dev_null_dir: bool,
    ssh_command: Option<&str>,
    object_directory: Option<&Path>,
    no_optional_locks: bool,
    proxy: Option<&CallerProxy>,
) -> Result<GitOutput> {
    let mut command = Command::new("git");
    if let Some(common) = filesystem_common(repo) {
        if let Some(store) = temp_object_store(&common) {
            command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &store);
        }
    }
    command.args(["--no-replace-objects", "-c", "core.useReplaceRefs=false"]);
    if let Some(proxy) = proxy {
        proxy.apply_args(&mut command);
    }
    command.arg("-C").arg(repo).args(args).env_clear();
    for (key, value) in std::env::vars() {
        // Private proxy variables count only when this command set
        // them below; a stale caller variable reaches no child.
        if !key.starts_with("GIT_") && !is_caller_proxy_env(&key) {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    if let Some(proxy) = proxy {
        proxy.apply_env(&mut command);
    }
    if no_optional_locks {
        // #2790: the rename guard's calls never refresh an index.
        command.env("GIT_OPTIONAL_LOCKS", "0");
    }
    // #1940: a declared per-remote SSH command, scoped to this command.
    if let Some(ssh) = ssh_command {
        command.env("GIT_SSH_COMMAND", ssh);
    }
    // #1609: an isolated repository may write the checkout's own
    // object store while reading none of the checkout's config.
    if let Some(objects) = object_directory {
        command.env("GIT_OBJECT_DIRECTORY", objects);
    }
    if dev_null_dir {
        command.env("GIT_DIR", "/dev/null");
    }
    judge_git_network(&mut command, args)?;
    let output = command
        .output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok(GitOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stdout_bytes: output.stdout,
        stderr: match proxy {
            Some(proxy) => proxy.redact(&stderr),
            None => stderr,
        },
    })
}

pub(crate) fn git_with_ssh(
    repo: &Path,
    args: &[&str],
    ssh_command: Option<&str>,
    proxy: Option<&CallerProxy>,
) -> Result<String> {
    git_checked(
        repo,
        args,
        git_run_paced_ssh(repo, args, false, ssh_command, proxy)?,
    )
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_maybe(repo, args, false)
}

fn git_maybe(repo: &Path, args: &[&str], no_optional_locks: bool) -> Result<String> {
    git_checked(
        repo,
        args,
        git_run_paced_env(repo, args, false, None, None, no_optional_locks, None)?,
    )
}

/// One checked `-z` worktree listing through this module's own Git
/// environment (alternate stores, optional locks), byte-structural
/// (#2790): the same one process the line listing took.
fn git_worktree_records(
    repo: &Path,
    no_optional_locks: bool,
) -> Result<Vec<crate::git_storage_state::WorktreeRecord>> {
    let args = ["worktree", "list", "--porcelain", "-z"];
    let output = git_run_paced_env(repo, &args, false, None, None, no_optional_locks, None)?;
    if output.code != 0 {
        let detail = output.stderr.trim();
        return Err(format!(
            "Git refused in {}: git {}{}",
            repo.display(),
            args.join(" "),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }
    Ok(crate::git_storage_state::parse_worktree_list_z(
        &output.stdout_bytes,
    ))
}

fn git_checked(repo: &Path, args: &[&str], output: GitOutput) -> Result<String> {
    if output.code != 0 {
        let detail = output.stderr.trim();
        return Err(format!(
            "Git refused in {}: git {}{}",
            repo.display(),
            args.join(" "),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }
    Ok(output.stdout)
}

/// Verify a salvage bundle against only the stores that survive
/// removal of `path` (#1785): a bundle checked in the checkout's own
/// store proves nothing once that store is deleted. The scratch
/// repository's alternates are exactly the surviving stores.
fn verify_bundle_against_surviving(
    cfg: &Cfg,
    checkout: &Value,
    path: &Path,
    bundle: &Path,
) -> Result<()> {
    let git_dir_raw = git(path, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = PathBuf::from(git_dir_raw.trim());
    let common_raw = git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common_named = PathBuf::from(common_raw.trim());
    let common = if common_named.is_absolute() {
        common_named
    } else {
        path.join(common_named)
    };
    let mut surviving: Vec<PathBuf> = Vec::new();
    if common != git_dir {
        surviving.push(common.join("objects"));
    } else if let Some(repository_raw) = checkout.get("repository").and_then(Value::as_str) {
        if let Ok((_stored, repository)) = stored_repository_path(cfg, repository_raw) {
            let repo_common_raw = git(
                &repository,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let repo_named = PathBuf::from(repo_common_raw.trim());
            let repo_common = if repo_named.is_absolute() {
                repo_named
            } else {
                repository.join(repo_named)
            };
            let objects = repo_common.join("objects");
            if objects != common.join("objects") {
                surviving.push(objects);
            }
        }
    }
    let scratch = bundle.with_extension(format!("surviving-verify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let result = (|| -> Result<()> {
        std::fs::create_dir_all(&scratch)
            .map_err(|error| format!("cannot create bundle verify scratch: {error}"))?;
        let restored = scratch.join("restored.git");
        git(
            &scratch,
            &["init", "--bare", "--", &restored.to_string_lossy()],
        )?;
        if !surviving.is_empty() {
            let alternates = restored.join("objects/info/alternates");
            let text = surviving
                .iter()
                .map(|store| format!("{}\n", store.display()))
                .collect::<String>();
            std::fs::write(&alternates, text)
                .map_err(|error| format!("cannot write bundle verify alternates: {error}"))?;
        }
        git(&restored, &["bundle", "verify", &bundle.to_string_lossy()])
            .map_err(|error| {
                format!(
                    "salvage bundle {} does not verify against the object stores that survive removal of checkout at {}: {error}; nothing was removed",
                    bundle.display(),
                    path.display()
                )
            })?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
}

fn ensure_no_symlink_components(root: &Path, path: &Path, label: &str) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("{label} escapes the project root: {}", path.display()))?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        current.push(part);
        if current.is_symlink() {
            return Err(format!("{label} crosses a symlink: {}", current.display()));
        }
    }
    Ok(())
}

fn relative_inside(root: &Path, raw: &str, label: &str) -> Result<(String, PathBuf)> {
    let candidate = Path::new(raw);
    let parts: Vec<String> = candidate
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if candidate.is_absolute() || parts.is_empty() || parts.iter().any(|part| part == "..") {
        return Err(format!(
            "{label} must be a relative path inside {}: {}",
            root.display(),
            py_repr(raw)
        ));
    }
    let kept: Vec<&str> = parts
        .iter()
        .map(String::as_str)
        .filter(|part| *part != ".")
        .collect();
    if kept.is_empty() {
        return Err(format!("{label} must not be the project root"));
    }
    let lexical = kept.join("/");
    let mut absolute = root.to_path_buf();
    for part in &kept {
        absolute.push(part);
    }
    Ok((lexical, absolute))
}

pub(crate) fn stored_path(cfg: &Cfg, raw: &str, label: &str) -> Result<PathBuf> {
    if raw.starts_with('/') {
        let absolute = crate::active_state::stored_path_reference(cfg, raw, label)?;
        let allowed = crate::active_state::absolute_stored_root(cfg, &absolute)
            .ok_or_else(|| format!("{label} is outside its allowed roots: {raw:?}"))?;
        ensure_no_symlink_components(&allowed, &absolute, label)?;
        return Ok(absolute);
    }
    let (_lexical, absolute) = relative_inside(&cfg.root, raw, label)?;
    ensure_no_symlink_components(&cfg.root, &absolute, label)?;
    Ok(absolute)
}

pub(crate) fn stored_repository_path(cfg: &Cfg, raw: &str) -> Result<(String, PathBuf)> {
    let candidate = Path::new(raw);
    let parts: Vec<String> = candidate
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let mut is_eden_backing = false;
    let (stored, unresolved, allowed_root) = if candidate.is_absolute() {
        // The root component renders as "/", so it is dropped before
        // rejoining: the canonical spelling of an absolute path is the
        // one Python's normpath comparison accepts (#2102).
        let normalized = format!(
            "/{}",
            parts
                .iter()
                .filter(|part| part.as_str() != "/")
                .cloned()
                .collect::<Vec<_>>()
                .join("/")
        );
        if raw != normalized {
            return Err(format!(
                "stored absolute repository path is not canonical: {}",
                py_repr(raw)
            ));
        }
        let parent = cfg.root.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = parts.last().cloned().unwrap_or_default();
        if let Some(backing_root) =
            crate::active_state::configured_eden_backing_root(cfg, candidate)
        {
            // An in-image Eden backing (#2102), as in
            // `stored_repository_parts`: the stored spelling stays
            // absolute, as Eden rows record it.
            is_eden_backing = true;
            (raw.to_string(), candidate.to_path_buf(), backing_root)
        } else if candidate == cfg.root
            || candidate == parent
            || name.is_empty()
            || candidate.parent() != Some(parent.as_path())
        {
            return Err(format!(
                "stored absolute repository path must name one direct sibling of the project root, not the project root or another external path: {}",
                py_repr(raw)
            ));
        } else {
            (format!("../{name}"), candidate.to_path_buf(), parent)
        }
    } else {
        let sibling = parts.len() >= 2
            && parts[0] == ".."
            && parts[1..].iter().all(|part| part != "." && part != "..");
        if parts.iter().any(|part| part == "..") && !sibling {
            return Err(format!(
                "stored repository path must stay inside {} or one direct sibling, with path components '../NAME' or '../NAME/PATH': {}",
                cfg.root.display(),
                py_repr(raw)
            ));
        }
        let kept: Vec<&str> = parts
            .iter()
            .map(String::as_str)
            .filter(|part| *part != ".")
            .collect();
        if sibling {
            let parent = cfg.root.parent().map(Path::to_path_buf).unwrap_or_default();
            if parent.join(&parts[1]) == cfg.root {
                return Err(format!(
                    "stored repository path {} aliases the project root; use a path inside it instead",
                    py_repr(raw)
                ));
            }
            let mut unresolved = parent.clone();
            for part in &parts[1..] {
                unresolved.push(part);
            }
            (kept.join("/"), unresolved, parent)
        } else {
            let stored = if kept.is_empty() {
                ".".to_string()
            } else {
                kept.join("/")
            };
            let mut unresolved = cfg.root.clone();
            for part in &kept {
                unresolved.push(part);
            }
            (stored, unresolved, cfg.root.clone())
        }
    };
    ensure_no_symlink_components(&allowed_root, &unresolved, "repository")?;
    if !is_eden_backing && crate::active_state::within_managed_worktrees(cfg, &unresolved) {
        return Err(format!(
            "source repository must be outside the managed worktrees directory: {}",
            unresolved.display()
        ));
    }
    let absolute = unresolved.canonicalize().map_err(|_| {
        format!(
            "source repository {} does not exist or cannot be resolved: {}",
            py_repr(&stored),
            unresolved.display()
        )
    })?;
    if !absolute.is_dir() {
        return Err(format!(
            "repository does not exist or is unsafe: {}",
            absolute.display()
        ));
    }
    if !is_eden_backing && crate::active_state::within_managed_worktrees(cfg, &absolute) {
        return Err(format!(
            "source repository must be outside the managed worktrees directory: {}",
            absolute.display()
        ));
    }
    Ok((stored, absolute))
}

pub(crate) fn common_directory(repository: &Path) -> Result<PathBuf> {
    common_directory_maybe(repository, false)
}

/// [`common_directory`] with `GIT_OPTIONAL_LOCKS=0` (the #2790 rename guard).
pub(crate) fn common_directory_no_optional_locks(repository: &Path) -> Result<PathBuf> {
    common_directory_maybe(repository, true)
}

fn common_directory_maybe(repository: &Path, no_optional_locks: bool) -> Result<PathBuf> {
    let output = git_maybe(
        repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        no_optional_locks,
    )?;
    let common = PathBuf::from(output.trim());
    let common = if common.is_absolute() {
        common
    } else {
        repository.join(&common)
    };
    if common.is_symlink() || !common.is_dir() {
        return Err(format!(
            "Git reported an unsafe common directory: {}",
            common.display()
        ));
    }
    Ok(common)
}

pub(crate) fn verify_existing_worktree(repository: &Path, checkout: &Path) -> Result<String> {
    verify_existing_worktree_maybe(repository, checkout, false)
}

/// [`verify_existing_worktree`] with `GIT_OPTIONAL_LOCKS=0` on every
/// call (the #2790 rename guard).
pub(crate) fn verify_existing_worktree_no_optional_locks(
    repository: &Path,
    checkout: &Path,
) -> Result<String> {
    verify_existing_worktree_maybe(repository, checkout, true)
}

fn verify_existing_worktree_maybe(
    repository: &Path,
    checkout: &Path,
    no_optional_locks: bool,
) -> Result<String> {
    let source_common = common_directory_maybe(repository, no_optional_locks)?;
    let root_output = git_maybe(
        checkout,
        &["rev-parse", "--show-toplevel"],
        no_optional_locks,
    )?;
    let root = PathBuf::from(root_output.trim());
    if root.is_symlink() || !root.is_dir() {
        return Err(format!(
            "Git reported an unsafe repository root: {}",
            root.display()
        ));
    }
    if root != checkout {
        return Err(format!(
            "checkout path is not its Git worktree root: {} (root {})",
            checkout.display(),
            root.display()
        ));
    }
    if common_directory_maybe(checkout, no_optional_locks)? != source_common {
        return Err(format!(
            "checkout {} does not belong to repository {}",
            checkout.display(),
            repository.display()
        ));
    }
    let listed = git_worktree_records(repository, no_optional_locks)?
        .iter()
        .any(|record| {
            crate::git_storage_state::worktree_record_path(record).as_deref() == Some(checkout)
        });
    if !listed {
        return Err(format!(
            "Git does not list {} as a worktree of {}",
            checkout.display(),
            repository.display()
        ));
    }
    let head_output = git_maybe(
        checkout,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        no_optional_locks,
    )?;
    let head = head_output.trim().to_string();
    if !is_sha(&head) {
        return Err(format!(
            "checkout HEAD is not a full commit: {}",
            checkout.display()
        ));
    }
    Ok(head)
}

fn checkout_branch(checkout: &Path) -> Result<String> {
    checkout_branch_maybe(checkout, false)
}

/// The checkout's branch with `GIT_OPTIONAL_LOCKS=0` on every call
/// (the #2790 rename guard; Python `_GitVcs.branch`).
pub(crate) fn checkout_branch_no_optional_locks(checkout: &Path) -> Result<String> {
    checkout_branch_maybe(checkout, true)
}

fn checkout_branch_maybe(checkout: &Path, no_optional_locks: bool) -> Result<String> {
    let output = git_run_env(
        checkout,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        false,
        None,
        None,
        no_optional_locks,
        None,
    )?;
    if output.code == 1 && output.stdout.is_empty() && output.stderr.is_empty() {
        return Err(format!(
            "checkout must be on its registered branch, not detached: {}",
            checkout.display()
        ));
    }
    if output.code != 0 {
        return Err(format!(
            "cannot read the branch of checkout {}: git symbolic-ref failed: {}",
            checkout.display(),
            output.stderr.trim()
        ));
    }
    let branch = output.stdout.trim().to_string();
    let check = git_run_env(
        checkout,
        &["check-ref-format", "--allow-onelevel", &branch],
        false,
        None,
        None,
        no_optional_locks,
        None,
    )?;
    if check.code != 0 || branch.is_empty() {
        return Err(format!("invalid branch {branch:?}"));
    }
    Ok(branch)
}

pub(crate) fn glob_parts(pattern: &str) -> Vec<String> {
    pattern
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn fnmatch_component(pattern: &str, text: &str) -> bool {
    // fnmatch.fnmatchcase for one path component: `*`, `?`, `[...]`.
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    fn inner(pattern: &[char], text: &[char]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        match pattern[0] {
            '*' => {
                for skip in 0..=text.len() {
                    if inner(&pattern[1..], &text[skip..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !text.is_empty() && inner(&pattern[1..], &text[1..]),
            '[' => {
                if text.is_empty() {
                    return false;
                }
                let mut index = 1;
                // fnmatch negation is `[!...]` only; `^` is a literal member.
                let negate = matches!(pattern.get(index), Some('!'));
                if negate {
                    index += 1;
                }
                let mut matched = false;
                let mut first = true;
                while index < pattern.len() && (pattern[index] != ']' || first) {
                    first = false;
                    if index + 2 < pattern.len()
                        && pattern[index + 1] == '-'
                        && pattern[index + 2] != ']'
                    {
                        if pattern[index] <= text[0] && text[0] <= pattern[index + 2] {
                            matched = true;
                        }
                        index += 3;
                    } else {
                        if pattern[index] == text[0] {
                            matched = true;
                        }
                        index += 1;
                    }
                }
                if index >= pattern.len() {
                    // Unterminated class: fnmatch treats `[` literally.
                    return text[0] == '[' && inner(&pattern[1..], &text[1..]);
                }
                (matched != negate) && inner(&pattern[index + 1..], &text[1..])
            }
            other => !text.is_empty() && text[0] == other && inner(&pattern[1..], &text[1..]),
        }
    }
    inner(&pattern, &text)
}

pub(crate) fn glob_parts_match(pattern: &[String], path: &[String]) -> bool {
    if !pattern
        .iter()
        .any(|part| part.chars().any(|ch| matches!(ch, '*' | '?' | '[')))
    {
        return pattern == path;
    }
    fn inner(pattern: &[String], path: &[String]) -> bool {
        if pattern.is_empty() {
            return path.is_empty();
        }
        if pattern[0] == "**" {
            return inner(&pattern[1..], path) || (!path.is_empty() && inner(pattern, &path[1..]));
        }
        !path.is_empty()
            && fnmatch_component(&pattern[0], &path[0])
            && inner(&pattern[1..], &path[1..])
    }
    inner(pattern, path)
}

pub(crate) fn cache_glob_contains_path(pattern: &str, path: &str) -> bool {
    let pattern_parts = glob_parts(pattern);
    if pattern_parts.is_empty() {
        return false;
    }
    let path_parts: Vec<String> = path
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    if pattern_parts.iter().any(|part| part == "**") {
        return (1..=path_parts.len())
            .any(|length| glob_parts_match(&pattern_parts, &path_parts[..length]));
    }
    if pattern_parts.len() > path_parts.len() {
        return false;
    }
    glob_parts_match(&pattern_parts, &path_parts[..pattern_parts.len()])
}

/// Git pathspecs listing every path the globs can contain, when the
/// glob set is all-literal: the oracle's `_literal_cache_pathspecs`.
/// A wildcard or `**` component, an empty glob, or a component Git
/// would read as pathspec syntax declines, and the caller lists
/// everything, as before (#1284).
pub(crate) fn literal_cache_pathspecs(globs: &[String]) -> Option<Vec<String>> {
    let mut pathspecs: Vec<String> = Vec::new();
    for pattern in globs {
        let parts = glob_parts(pattern);
        if parts.is_empty()
            || parts
                .iter()
                .any(|part| part.chars().any(|ch| matches!(ch, '*' | '?' | '[')))
            || parts
                .iter()
                .any(|part| part == "." || part == ".." || part.starts_with(':'))
        {
            return None;
        }
        let pathspec = parts.join("/");
        if !pathspecs.contains(&pathspec) {
            pathspecs.push(pathspec);
        }
    }
    Some(pathspecs)
}

/// The oracle's `_assert_cache_policy_untracked_path`: configured
/// cache globs must not overlap tracked source or cross a submodule.
pub(crate) fn assert_cache_policy_untracked(
    path: &Path,
    name: &str,
    globs: &[String],
) -> Result<()> {
    if globs.is_empty() {
        return Ok(());
    }
    let pathspecs = literal_cache_pathspecs(globs);
    let (indexed, committed) = match &pathspecs {
        None => (
            git(path, &["ls-files", "--recurse-submodules", "-z"])?,
            git(path, &["ls-tree", "-r", "--name-only", "-z", "HEAD"])?,
        ),
        Some(pathspecs) => {
            let mut indexed_args: Vec<String> = ["ls-files", "--recurse-submodules", "-z", "--"]
                .iter()
                .map(|item| item.to_string())
                .collect();
            indexed_args.extend(pathspecs.iter().cloned());
            let indexed_refs: Vec<&str> = indexed_args.iter().map(String::as_str).collect();
            let mut committed_args: Vec<String> =
                ["ls-tree", "-r", "--name-only", "-z", "HEAD", "--"]
                    .iter()
                    .map(|item| item.to_string())
                    .collect();
            committed_args.extend(pathspecs.iter().cloned());
            let committed_refs: Vec<&str> = committed_args.iter().map(String::as_str).collect();
            (git(path, &indexed_refs)?, git(path, &committed_refs)?)
        }
    };
    let mut tracked: Vec<String> = Vec::new();
    for output in [&indexed, &committed] {
        for candidate in output.split('\0') {
            if !candidate.is_empty()
                && globs
                    .iter()
                    .any(|glob| cache_glob_contains_path(glob, candidate))
                && !tracked.iter().any(|existing| existing == candidate)
            {
                tracked.push(candidate.to_string());
            }
        }
    }
    if let Some(first) = tracked.first() {
        return Err(format!(
            "configured cache policy for checkout {name} overlaps tracked source at {first}; narrow cache_globs before cleanup or finish"
        ));
    }
    let stage = git(path, &["ls-files", "--stage", "-z"])?;
    let tree = git(path, &["ls-tree", "-r", "-z", "HEAD"])?;
    let mut submodules: Vec<String> = Vec::new();
    for output in [&stage, &tree] {
        for record in output.split('\0') {
            if record.is_empty() {
                continue;
            }
            if let Some((metadata, sub_path)) = record.split_once('\t') {
                if metadata.starts_with("160000 ")
                    && !submodules.iter().any(|existing| existing == sub_path)
                {
                    submodules.push(sub_path.to_string());
                }
            }
        }
    }
    for submodule in &submodules {
        let submodule_parts: Vec<String> = submodule
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        for pattern in globs {
            let pattern_parts = glob_parts(pattern);
            let wildcard_index = pattern_parts
                .iter()
                .position(|part| part.chars().any(|ch| matches!(ch, '*' | '?' | '[')))
                .unwrap_or(pattern_parts.len());
            let overlaps = if wildcard_index == pattern_parts.len() {
                submodule_parts[..pattern_parts.len().min(submodule_parts.len())]
                    == pattern_parts[..pattern_parts.len().min(submodule_parts.len())]
                    && (submodule_parts.len() >= pattern_parts.len()
                        || pattern_parts[..submodule_parts.len()] == submodule_parts[..])
                    || pattern_parts[..submodule_parts.len().min(pattern_parts.len())]
                        == submodule_parts[..submodule_parts.len().min(pattern_parts.len())]
            } else {
                let literal_prefix = &pattern_parts[..wildcard_index];
                submodule_parts[..literal_prefix.len().min(submodule_parts.len())]
                    == literal_prefix[..literal_prefix.len().min(submodule_parts.len())]
                    || literal_prefix[..submodule_parts.len().min(literal_prefix.len())]
                        == submodule_parts[..submodule_parts.len().min(literal_prefix.len())]
            };
            if overlaps {
                return Err(format!(
                    "configured cache policy for checkout {name} may cross Git submodule {submodule}; configure that repository separately"
                ));
            }
        }
    }
    Ok(())
}

/// A symlink that sits at a path a cache glob names is judged by nothing else
/// (the status above excludes cache-glob paths before anyone reads them), so a
/// foreign link there would finish clean. Refuse it by name; an exact routed
/// link (#3472) is the kept cache link it is and passes. Only a symlink that a
/// glob matches whole is considered: a link deeper inside a cache directory is
/// the cache's own.
fn assert_no_foreign_link_at_cache_path(
    config: &Value,
    path: &Path,
    name: &str,
    globs: &[String],
    tolerated: &[String],
    nested_prefixes: &[String],
) -> Result<()> {
    if globs.is_empty() {
        return Ok(());
    }
    // The cache paths are enumerated on the filesystem, as the Python edition does: git
    // collapses an ignored parent directory into one status line and would never name a
    // link below it.
    let mut budget = crate::audit_state::PlanBudget::unlimited();
    let Ok(expanded) = crate::audit_state::expand_cache_globs(path, globs, &mut budget) else {
        return Ok(());
    };
    let within = |relative: &str, prefix: &str| {
        let prefix = prefix.trim_end_matches('/');
        relative == prefix || relative.starts_with(&format!("{prefix}/"))
    };
    for matches in expanded {
        for candidate in matches {
            let is_link = std::fs::symlink_metadata(&candidate)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            if !is_link {
                continue;
            }
            let Ok(relative_path) = candidate.strip_prefix(path) else {
                continue;
            };
            let relative = relative_path.to_string_lossy().into_owned();
            if crate::routed_link::exact_routed_link(config, path, &relative) {
                continue;
            }
            // Provisioning recorded this link and it is exactly as recorded: finish
            // already judged it, and refusing it would leave no legal next step (removing it
            // is a changed provisioned path).
            if tolerated.iter().any(|entry| within(&relative, entry)) {
                continue;
            }
            if nested_prefixes
                .iter()
                .any(|prefix| within(&relative, prefix))
            {
                continue;
            }
            return Err(format!(
                "checkout {name} holds a symlink at a configured cache path that is not a routed link: {relative}; a cache glob can't judge a link, so remove it or route it with the target-route tool, then rerun finish"
            ));
        }
    }
    Ok(())
}

pub(crate) fn cache_globs_for(config: &Value, checkout_name: &str) -> Vec<String> {
    let mut selected: Vec<String> = Vec::new();
    if let Some(items) = config.get("cache_globs").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.as_str() {
                if !selected.iter().any(|existing| existing == text) {
                    selected.push(text.to_string());
                }
            }
        }
    }
    if let Some(groups) = config.get("repo_cache_globs").and_then(Value::as_array) {
        for group in groups {
            if let Some(pair) = group.as_array() {
                if pair.first().and_then(Value::as_str) == Some(checkout_name) {
                    if let Some(items) = pair.get(1).and_then(Value::as_array) {
                        for item in items {
                            if let Some(text) = item.as_str() {
                                if !selected.iter().any(|existing| existing == text) {
                                    selected.push(text.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    selected
}

pub(crate) fn remote_authority(checkout: &Path, remote: &str) -> Result<(String, String)> {
    let push = git_run(
        checkout,
        &[
            "config",
            "--null",
            "--get-all",
            &format!("remote.{remote}.pushurl"),
        ],
        false,
    )?;
    if push.code != 0 && push.code != 1 {
        return Err(format!(
            "cannot determine whether remote {remote:?} has a push URL: {}",
            push.stderr.trim()
        ));
    }
    let values: Vec<&str> = push.stdout.split('\0').collect();
    if values.iter().any(|value| !value.is_empty()) {
        return Err(format!(
            "remote {remote:?} has a configured push URL; remove every non-empty remote.{remote}.pushurl before remote operations"
        ));
    }
    let fetch_output = git(checkout, &["remote", "get-url", "--all", remote])?;
    let urls: Vec<&str> = fetch_output.lines().collect();
    if urls.len() != 1 || urls[0].is_empty() {
        return Err(format!(
            "remote {remote:?} must have exactly one non-empty fetch URL"
        ));
    }
    let push_output = git(checkout, &["remote", "get-url", "--push", "--all", remote])?;
    let push_urls: Vec<&str> = push_output.lines().collect();
    if push_urls != urls {
        return Err(format!(
            "remote {remote:?} effective push URL differs from its single fetch URL; remove pushInsteadOf or other push-only redirection"
        ));
    }
    let url = urls[0].to_string();
    if url.starts_with('-') {
        return Err(format!(
            "remote {remote:?} URL cannot begin with '-' for isolated transport"
        ));
    }
    Ok((format!("{:x}", Sha256::digest(url.as_bytes())), url))
}

pub(crate) fn git_stdin(repo: &Path, args: &[&str], input: &str) -> Result<String> {
    git_stdin_env(repo, args, input, None)
}

fn git_stdin_env(
    repo: &Path,
    args: &[&str],
    input: &str,
    object_directory: Option<&Path>,
) -> Result<String> {
    use std::io::Write as _;
    let mut command = Command::new("git");
    command
        .args([
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-C",
        ])
        .arg(repo)
        .args(args)
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    if let Some(objects) = object_directory {
        command.env("GIT_OBJECT_DIRECTORY", objects);
    }
    judge_git_network(&mut command, args)?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|error| format!("cannot write Git input: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Git refused in {}: git {}: {}",
            repo.display(),
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn ref_inventory(checkout: &Path, prefix: &str) -> Result<BTreeMap<String, String>> {
    let output = git(
        checkout,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(symref)",
            prefix,
        ],
    )?;
    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        if fields.len() != 3 {
            return Err("Git returned a malformed remote-ref inventory".to_string());
        }
        if !fields[2].is_empty() {
            continue;
        }
        if !is_sha(fields[1]) || refs.contains_key(fields[0]) {
            return Err("Git returned an ambiguous remote-ref inventory".to_string());
        }
        refs.insert(fields[0].to_string(), fields[1].to_string());
    }
    Ok(refs)
}

/// Tracking refs containing `head`, from the fetched inventory when
/// the common dir is foreign (#2948), else from the repository refs.
pub(crate) fn remote_refs_containing(
    checkout: &Path,
    remote: &str,
    head: &str,
) -> Result<Vec<String>> {
    if remote_proofs_active() {
        // Under a proof the local tracking refs may be older than
        // the proof; answer from the proof's inventory instead
        // (#2947), through the same local ancestry proof.
        let (authority_sha, _url) = remote_authority(checkout, remote)?;
        let proof = proof_for_url_digest(&authority_sha)?.expect("proofs active but none bound");
        return proof_heads_containing(checkout, remote, head, &proof);
    }
    let common = canonical(&common_directory(checkout)?);
    let fetched = FETCHED_TRACKING.with(|inventories| {
        inventories
            .borrow()
            .get(&(common.clone(), remote.to_string()))
            .cloned()
    });
    if let Some(fetched) = fetched {
        let mut containing = Vec::new();
        for (reference, tip) in &fetched {
            if is_ancestor(checkout, head, tip)? {
                containing.push(reference.clone());
            }
        }
        containing.sort();
        return Ok(containing);
    }
    let output = git(
        checkout,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            head,
            &format!("refs/remotes/{remote}/"),
        ],
    )?;
    Ok(output
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

fn control_character(character: char) -> bool {
    matches!(
        character,
        '\0'..='\x1f' | '\x7f'..='\u{9f}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether `url` is an SSH URL or the SCP-like host:path spelling.
fn is_ssh_remote_url(url: &str) -> bool {
    if let Some((scheme, rest)) = url.split_once("://") {
        return !rest.is_empty()
            && matches!(
                scheme.to_ascii_lowercase().as_str(),
                "ssh" | "git+ssh" | "ssh+git"
            );
    }
    if url.contains('\\') {
        return false;
    }
    match url.split_once(':') {
        Some((authority, path)) => {
            !authority.is_empty() && !path.is_empty() && !authority.contains('/')
        }
        None => false,
    }
}

/// `url` for stderr, with userinfo, query, and fragment redacted.
fn redacted_remote_url(url: &str) -> String {
    let cut = ['?', '#']
        .iter()
        .filter_map(|marker| url.find(*marker).map(|index| (index, *marker)))
        .min();
    let (url, suffix) = match cut {
        Some((index, marker)) => (&url[..index], format!("{marker}<redacted>")),
        None => (url, String::new()),
    };
    let redact_authority = |authority: &str| match authority.rsplit_once('@') {
        Some((_, host)) => format!("<redacted>@{host}"),
        None => authority.to_string(),
    };
    let shown = if let Some((scheme, rest)) = url.split_once("://") {
        match rest.split_once('/') {
            Some((authority, path)) => {
                format!("{scheme}://{}/{path}", redact_authority(authority))
            }
            None => format!("{scheme}://{}", redact_authority(rest)),
        }
    } else {
        match url.split_once(':') {
            Some((authority, path)) if !authority.contains('/') => {
                format!("{}:{path}", redact_authority(authority))
            }
            _ => url.to_string(),
        }
    };
    format!("{shown}{suffix}")
        .chars()
        .map(|character| {
            if control_character(character) {
                format!("\\x{:02x}", character as u32)
            } else {
                character.to_string()
            }
        })
        .collect()
}

/// Why a caller rewrite may not be used, or None when it may (#1609).
///
/// Only an HTTPS spelling of the same normalized repository (#2728)
/// passes. Userinfo, a query or fragment, spaces or controls, an
/// alias or local path, and plain HTTP all fail closed, as do a
/// non-443 port, a percent escape, and a dot segment, which a
/// transport could read as another repository than the literal text.
fn caller_rewrite_rejection(recorded_url: &str, expanded_url: &str) -> Option<&'static str> {
    if expanded_url
        .chars()
        .any(|character| control_character(character) || character.is_whitespace())
        || expanded_url.contains('\\')
        || expanded_url.contains('%')
    {
        return Some("it holds a space, control character, backslash, or percent escape");
    }
    if expanded_url.contains('?') || expanded_url.contains('#') {
        return Some("it holds a query or fragment");
    }
    let rest = match expanded_url.get(..8) {
        Some(prefix) if prefix.eq_ignore_ascii_case("https://") && expanded_url.len() > 8 => {
            &expanded_url[8..]
        }
        _ => return Some("it is not an HTTPS URL"),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => return Some("it names no plain repository path"),
    };
    if path.is_empty() || path.split('/').any(|part| matches!(part, "." | "..")) {
        return Some("it names no plain repository path");
    }
    if authority.contains('@') {
        return Some("it holds userinfo");
    }
    let bad_authority = match authority.split_once(':') {
        Some((host, port)) => host.is_empty() || port.contains(':') || port != "443",
        None => authority.is_empty(),
    };
    if bad_authority {
        return Some("it names no host, or a port other than 443");
    }
    let normalized = normalize_repository_url(expanded_url);
    let recorded = normalize_repository_url(recorded_url);
    if !normalized.starts_with("repo://") || !recorded.starts_with("repo://") {
        return Some("the recorded or rewritten URL is an alias or local path");
    }
    if normalized.ends_with('/') {
        return Some("it names no repository");
    }
    if normalized != recorded {
        return Some("it names a different repository");
    }
    None
}

/// One network-free Git read under the caller configuration
/// (#1609), as its exit code and stdout, or None when Git cannot
/// run or times out. Global and checkout config,
/// GIT_CONFIG_PARAMETERS, and GIT_CONFIG_COUNT are seen; other
/// GIT_* variables are stripped.
fn caller_git(checkout: &Path, args: &[&str]) -> Option<(i32, Vec<u8>)> {
    use std::io::Read as _;
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(checkout)
        .args(args)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") || key.starts_with("GIT_CONFIG_") {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let mut child = command.spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    Some((status?.code().unwrap_or(-1), bytes))
}

/// Git's own expansion of `recorded_url` under the caller
/// configuration, or None when Git fails, times out, or prints
/// anything but one non-empty line. No network is touched.
fn expand_caller_rewrite(checkout: &Path, recorded_url: &str) -> Option<String> {
    let (code, bytes) = caller_git(checkout, &["ls-remote", "--get-url", "--", recorded_url])?;
    if code != 0 {
        return None;
    }
    let stdout = String::from_utf8(bytes).ok()?;
    let lines: Vec<&str> = stdout.lines().collect();
    match lines.as_slice() {
        [line] if !line.is_empty() => Some((*line).to_string()),
        _ => None,
    }
}

/// The URL create and unpushed may probe for `recorded_url` (#1609).
///
/// Git expands an SSH or SCP authority under the caller configuration
/// without network. An accepted same-repository HTTPS URL is passed
/// explicitly to the isolated listing and fetch, whose child receives
/// no caller Git config apart from the extracted proxy keys and reads
/// no checkout-local config. Any other rewrite is named on stderr
/// and ignored, leaving the recorded URL in use.
pub(crate) fn caller_rewrite_transport_url(checkout: &Path, recorded_url: &str) -> String {
    if !is_ssh_remote_url(recorded_url) {
        return recorded_url.to_string();
    }
    let Some(expanded_url) = expand_caller_rewrite(checkout, recorded_url) else {
        eprintln!(
            "wrkslots: caller insteadOf rewrite ignored for {}: Git could not \
             expand it under the caller configuration; probing the recorded \
             URL (#1609)",
            redacted_remote_url(recorded_url)
        );
        return recorded_url.to_string();
    };
    if expanded_url == recorded_url {
        return recorded_url.to_string();
    }
    if let Some(rejection) = caller_rewrite_rejection(recorded_url, &expanded_url) {
        eprintln!(
            "wrkslots: caller insteadOf rewrite ignored: {} -> {} ({rejection}); \
             probing the recorded URL (#1609)",
            redacted_remote_url(recorded_url),
            redacted_remote_url(&expanded_url)
        );
        return recorded_url.to_string();
    }
    eprintln!(
        "wrkslots: caller insteadOf rewrite applied: {} -> {}; the recorded \
         URL and digest are unchanged (#1609)",
        redacted_remote_url(recorded_url),
        redacted_remote_url(&expanded_url)
    );
    expanded_url
}

/// The only caller Git keys an isolated create or unpushed probe
/// may receive (#1609). A value may hold credentials, so it never
/// reaches an argument or output: Git reads it through
/// `--config-env` from a private environment variable.
#[derive(Default)]
pub(crate) struct CallerProxy(Vec<(&'static str, String)>);

impl CallerProxy {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn apply_args(&self, command: &mut Command) {
        for (key, _value) in &self.0 {
            command.arg(format!("--config-env={key}={}", caller_proxy_env(key)));
        }
    }

    pub(crate) fn apply_env(&self, command: &mut Command) {
        for (key, value) in &self.0 {
            command.env(caller_proxy_env(key), value);
        }
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        redact_caller_proxy(
            text,
            &self
                .0
                .iter()
                .map(|(_key, value)| value.as_str())
                .collect::<Vec<_>>(),
        )
    }
}

fn caller_proxy_env(key: &str) -> &'static str {
    if key == "https.proxy" {
        "WRKSLOTS_CALLER_HTTPS_PROXY"
    } else {
        "WRKSLOTS_CALLER_HTTP_PROXY"
    }
}

pub(crate) fn is_caller_proxy_env(key: &str) -> bool {
    matches!(
        key,
        "WRKSLOTS_CALLER_HTTP_PROXY" | "WRKSLOTS_CALLER_HTTPS_PROXY"
    )
}

/// The caller proxy keys for one create or unpushed probe (#1609).
///
/// Git itself resolves each key with `--get-urlmatch`, so global
/// and checkout config, GIT_CONFIG_PARAMETERS or GIT_CONFIG_COUNT,
/// and generic against per-URL precedence are exactly the caller's.
/// `http.proxy` is Git's transport key for HTTP and HTTPS;
/// `https.proxy` is carried verbatim beside it for an HTTPS
/// transport, as callers commonly set the pair. An empty value is
/// kept, because it disables a proxy the environment would supply.
/// No other caller key is read. Applied and ignored keys are named
/// on stderr, their values never shown; a non-HTTP transport gets
/// none.
pub(crate) fn caller_proxy_config(checkout: &Path, transport_url: &str) -> CallerProxy {
    let keys: &[&'static str] = match transport_url.split_once("://") {
        Some((scheme, _rest)) if scheme.eq_ignore_ascii_case("http") => &["http.proxy"],
        Some((scheme, _rest)) if scheme.eq_ignore_ascii_case("https") => {
            &["http.proxy", "https.proxy"]
        }
        _ => return CallerProxy::default(),
    };
    let mut proxy = Vec::new();
    for key in keys {
        let completed = caller_git(
            checkout,
            &["config", "--null", "--get-urlmatch", key, transport_url],
        );
        let value = match completed {
            Some((1, bytes)) if bytes.is_empty() => continue,
            Some((0, bytes))
                if bytes.last() == Some(&0) && !bytes[..bytes.len() - 1].contains(&0) =>
            {
                String::from_utf8(bytes[..bytes.len() - 1].to_vec()).ok()
            }
            _ => None,
        };
        let Some(value) = value else {
            eprintln!(
                "wrkslots: caller proxy ignored: Git could not read {key} \
                 under the caller configuration (value redacted) (#1609)"
            );
            break;
        };
        if value
            .chars()
            .any(|character| control_character(character) || character.is_whitespace())
        {
            eprintln!(
                "wrkslots: caller proxy ignored: {key} holds a space or \
                 control character (value redacted) (#1609)"
            );
            continue;
        }
        proxy.push((*key, value));
    }
    if !proxy.is_empty() {
        eprintln!(
            "wrkslots: caller proxy applied: {} (values redacted) (#1609)",
            proxy
                .iter()
                .map(|(key, _value)| *key)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    CallerProxy(proxy)
}

/// `text` with each proxy value and its credentials redacted
/// (#1609). Git echoes an invalid proxy in some failures, so a
/// child's diagnostic is scrubbed for the exact value, its
/// userinfo, and its password before it can reach output.
fn redact_caller_proxy(text: &str, values: &[&str]) -> String {
    let mut text = text.to_string();
    let mut values: Vec<&str> = values
        .iter()
        .copied()
        .filter(|value| !value.is_empty())
        .collect();
    values.sort_unstable();
    values.dedup();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for value in values {
        text = text.replace(value, "<redacted proxy>");
        let rest = value
            .split_once("://")
            .map_or(value, |(_scheme, rest)| rest);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some((userinfo, _host)) = authority.rsplit_once('@') {
            if !userinfo.is_empty() {
                text = text.replace(userinfo, "<redacted>");
                if let Some((_user, password)) = userinfo.split_once(':') {
                    if !password.is_empty() {
                        text = text.replace(password, "<redacted>");
                    }
                }
            }
        }
    }
    text
}

/// How one fetch may name its transport (#1609). Only create and
/// unpushed opt in; every other caller keeps the exact recorded URL.
enum CallerRewrite<'a> {
    Exact,
    Honour,
    Applied(&'a str),
}

fn assert_recorded_remote_authority(checkout: &Path, remote: &str, url: &str) -> Result<()> {
    if remote_authority(checkout, remote)?.1 != url {
        return Err(format!(
            "remote {remote:?} changed after authority was captured; preserve the checkout and restore its recorded remote"
        ));
    }
    Ok(())
}

/// Fetch `remote` at its exact recorded URL, with no caller proxy.
pub(crate) fn fetch_remote(
    checkout: &Path,
    remote: &str,
    landed_ref: &str,
    url: &str,
    ssh_command: Option<&str>,
) -> Result<()> {
    fetch_remote_rewrite(
        checkout,
        remote,
        landed_ref,
        url,
        CallerRewrite::Exact,
        ssh_command,
    )
}

/// Fetch `remote`, honouring one accepted caller rewrite and the
/// caller proxy keys (#1609). Unpushed is the caller; create resolves
/// first, because only an applied rewrite routes its fetch through
/// here.
pub(crate) fn fetch_remote_honouring_caller_rewrite(
    checkout: &Path,
    remote: &str,
    landed_ref: &str,
    url: &str,
    ssh_command: Option<&str>,
) -> Result<()> {
    fetch_remote_rewrite(
        checkout,
        remote,
        landed_ref,
        url,
        CallerRewrite::Honour,
        ssh_command,
    )
}

/// Fetch `remote` through a rewrite already applied by
/// [`caller_rewrite_transport_url`], with the caller proxy keys
/// (#1609). The URL is validated again here, so no caller can name
/// another transport.
pub(crate) fn fetch_remote_with_caller_rewrite(
    checkout: &Path,
    remote: &str,
    landed_ref: &str,
    url: &str,
    transport_url: &str,
    ssh_command: Option<&str>,
) -> Result<()> {
    fetch_remote_rewrite(
        checkout,
        remote,
        landed_ref,
        url,
        CallerRewrite::Applied(transport_url),
        ssh_command,
    )
}

const FINISH_FETCH_SCRATCH: &str = "refs/wrkslotsd-finish-fetch/";

/// Fetch depth meaning complete history, as in the Python edition:
/// Git itself sends it for `--unshallow`. Any depth makes the fetch a
/// deepening one, which Git never satisfies from objects already
/// present locally, and a shallow remote answers it by naming its
/// history boundaries in the fetching repository's shallow file.
const GIT_COMPLETE_HISTORY_DEPTH: &str = "--depth=2147483647";

/// Whether `checkout`'s object store may lack objects its commits
/// reach (#1609), mirroring the Python `_is_promisor_object_store`.
///
/// A partial clone records its promisor remote in its configuration
/// and keeps what that remote sent in packs marked by a `.promisor`
/// file; either one counts, so a store holding promisor packs counts
/// even when its configuration was edited afterwards.
fn is_promisor_object_store(checkout: &Path, common: &Path) -> Result<bool> {
    let pack = common.join("objects").join("pack");
    if pack.is_dir() && !pack.is_symlink() {
        let entries = std::fs::read_dir(&pack).map_err(|error| {
            format!("cannot determine whether the repository is a partial clone: {error}")
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!("cannot determine whether the repository is a partial clone: {error}")
            })?;
            if entry.file_name().to_string_lossy().ends_with(".promisor") {
                return Ok(true);
            }
        }
    }
    let result = git_run(
        checkout,
        &[
            "config",
            "--null",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ],
        false,
    )?;
    if !matches!(result.code, 0 | 1) {
        return Err(format!(
            "cannot determine whether the repository is a partial clone: {}",
            result.stderr.trim()
        ));
    }
    for entry in result.stdout.split('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let key = key.to_ascii_lowercase();
        if key == "extensions.partialclone" && !value.is_empty() {
            return Ok(true);
        }
        if key.ends_with(".promisor")
            && matches!(
                value.to_ascii_lowercase().as_str(),
                "true" | "yes" | "on" | "1"
            )
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Name each tip already present as a commit by a have-ref in the
/// scratch repository (#1609), as the Python isolated fetch does, so
/// Git negotiates from those commits instead of downloading the
/// whole history. Sharing the object directory alone advertises
/// nothing: an absent or non-commit tip is simply not named.
fn seed_have_refs(
    repo: &Path,
    objects: &Path,
    tips: std::collections::BTreeSet<String>,
) -> Result<()> {
    let tips: std::collections::BTreeSet<String> =
        tips.into_iter().filter(|tip| is_sha(tip)).collect();
    if tips.is_empty() {
        return Ok(());
    }
    let present = git_stdin_env(
        repo,
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        &tips
            .iter()
            .map(|tip| format!("{tip}\n"))
            .collect::<String>(),
        Some(objects),
    )?;
    let mut commits: Vec<String> = Vec::new();
    for line in present.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() == 2 && fields[1] == "commit" && tips.contains(fields[0]) {
            commits.push(fields[0].to_string());
        }
    }
    if !commits.is_empty() {
        git_stdin_env(
            repo,
            &["update-ref", "--stdin"],
            &commits
                .iter()
                .enumerate()
                .map(|(index, tip)| format!("update refs/wrkslots-have/{index} {tip}\n"))
                .collect::<String>(),
            Some(objects),
        )?;
    }
    Ok(())
}

/// Fetch one accepted rewrite through a scratch bare repository
/// (#1609), returning its scratch-namespace inventory.
///
/// Nulling the global and system config does not isolate a fetch run
/// in the checkout: its own `.git/config`, `config.worktree`, and
/// includes still apply, so a local insteadOf rule could redirect
/// the accepted HTTPS URL a second time, and no `-c` wildcard
/// disables `url.*.insteadOf`. The scratch repository has no such
/// config and no template, and the child receives no caller Git
/// config apart from the extracted proxy keys. Its object directory
/// is the checkout's, as in the Python edition, so the caller can
/// adopt the verified heads without a second transport. Its fetched
/// refs are only the scratch
/// namespace, and it is removed whether the fetch succeeds or not.
/// Credential pacing and the per-remote SSH command keep the shared
/// runner.
///
/// The existing tracking tips and each advertised tip already
/// present are first named by have-refs (see [`seed_have_refs`]), so
/// a moved head negotiates from them instead of downloading the
/// whole history on every create or unpushed. A shallow or
/// promisor/partial store is not seeded: haves would claim the
/// ancestry, trees, or blobs it lacks, and the remote may answer
/// deltas against missing bases. The Python containment proof
/// fetches such a store commits only, but this fetch adopts tracking
/// refs that create then checks out, so it retains the unseeded fetch
/// and the trees arrive with the heads. Either way the fetch asks
/// for complete history and refuses a shallow remote, as in the
/// Python edition, rather than adopting heads whose older history
/// that remote may not hold.
fn fetch_rewritten_scratch_inventory(
    checkout: &Path,
    remote: &str,
    transport_url: &str,
    advertised: &BTreeMap<String, String>,
    ssh_command: Option<&str>,
    proxy: Option<&CallerProxy>,
) -> Result<BTreeMap<String, String>> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let common = common_directory(checkout)?;
    let objects = common.join("objects");
    let shallow = common.join("shallow");
    let incomplete =
        shallow.exists() || shallow.is_symlink() || is_promisor_object_store(checkout, &common)?;
    let tips: std::collections::BTreeSet<String> = if incomplete {
        std::collections::BTreeSet::new()
    } else {
        advertised
            .values()
            .cloned()
            .chain(ref_inventory(checkout, &format!("refs/remotes/{remote}/"))?.into_values())
            .collect()
    };
    let temporary = std::env::temp_dir();
    std::fs::create_dir_all(&temporary)
        .map_err(|error| format!("cannot create rewritten fetch scratch: {error}"))?;
    let scratch = loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = temporary.join(format!(
            "wrkslotsd-rewritten-fetch-{}-{sequence}",
            std::process::id()
        ));
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("cannot create rewritten fetch scratch: {error}"));
            }
        }
    };
    let result = (|| -> Result<BTreeMap<String, String>> {
        git(
            &scratch,
            &["init", "--bare", "--template=", "--", "repo.git"],
        )?;
        let repo = scratch.join("repo.git");
        seed_have_refs(&repo, &objects, tips)?;
        let refspec = format!("+refs/heads/*:{FINISH_FETCH_SCRATCH}*");
        let args = [
            "fetch",
            GIT_COMPLETE_HISTORY_DEPTH,
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--force",
            "--no-recurse-submodules",
            transport_url,
            &refspec,
        ];
        git_checked(
            &repo,
            &args,
            git_run_paced_env(
                &repo,
                &args,
                false,
                ssh_command,
                Some(&objects),
                false,
                proxy,
            )?,
        )?;
        let fetched_shallow = repo.join("shallow");
        if fetched_shallow.exists() || fetched_shallow.is_symlink() {
            return Err(format!(
                "the remote is a shallow repository: it reported history \
                 boundaries below the {} ref(s) fetched, so it may lack \
                 commits those refs descend from and cannot show that it \
                 holds one. No tracking ref was adopted. remedy: give that \
                 remote complete history, for example with git fetch \
                 --unshallow there, then rerun (#1609)",
                advertised.len()
            ));
        }
        ref_inventory(&repo, FINISH_FETCH_SCRATCH)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn fetch_remote_rewrite(
    checkout: &Path,
    remote: &str,
    landed_ref: &str,
    url: &str,
    rewrite: CallerRewrite<'_>,
    ssh_command: Option<&str>,
) -> Result<()> {
    let prefix = format!("refs/remotes/{remote}/");
    if !landed_ref.starts_with(&prefix) {
        return Err(format!("landed ref must be under {prefix}: {landed_ref}"));
    }
    if remote_proofs_active() {
        return Err(
            "fetching needs the network a remote proof cannot provide (#1876); \
             the worktree is preserved"
                .to_string(),
        );
    }
    // #1609: an opted-in caller may name one accepted HTTPS spelling
    // of the recorded authority; the authority itself never changes.
    // It is rechecked before the rewrite is resolved or used, and
    // again after the fetch, before any fetched ref is adopted.
    let honour = !matches!(rewrite, CallerRewrite::Exact);
    let transport_url = match rewrite {
        CallerRewrite::Exact => url.to_string(),
        CallerRewrite::Honour => {
            assert_recorded_remote_authority(checkout, remote, url)?;
            caller_rewrite_transport_url(checkout, url)
        }
        CallerRewrite::Applied(transport_url) => {
            assert_recorded_remote_authority(checkout, remote, url)?;
            transport_url.to_string()
        }
    };
    if transport_url != url {
        if let Some(rejection) = caller_rewrite_rejection(url, &transport_url) {
            return Err(format!(
                "caller insteadOf rewrite refused: {} -> {} ({rejection}) (#1609)",
                redacted_remote_url(url),
                redacted_remote_url(&transport_url)
            ));
        }
        if !is_ssh_remote_url(url) {
            return Err(
                "caller insteadOf rewrite refused: the recorded URL is not SSH (#1609)".to_string(),
            );
        }
    }
    // #1609: only the extracted proxy values join an opted-in
    // listing and fetch, by environment.
    let caller_proxy = if honour {
        caller_proxy_config(checkout, &transport_url)
    } else {
        CallerProxy::default()
    };
    let proxy = (!caller_proxy.is_empty()).then_some(&caller_proxy);
    let listed = git_run_paced_ssh(
        checkout,
        &["ls-remote", "--refs", "--heads", "--", &transport_url],
        true,
        ssh_command,
        proxy,
    )?;
    if listed.code != 0 {
        return Err(format!(
            "Git refused in {}: git ls-remote --refs --heads -- {}: {}",
            checkout.display(),
            transport_url,
            listed.stderr.trim()
        ));
    }
    let mut advertised: BTreeMap<String, String> = BTreeMap::new();
    for line in listed.stdout.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() != 2 {
            return Err("Git returned a malformed remote-ref inventory".to_string());
        }
        let (head, reference) = (fields[0], fields[1]);
        if !is_sha(head) || advertised.contains_key(reference) {
            return Err("Git returned an ambiguous remote-ref inventory".to_string());
        }
        advertised.insert(reference.to_string(), head.to_string());
    }
    let expected: BTreeMap<String, String> = advertised
        .iter()
        .map(|(reference, head)| {
            (
                format!(
                    "{prefix}{}",
                    reference.strip_prefix("refs/heads/").unwrap_or(reference)
                ),
                head.clone(),
            )
        })
        .collect();
    let existing = ref_inventory(checkout, &prefix)?;
    // #2948: a foreign common is never written: fetch into a temp
    // store in a scratch bare repository, verify the inventory, and
    // keep it in memory for containment answers.
    if let Some(store) = temp_object_store(&common_directory(checkout)?) {
        let scratch =
            std::env::temp_dir().join(format!("wrkslotsd-foreign-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch)
            .map_err(|error| format!("cannot create foreign fetch scratch: {error}"))?;
        let result = (|| -> Result<()> {
            git(&scratch, &["init", "--bare", "--", "repo.git"])?;
            let repo = scratch.join("repo.git");
            if !advertised.is_empty() {
                let mut command = Command::new("git");
                command.args(["--no-replace-objects", "-c", "core.useReplaceRefs=false"]);
                if let Some(proxy) = proxy {
                    proxy.apply_args(&mut command);
                }
                command
                    .arg("-C")
                    .arg(&repo)
                    .args([
                        "fetch",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-auto-maintenance",
                        "--force",
                        "--no-recurse-submodules",
                        &transport_url,
                        "+refs/heads/*:refs/wrkslotsd-foreign-fetch/*",
                    ])
                    .env_clear();
                // #1609: non-Git variables reach this fetch too;
                // caller Git config apart from the proxy keys does not.
                for (key, value) in std::env::vars() {
                    if !key.starts_with("GIT_") && !is_caller_proxy_env(&key) {
                        command.env(key, value);
                    }
                }
                command
                    .env("LC_ALL", "C")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_SYSTEM", "/dev/null")
                    .env("GIT_OBJECT_DIRECTORY", &store)
                    .env(
                        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                        common_directory(checkout)?.join("objects"),
                    );
                if let Some(proxy) = proxy {
                    proxy.apply_env(&mut command);
                }
                if let Some(ssh) = ssh_command {
                    command.env("GIT_SSH_COMMAND", ssh);
                }
                let output = command
                    .output()
                    .map_err(|error| format!("cannot execute Git: {error}"))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                    let stderr = match proxy {
                        Some(proxy) => proxy.redact(&stderr),
                        None => stderr,
                    };
                    return Err(format!(
                        "Git refused in {}: git fetch: {}",
                        repo.display(),
                        stderr.trim()
                    ));
                }
                let transferred = ref_inventory(&repo, "refs/wrkslotsd-foreign-fetch/")?;
                let transferred_expected: BTreeMap<String, String> = transferred
                    .iter()
                    .map(|(reference, head)| {
                        (
                            format!(
                                "{prefix}{}",
                                reference
                                    .strip_prefix("refs/wrkslotsd-foreign-fetch/")
                                    .unwrap_or(reference)
                            ),
                            head.clone(),
                        )
                    })
                    .collect();
                if transferred_expected != expected {
                    return Err(
                        "Git fetched a different head inventory than the metadata inventory"
                            .to_string(),
                    );
                }
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&scratch);
        result?;
        if transport_url != url {
            // A rewrite is transport only. The recorded authority
            // must still hold before any fetched ref is adopted.
            assert_recorded_remote_authority(checkout, remote, url)?;
        }
        FETCHED_TRACKING.with(|inventories| {
            inventories.borrow_mut().insert(
                (
                    canonical(&common_directory(checkout).unwrap_or_default()),
                    remote.to_string(),
                ),
                expected.clone(),
            );
        });
        return Ok(());
    }
    // Fetch into a scratch namespace first: a failed or raced fetch
    // must not move the checkout's tracking refs. They change only in
    // one verified update-ref transaction against the old values. An
    // accepted rewrite fetches that namespace in a scratch bare
    // repository instead, so checkout-local config cannot redirect
    // it a second time (#1609); an exact fetch keeps the checkout.
    let scratch_inventory = |checkout: &Path| ref_inventory(checkout, FINISH_FETCH_SCRATCH);
    if !advertised.is_empty() {
        let fetched = (|| -> Result<()> {
            let transferred = if transport_url != url {
                fetch_rewritten_scratch_inventory(
                    checkout,
                    remote,
                    &transport_url,
                    &advertised,
                    ssh_command,
                    proxy,
                )?
            } else {
                git_with_ssh(
                    checkout,
                    &[
                        "fetch",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-auto-maintenance",
                        "--force",
                        "--no-recurse-submodules",
                        &transport_url,
                        &format!("+refs/heads/*:{FINISH_FETCH_SCRATCH}*"),
                    ],
                    ssh_command,
                    proxy,
                )?;
                scratch_inventory(checkout)?
            };
            let transferred_expected: BTreeMap<String, String> = transferred
                .iter()
                .map(|(reference, head)| {
                    (
                        format!(
                            "{prefix}{}",
                            reference
                                .strip_prefix(FINISH_FETCH_SCRATCH)
                                .unwrap_or(reference)
                        ),
                        head.clone(),
                    )
                })
                .collect();
            if transferred_expected != expected {
                return Err(
                    "Git fetched a different head inventory than the metadata inventory"
                        .to_string(),
                );
            }
            Ok(())
        })();
        if let Err(error) = fetched {
            for reference in scratch_inventory(checkout).unwrap_or_default().keys() {
                let _ = git(checkout, &["update-ref", "-d", reference]);
            }
            return Err(error);
        }
    }
    if transport_url != url {
        // A rewrite is transport only. The recorded authority
        // must still hold before any fetched ref is adopted.
        if let Err(error) = assert_recorded_remote_authority(checkout, remote, url) {
            for reference in scratch_inventory(checkout).unwrap_or_default().keys() {
                let _ = git(checkout, &["update-ref", "-d", reference]);
            }
            return Err(error);
        }
    }
    let zero = "0".repeat(40);
    let mut updates: Vec<String> = vec!["start".to_string()];
    for (reference, new_head) in &expected {
        let old_head = existing.get(reference).unwrap_or(&zero);
        if old_head != new_head {
            updates.push(format!("update {reference} {new_head} {old_head}"));
        }
    }
    for (reference, old_head) in &existing {
        if !expected.contains_key(reference) {
            updates.push(format!("delete {reference} {old_head}"));
        }
    }
    if updates.len() > 1 {
        updates.push("prepare".to_string());
        updates.push("commit".to_string());
        updates.push(String::new());
        git_stdin(checkout, &["update-ref", "--stdin"], &updates.join("\n"))?;
    }
    for reference in scratch_inventory(checkout).unwrap_or_default().keys() {
        let _ = git(checkout, &["update-ref", "-d", reference]);
    }
    if ref_inventory(checkout, &prefix)? != expected {
        return Err(
            "Git fetched a different head inventory than the metadata inventory".to_string(),
        );
    }
    Ok(())
}

/// One checkout's (or nested worktree's) commit accounting (#1364).
#[derive(Clone)]
pub(crate) struct AccountingEntry {
    pub(crate) checkout: String,
    pub(crate) landed: Vec<(String, String)>,
    pub(crate) opened: Vec<(String, String)>,
    pub(crate) unaccounted: Vec<(String, String)>,
    pub(crate) bundle_ref: Option<String>,
}

fn listed_worktrees(repository: &Path) -> Result<Vec<PathBuf>> {
    Ok(git_worktree_records(repository, false)?
        .iter()
        .filter_map(crate::git_storage_state::worktree_record_path)
        .collect())
}

fn is_ancestor(path: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let resolved = fetched_tracking_tip(path, descendant).unwrap_or_else(|| descendant.to_string());
    let result = git_run(
        path,
        &["merge-base", "--is-ancestor", ancestor, &resolved],
        false,
    )?;
    if result.code != 0 && result.code != 1 {
        return Err(format!(
            "cannot compare {ancestor} with {descendant}: {}",
            result.stderr.trim()
        ));
    }
    Ok(result.code == 0)
}

/// Run `git patch-id --stable` over one prepared patch stream (#1488).
fn git_patch_id(path: &Path, input: &str) -> Result<String> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut command = Command::new("git");
    command
        .args([
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-C",
        ])
        .arg(path)
        .args(["patch-id", "--stable"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") {
            command.env(key, value);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    judge_git_network(&mut command, &["patch-id", "--stable"])?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|error| format!("cannot execute Git: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Git refused in {}: git patch-id --stable: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Patch-id by commit for every non-merge commit one log pass names.
fn patch_ids(
    path: &Path,
    log_args: &[String],
) -> Result<std::collections::HashMap<String, String>> {
    let mut args: Vec<String> = vec![
        "log".to_string(),
        "-p".to_string(),
        "--no-merges".to_string(),
        "--format=commit %H".to_string(),
    ];
    args.extend(log_args.iter().cloned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let logged = git(path, &refs)?;
    if logged.trim().is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let patched = git_patch_id(path, &logged)?;
    let mut found = std::collections::HashMap::new();
    for line in patched.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(patch_id), Some(commit)) = (parts.next(), parts.next()) {
            if is_sha(commit) {
                found.insert(commit.to_string(), patch_id.to_string());
            }
        }
    }
    Ok(found)
}

fn commit_patch_ids(
    path: &Path,
    commits: &[String],
) -> Result<std::collections::HashMap<String, String>> {
    if commits.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let mut args: Vec<String> = vec!["--no-walk".to_string()];
    args.extend(commits.iter().cloned());
    patch_ids(path, &args)
}

/// Candidates whose patch-id appears on any published ref, in one pass.
fn published_patch_equivalents(
    path: &Path,
    remote: &str,
    head: &str,
    landed_ref: &str,
    candidate_patch_ids: &std::collections::HashMap<String, String>,
    merge_base: Option<&str>,
) -> Result<std::collections::HashSet<String>> {
    if candidate_patch_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut args: Vec<String> = vec![
        format!("--remotes={remote}"),
        "--not".to_string(),
        head.to_string(),
        "--not".to_string(),
        landed_ref.to_string(),
    ];
    if let Some(base) = merge_base {
        if is_sha(base) {
            args.push("--not".to_string());
            args.push(base.to_string());
        }
    }
    let remote_ids: std::collections::HashSet<String> =
        patch_ids(path, &args)?.into_values().collect();
    Ok(candidate_patch_ids
        .iter()
        .filter(|(_, patch_id)| remote_ids.contains(*patch_id))
        .map(|(commit, _)| commit.clone())
        .collect())
}

fn patch_equivalents(
    path: &Path,
    upstream: &str,
    head: &str,
) -> Result<std::collections::HashSet<String>> {
    // Git's own patch-id equivalence (`git cherry`), as in the Python edition.
    let resolved = fetched_tracking_tip(path, upstream).unwrap_or_else(|| upstream.to_string());
    let output = git(path, &["cherry", &resolved, head])?;
    let mut found = std::collections::HashSet::new();
    for line in output.lines() {
        if let Some(sha) = line.strip_prefix("- ") {
            let sha = sha.trim();
            if is_sha(sha) {
                found.insert(sha.to_string());
            }
        }
    }
    Ok(found)
}

fn classify_commits(
    name: &str,
    path: &Path,
    remote: &str,
    landed_ref: &str,
    head: &str,
    base: Option<&str>,
) -> Result<AccountingEntry> {
    let mut merge_base_opt: Option<String> = None;
    let candidates: Vec<String> = match base {
        Some(start) if is_sha(start) && is_ancestor(path, start, head)? => {
            git(path, &["rev-list", &format!("{start}..{head}")])?
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        }
        _ => {
            let resolved_landed =
                fetched_tracking_tip(path, landed_ref).unwrap_or_else(|| landed_ref.to_string());
            let merge_base = git_run(path, &["merge-base", head, &resolved_landed], false)?;
            let base_sha = merge_base.stdout.trim().to_string();
            if merge_base.code == 0 && is_sha(&base_sha) {
                merge_base_opt = Some(base_sha.clone());
                git(path, &["rev-list", &format!("{base_sha}..{head}")])?
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect()
            } else {
                git(path, &["rev-list", head])?
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect()
            }
        }
    };
    // Landed in one cherry pass, then open by exact containment; only
    // the rest pay for published patch equivalence, in one pass (#1488).
    let landed_eq = patch_equivalents(path, landed_ref, head)?;
    let mut subjects: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut verdict: std::collections::HashMap<String, &'static str> =
        std::collections::HashMap::new();
    let mut remaining: Vec<String> = Vec::new();
    for commit in &candidates {
        let subject = git(path, &["show", "-s", "--format=%s", commit])?
            .trim()
            .to_string();
        subjects.insert(commit.clone(), subject);
        if is_ancestor(path, commit, landed_ref)? || landed_eq.contains(commit) {
            verdict.insert(commit.clone(), "landed");
            continue;
        }
        let containing_refs = remote_refs_containing(path, remote, commit)?;
        let containing = containing_refs.join("\n");
        if containing.lines().any(|line| !line.is_empty()) {
            verdict.insert(commit.clone(), "open");
        } else {
            remaining.push(commit.clone());
        }
    }
    if !remaining.is_empty() {
        if merge_base_opt.is_none() {
            let resolved_landed =
                fetched_tracking_tip(path, landed_ref).unwrap_or_else(|| landed_ref.to_string());
            let merge_base = git_run(path, &["merge-base", head, &resolved_landed], false)?;
            let base_sha = merge_base.stdout.trim().to_string();
            if merge_base.code == 0 && is_sha(&base_sha) {
                merge_base_opt = Some(base_sha);
            }
        }
        let candidate_ids = commit_patch_ids(path, &remaining)?;
        let open_eq = published_patch_equivalents(
            path,
            remote,
            head,
            landed_ref,
            &candidate_ids,
            merge_base_opt.as_deref(),
        )?;
        for commit in &remaining {
            verdict.insert(
                commit.clone(),
                if open_eq.contains(commit) {
                    "open"
                } else {
                    "unaccounted"
                },
            );
        }
    }
    let mut entry = AccountingEntry {
        checkout: name.to_string(),
        landed: Vec::new(),
        opened: Vec::new(),
        unaccounted: Vec::new(),
        bundle_ref: None,
    };
    for commit in candidates {
        let subject = subjects.get(&commit).cloned().unwrap_or_default();
        match verdict.get(&commit).copied().unwrap_or("unaccounted") {
            "landed" => entry.landed.push((commit, subject)),
            "open" => entry.opened.push((commit, subject)),
            _ => entry.unaccounted.push((commit, subject)),
        }
    }
    Ok(entry)
}

/// Deduplicated (landed, open, unaccounted) totals, as in the Python edition.
pub(crate) fn accounting_totals(
    entries: &[AccountingEntry],
) -> (usize, usize, Vec<(String, String)>) {
    let mut landed = std::collections::HashSet::new();
    let mut opened = std::collections::HashSet::new();
    let mut unaccounted: Vec<(String, String)> = Vec::new();
    for entry in entries {
        for (sha, _) in &entry.landed {
            landed.insert(sha.clone());
        }
        for (sha, _) in &entry.opened {
            opened.insert(sha.clone());
        }
        for pair in &entry.unaccounted {
            if !unaccounted.iter().any(|(sha, _)| sha == &pair.0) {
                unaccounted.push(pair.clone());
            }
        }
    }
    for sha in landed.union(&opened).collect::<Vec<_>>() {
        unaccounted.retain(|(item, _)| item != sha);
    }
    let opened_only = opened.difference(&landed).count();
    unaccounted.sort();
    (landed.len(), opened_only, unaccounted)
}

pub(crate) fn accounting_refusal(slot: &str, entries: &[AccountingEntry]) -> String {
    let (landed, opened, unaccounted) = accounting_totals(entries);
    let mut text = format!(
        "slot {slot} has unaccounted commits: accounting landed={landed} open={opened} unaccounted={}",
        unaccounted.len()
    );
    for (sha, subject) in &unaccounted {
        text.push_str(&format!("\nunaccounted {sha} {subject}"));
    }
    text.push_str("\npublish or land every commit, or rerun finish with --discard-unaccounted to record and discard them");
    text
}

fn status_outside_paths(status: &str, prefixes: &[String]) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in status.lines() {
        let path: Option<String> =
            if let Some(rest) = line.strip_prefix("? ").or_else(|| line.strip_prefix("! ")) {
                Some(rest.to_string())
            } else if line.starts_with("1 ") || line.starts_with("2 ") {
                line.splitn(9, ' ')
                    .nth(8)
                    .map(|value| value.split('\t').next().unwrap_or_default().to_string())
            } else if line.starts_with("u ") {
                line.splitn(11, ' ')
                    .nth(10)
                    .map(|value| value.split('\t').next().unwrap_or_default().to_string())
            } else {
                None
            };
        let inside = path
            .as_deref()
            .map(|candidate| {
                prefixes.iter().any(|prefix| {
                    candidate == prefix
                        || candidate.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
                })
            })
            .unwrap_or(false);
        if !inside {
            kept.push(line);
        }
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    }
}

const PROVISIONED_EXACT_BYTES: u64 = 16 * 1024 * 1024;
const PROVISIONED_EXACT_FILES: u64 = 512;

fn sha256_regular(path: &Path) -> Result<String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut digest = Sha256::new();
    digest.update(&bytes);
    Ok(format!("{:x}", digest.finalize()))
}

fn mtime_ns(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

/// Describe one provisioned path exactly as the record stores it (#1369).
pub(crate) fn describe_provisioned(base: &Path, relative: &str) -> Result<Value> {
    let target = base.join(relative);
    let metadata = std::fs::symlink_metadata(&target)
        .map_err(|error| format!("cannot inspect {}: {error}", target.display()))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let dest = std::fs::read_link(&target)
            .map_err(|error| format!("cannot read link {}: {error}", target.display()))?;
        return Ok(json!({"path": relative, "kind": "symlink", "target": dest.to_string_lossy()}));
    }
    if file_type.is_dir() {
        let mut lines: Vec<String> = Vec::new();
        let mut file_count: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut max_mtime: i64 = 0;
        // Match Python's `os.walk`, which is depth-first: one
        // directory's sorted entries first, then each subdirectory in
        // sorted order, whole. A queue here hashed `vendor/a/b`
        // beside `vendor/c` in breadth order, so a recycle journal
        // one edition wrote refused in the other with nothing changed.
        fn visit(
            base: &Path,
            directory: &Path,
            lines: &mut Vec<String>,
            file_count: &mut u64,
            total_bytes: &mut u64,
            max_mtime: &mut i64,
        ) -> Result<()> {
            let mut names: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(directory)
                .map_err(|error| format!("cannot list {}: {error}", directory.display()))?
            {
                names.push(entry.map_err(|error| error.to_string())?.path());
            }
            names.sort();
            let mut subdirectories: Vec<PathBuf> = Vec::new();
            for child in names {
                let child_meta = std::fs::symlink_metadata(&child)
                    .map_err(|error| format!("cannot inspect {}: {error}", child.display()))?;
                *max_mtime = (*max_mtime).max(mtime_ns(&child_meta));
                let rel = child
                    .strip_prefix(base)
                    .map(|path| path.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let kind = child_meta.file_type();
                if kind.is_symlink() {
                    let dest = std::fs::read_link(&child).map_err(|error| {
                        format!("cannot read link {}: {error}", child.display())
                    })?;
                    lines.push(format!("{rel}\nsymlink\n{}", dest.to_string_lossy()));
                } else if kind.is_dir() {
                    lines.push(format!("{rel}\ndirectory"));
                    subdirectories.push(child);
                } else if kind.is_file() {
                    *file_count += 1;
                    *total_bytes += child_meta.len();
                    lines.push(format!("{rel}\nfile\n{}", sha256_regular(&child)?));
                } else {
                    lines.push(format!("{rel}\nother"));
                }
            }
            for subdirectory in subdirectories {
                visit(
                    base,
                    &subdirectory,
                    lines,
                    file_count,
                    total_bytes,
                    max_mtime,
                )?;
            }
            Ok(())
        }
        visit(
            base,
            &target,
            &mut lines,
            &mut file_count,
            &mut total_bytes,
            &mut max_mtime,
        )?;
        let mut digest = Sha256::new();
        digest.update(lines.join("\n").as_bytes());
        if file_count <= PROVISIONED_EXACT_FILES && total_bytes <= PROVISIONED_EXACT_BYTES {
            return Ok(
                json!({"path": relative, "kind": "directory", "sha256": format!("{:x}", digest.finalize())}),
            );
        }
        return Ok(json!({
            "path": relative,
            "kind": "directory",
            "file_count": file_count,
            "total_bytes": total_bytes,
            "max_mtime_ns": max_mtime,
        }));
    }
    if file_type.is_file() {
        return Ok(json!({"path": relative, "kind": "file", "sha256": sha256_regular(&target)?}));
    }
    Ok(json!({"path": relative, "kind": "file", "sha256": "other"}))
}

fn gitlink_paths(path: &Path) -> Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    for args in [
        vec!["ls-files", "--stage", "-z"],
        vec!["ls-tree", "-r", "-z", "HEAD"],
    ] {
        let output = git(path, &args)?;
        for record in output.split('\0') {
            if record.is_empty() {
                continue;
            }
            if let Some((metadata, sub_path)) = record.split_once('\t') {
                if metadata.starts_with("160000 ") && !found.iter().any(|item| item == sub_path) {
                    found.push(sub_path.to_string());
                }
            }
        }
    }
    Ok(found)
}

/// Whether a submodule worktree is populated: its `.git` directory, or a
/// gitfile whose gitdir resolves (#1774, as the Python edition's
/// `_submodule_worktree_populated`). A gitfile whose gitdir is gone is a
/// dangling gitlink: plain files, never probed as a repository.
pub(crate) fn submodule_worktree_populated(dir: &Path) -> bool {
    let git_entry = dir.join(".git");
    if git_entry.is_dir() {
        return true;
    }
    if !git_entry.is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&git_entry) else {
        return false;
    };
    let Some(target) = text.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let gitdir = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        dir.join(target)
    };
    gitdir.is_dir()
}

/// Whether `dir` holds a dangling gitlink, not a repository (#1774).
pub(crate) fn is_dangling_gitlink(dir: &Path) -> bool {
    dir.join(".git").is_file() && !submodule_worktree_populated(dir)
}

pub(crate) fn initialized_submodules(path: &Path) -> Result<Vec<String>> {
    let mut result: Vec<String> = Vec::new();
    let mut queue: Vec<String> = gitlink_paths(path)?;
    let mut index = 0;
    while index < queue.len() {
        let relative = queue[index].clone();
        index += 1;
        let nested = path.join(&relative);
        if !submodule_worktree_populated(&nested) {
            continue;
        }
        result.push(relative.clone());
        for child in gitlink_paths(&nested)? {
            queue.push(format!("{relative}/{child}"));
        }
    }
    Ok(result)
}

/// Record every untracked/ignored path provisioning made (#1369), except an
/// exact routed target link (#3472): that link is a kept cache link, and
/// recording it would make the next finish refuse a `cargo clean`, which
/// removes it until the next build. A foreign link a hook made stays recorded.
pub(crate) fn snapshot_provisioned(
    cfg: &crate::active_state::Cfg,
    path: &Path,
) -> Result<Vec<Value>> {
    let settings = crate::routed_link::Settings::from_cfg(cfg);
    let mut roots: Vec<(String, PathBuf)> = vec![(String::new(), path.to_path_buf())];
    for submodule in initialized_submodules(path)? {
        roots.push((submodule.clone(), path.join(submodule)));
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (prefix, root) in roots {
        let status = git(
            &root,
            &[
                "status",
                "--porcelain=v2",
                "--untracked-files=all",
                "--ignored=matching",
                "--",
                ".",
            ],
        )?;
        for line in status.lines() {
            if !line.starts_with("? ") && !line.starts_with("! ") {
                continue;
            }
            let Some(found) = status_line_path(line) else {
                continue;
            };
            let relative = if prefix.is_empty() {
                found.trim_end_matches('/').to_string()
            } else {
                format!("{prefix}/{}", found.trim_end_matches('/'))
            };
            if seen.contains(&relative) {
                continue;
            }
            if let Ok(entry) = describe_provisioned(path, &relative) {
                if entry.get("kind").and_then(Value::as_str) == Some("symlink")
                    && crate::routed_link::exact_routed_link_with(&settings, path, &relative)
                {
                    continue;
                }
                seen.push(relative);
                entries.push(entry);
            }
        }
    }
    entries.sort_by(|left, right| {
        left.get("path")
            .and_then(Value::as_str)
            .cmp(&right.get("path").and_then(Value::as_str))
    });
    Ok(entries)
}

/// Name a changed provisioned path and how to restore it (#1686),
/// mirroring the Python edition's `_provisioned_changed_refusal`.
pub(crate) fn provisioned_changed_refusal(name: &str, entry: &Value) -> String {
    let path = entry
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = entry
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (recorded, restore) = if kind == "symlink" {
        let target = entry
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or_default();
        (
            format!("recorded symlink -> {target}"),
            format!("recreate it exactly with: ln -s {target} {path}"),
        )
    } else if kind == "directory" {
        (
            "recorded directory".to_string(),
            "restore the directory exactly as provisioning left it (same files, contents and links)".to_string(),
        )
    } else {
        let sha = entry
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        (
            format!("recorded file sha256 {sha}"),
            "restore the file exactly as provisioning left it (same bytes)".to_string(),
        )
    };
    format!(
        "checkout {name} provisioned path changed: {path} ({recorded}); {restore}, or re-run the slot's post-provision hooks and rerun finish. A changed or deleted provisioned path is not covered by --archive-ignored or --discard-ignored, because provisioning recorded its exact state"
    )
}

pub(crate) fn provisioned_unchanged(path: &Path, entry: &Value) -> bool {
    let Some(relative) = entry.get("path").and_then(Value::as_str) else {
        return false;
    };
    describe_provisioned(path, relative)
        .map(|current| current == *entry)
        .unwrap_or(false)
}

pub(crate) fn status_line_path(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("? ").or_else(|| line.strip_prefix("! ")) {
        return Some(rest.to_string());
    }
    if line.starts_with("1 ") || line.starts_with("2 ") {
        return line
            .splitn(9, ' ')
            .nth(8)
            .map(|value| value.split('\t').next().unwrap_or_default().to_string());
    }
    if line.starts_with("u ") {
        return line
            .splitn(11, ' ')
            .nth(10)
            .map(|value| value.split('\t').next().unwrap_or_default().to_string());
    }
    None
}

/// Drop status lines covered by tolerated provisioned paths (#1369).
pub(crate) fn status_outside_provisioned(
    status: &str,
    tolerated: &[String],
    allowlist: &[String],
) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in status.lines() {
        let Some(found) = status_line_path(line) else {
            kept.push(line);
            continue;
        };
        let clean = found.trim_end_matches('/');
        let mut covered = tolerated.iter().any(|item| {
            clean == item
                || clean.starts_with(&format!("{}/", item.trim_end_matches('/')))
                || item.starts_with(&format!("{clean}/"))
        });
        if !covered {
            let parts: Vec<String> = clean
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect();
            'patterns: for pattern in allowlist {
                let pattern_parts: Vec<String> = pattern
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
                for end in 1..=parts.len() {
                    if glob_parts_match(&pattern_parts, &parts[..end]) {
                        covered = true;
                        break 'patterns;
                    }
                }
            }
        }
        if !covered {
            kept.push(line);
        }
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    }
}

pub(crate) fn unpushed_refusal(
    checkout_path: &Path,
    checkout: &Value,
    head: &str,
) -> Result<String> {
    let name = checkout
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remote = checkout
        .get("remote")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let branch = checkout
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let same_named = format!("refs/remotes/{remote}/{branch}");
    if fetched_tracking_tip(checkout_path, &same_named).is_some() {
        return Ok(format!(
            "checkout {name} HEAD {head} is not reachable from any refs/remotes/{remote}/* ref. A same-named remote ref exists but does not contain it; publish the branch before finishing"
        ));
    }
    let shown = git_run(
        checkout_path,
        &["show-ref", "--verify", "--quiet", &same_named],
        false,
    )?;
    if shown.code != 0 && shown.code != 1 {
        return Err(format!(
            "cannot determine whether ref {same_named} exists: {}",
            shown.stderr.trim()
        ));
    }
    let base = format!(
        "checkout {name} HEAD {head} is not reachable from any refs/remotes/{remote}/* ref"
    );
    if shown.code == 1 {
        return Ok(format!(
            "{base}. A same-named remote ref does not exist; publish the branch before finishing"
        ));
    }
    let touched_output = git(
        checkout_path,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-m",
            "-z",
            head,
        ],
    )?;
    let mut touched: Vec<String> = Vec::new();
    for path in touched_output.split('\0') {
        if !path.is_empty() && !touched.iter().any(|existing| existing == path) {
            touched.push(path.to_string());
        }
    }
    let raw_checkout = checkout_path.to_string_lossy().into_owned();
    let shown_checkout = if raw_checkout.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-'
            )
    }) {
        raw_checkout
    } else {
        format!("'{}'", raw_checkout.replace('\'', "'\\''"))
    };
    let mut command =
        format!("git --literal-pathspecs -C {shown_checkout} diff {head} {same_named} --");
    for path in &touched {
        command.push(' ');
        if path.chars().any(|ch| ch.is_whitespace()) {
            command.push_str(&format!("'{}'", path.replace('\'', "'\\''")));
        } else {
            command.push_str(path);
        }
    }
    Ok(format!(
        "{base}. Same-named remote ref {same_named} exists, so there are two opposite readings: this commit is genuinely unpushed, or the remote branch was rebased and this local tip is stale. Do not force-push based on this refusal. Run `{command}`; empty output means the touched content is already present at the remote tip"
    ))
}

/// The checkout safety proof with a finish/remove ignored judgment
/// (#1686): `ignored_mode` plus `ignored_sink` for a finish decision,
/// or `expected` triples for a remove recheck of a recorded one.
/// `refresh_remote` is finish's fetch, as in Python; recycle passes
/// false (#3137), because its caller fetches first and the accounting
/// must judge the local remote-tracking refs exactly as they stand, and a
/// slot declared offline at create passes false (#3493, see
/// `slot_offline_reason`). Every caller says which it is: a wrapper that
/// hard-coded `true` once let `recover-unbound-owner` probe a remote its
/// slot had declared unreachable.
#[allow(clippy::too_many_arguments)]
pub(crate) fn assert_checkout_safe_judged(
    cfg: &Cfg,
    config: &Value,
    checkout: &Value,
    repository: &Path,
    accounting: Option<&mut Vec<AccountingEntry>>,
    ignored_mode: crate::remove_write::IgnoredMode,
    ignored_sink: Option<&mut BTreeMap<String, Vec<crate::remove_write::IgnoredFile>>>,
    expected: Option<&[(String, u64, String)]>,
    refresh_remote: bool,
) -> Result<Value> {
    let name = checkout
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let raw_path = checkout
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = stored_path(cfg, raw_path, "checkout path")?;
    let head = verify_existing_worktree(repository, &path)?;
    let branch = checkout_branch(&path)?;
    let recorded_branch = checkout
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if branch != recorded_branch {
        return Err(format!(
            "checkout {name} branch changed: expected {recorded_branch}, found {branch}"
        ));
    }
    let mut operation_args: Vec<&str> = vec!["rev-parse"];
    for name_ref in OPERATION_STATE_NAMES {
        operation_args.push("--git-path");
        operation_args.push(name_ref);
    }
    let operations = git(&path, &operation_args)?;
    let operation_lines: Vec<&str> = operations.lines().collect();
    if operation_lines.len() != OPERATION_STATE_NAMES.len() {
        return Err("Git returned an incomplete operation-path inventory".to_string());
    }
    for raw in &operation_lines {
        let candidate = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            path.join(raw)
        };
        if candidate.exists() || candidate.is_symlink() {
            return Err(format!(
                "checkout {name} has an unfinished Git operation: {}",
                candidate.display()
            ));
        }
    }
    let common = common_directory(&path)?;
    let grafts = common.join("info").join("grafts");
    if grafts.exists() || grafts.is_symlink() {
        return Err(format!("checkout uses graft history: {}", grafts.display()));
    }
    let shallow = common.join("shallow");
    if shallow.exists() || shallow.is_symlink() {
        return Err(format!(
            "checkout uses shallow history: {}",
            shallow.display()
        ));
    }
    let replacements = git(
        &path,
        &["for-each-ref", "--format=%(refname)", "refs/replace/"],
    )?;
    if !replacements.trim().is_empty() {
        return Err(format!(
            "checkout contains replacement refs: {}",
            replacements.lines().next().unwrap_or_default()
        ));
    }
    // One `-v` listing answers both questions: a lowercase tag is the
    // assume-unchanged form, and `S` is skip-worktree, exactly what the
    // separate `-t` listing reported. Assume-unchanged is reported
    // first, as when the two listings were separate (#1284).
    let listed = git(&path, &["ls-files", "-v"])?;
    for line in listed.lines() {
        if line
            .chars()
            .next()
            .map(|ch| ch.is_ascii_lowercase())
            .unwrap_or(false)
        {
            return Err(format!(
                "checkout has assume-unchanged index state: {}",
                line.get(2..).unwrap_or_default()
            ));
        }
    }
    for line in listed.lines() {
        if let Some(rest) = line.strip_prefix("S ") {
            return Err(format!("checkout has skip-worktree index state: {rest}"));
        }
    }
    let globs = cache_globs_for(config, &name);
    assert_cache_policy_untracked(&path, &name, &globs)?;
    let mut status_args: Vec<String> = vec![
        "status".to_string(),
        "--porcelain=v2".to_string(),
        "--untracked-files=all".to_string(),
        "--ignored=matching".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    for pattern in &globs {
        status_args.push(format!(":(exclude,glob){pattern}"));
        status_args.push(format!(":(exclude,glob){pattern}/**"));
    }
    let status_refs: Vec<&str> = status_args.iter().map(String::as_str).collect();
    let mut status = git(&path, &status_refs)?;
    // An exact routed link (#3472) is the kept cache link it is, not
    // ignored content; any other ignored symlink still reads as before.
    status = crate::routed_link::status_outside_routed_links(config, &path, &status);
    let mut nested_prefixes: Vec<String> = Vec::new();
    if accounting.is_some() && !status.is_empty() {
        // A nested linked worktree is a checkout boundary, not dirt (#1364).
        for listed in listed_worktrees(repository)? {
            if listed != path {
                if let Ok(relative) = listed.strip_prefix(&path) {
                    nested_prefixes.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        if !nested_prefixes.is_empty() {
            status = status_outside_paths(&status, &nested_prefixes);
        }
    }
    let provisioned: Vec<Value> = checkout
        .get("provisioned")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let allowlist: Vec<String> = config
        .get("provisioned_allowlist")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let tolerated: Vec<String> = provisioned
        .iter()
        .filter(|entry| provisioned_unchanged(&path, entry))
        .filter_map(|entry| {
            entry
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    if !status.is_empty() && (!provisioned.is_empty() || !allowlist.is_empty()) {
        status = status_outside_provisioned(&status, &tolerated, &allowlist);
    }
    for entry in &provisioned {
        if !provisioned_unchanged(&path, entry) {
            return Err(provisioned_changed_refusal(&name, entry));
        }
    }
    assert_no_foreign_link_at_cache_path(
        config,
        &path,
        &name,
        &globs,
        &tolerated,
        &nested_prefixes,
    )?;
    if let Some(expected) = expected {
        // A remove recheck of a finish-recorded decision (#1686).
        let collected = crate::remove_write::ignored_files_outside_caches(config, &name, &path)?;
        let mut filtered =
            crate::remove_write::finish_ignored_subset(collected, &tolerated, &allowlist);
        filtered.retain(|item| {
            !nested_prefixes.iter().any(|prefix| {
                item.path == *prefix
                    || item
                        .path
                        .starts_with(&format!("{}/", prefix.trim_end_matches('/')))
            })
        });
        if crate::remove_write::ignored_triples(&filtered) != expected {
            return Err(format!(
                "checkout {name} gitignored files changed after finish recorded them: {}; restore the recorded files exactly (path, size and sha256 in the handoff) and rerun remove",
                crate::remove_write::ignored_diff(expected, &crate::remove_write::ignored_triples(&filtered), &path)
            ));
        }
        status = status
            .lines()
            .filter(|line| !line.starts_with("! "))
            .collect::<Vec<_>>()
            .join("\n");
        if !status.is_empty() {
            status.push('\n');
        }
    } else if !status.is_empty() && ignored_mode != crate::remove_write::IgnoredMode::Refuse {
        // Finish with --archive-ignored/--discard-ignored (#1686): only
        // ignored lines may remain; tracked or untracked work refuses.
        let blocking: Vec<&str> = status
            .lines()
            .filter(|line| !line.starts_with("! "))
            .collect();
        if let Some(first) = blocking.first() {
            return Err(format!(
                "checkout {name} is dirty or has untracked/ignored files ({first}); --archive-ignored and --discard-ignored cover gitignored files only: commit intended work and publish it before finishing; keep a handoff out of commits (use write-handoff)"
            ));
        }
        let collected = crate::remove_write::ignored_files_outside_caches(config, &name, &path)?;
        let mut filtered =
            crate::remove_write::finish_ignored_subset(collected, &tolerated, &allowlist);
        filtered.retain(|item| {
            !nested_prefixes.iter().any(|prefix| {
                item.path == *prefix
                    || item
                        .path
                        .starts_with(&format!("{}/", prefix.trim_end_matches('/')))
            })
        });
        if !filtered.is_empty() {
            if let Some(sink) = ignored_sink {
                sink.insert(name.clone(), filtered);
            }
        }
        status = String::new();
    }
    if !status.is_empty() {
        let first = status.lines().next().unwrap_or_default();
        return Err(format!(
            "checkout {name} is dirty or has untracked/ignored files ({first}); commit intended work and publish it before finishing; keep a handoff out of commits (use write-handoff)"
        ));
    }
    let remote = checkout
        .get("remote")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (authority_sha, url) = remote_authority(&path, &remote)?;
    let recorded_sha = checkout
        .get("remote_url_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if authority_sha != recorded_sha {
        return Err(format!(
            "checkout {name} remote {remote} URL changed; preserve the checkout for inspection"
        ));
    }
    let landed_ref = checkout
        .get("landed_ref")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let proof = proof_for_url_digest(&authority_sha)?;
    if proof.is_none() && refresh_remote {
        fetch_remote(
            &path,
            &remote,
            &landed_ref,
            &url,
            cfg.ssh_command(&remote).as_deref(),
        )?;
        let (after_sha, _after_url) = remote_authority(&path, &remote)?;
        if after_sha != authority_sha {
            return Err(format!(
                "remote {remote:?} changed after authority was captured; preserve the checkout and restore its recorded remote"
            ));
        }
    }
    let remote_refs: Vec<String> = remote_refs_containing(&path, &remote, &head)?;
    if let Some(sink) = accounting {
        // Per-commit accounting (#1364) replaces the HEAD-only gates.
        let start_point = checkout
            .get("start_point")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        sink.push(classify_commits(
            &name,
            &path,
            &remote,
            &landed_ref,
            &head,
            Some(&start_point),
        )?);
        let mut updated = checkout.clone();
        if let Some(object) = updated.as_object_mut() {
            object.insert("head".to_string(), json!(head));
            object.insert("containing_remote_refs".to_string(), json!(remote_refs));
        }
        return Ok(updated);
    }
    if remote_refs.is_empty() {
        return Err(unpushed_refusal(&path, checkout, &head)?);
    }
    let resolved_landed = match &proof {
        Some(proof) => {
            // Landed ancestry against the proof-listed tip (#2947).
            let branch = landed_ref
                .strip_prefix(&format!("refs/remotes/{remote}/"))
                .unwrap_or_default();
            proof
                .refs
                .get(&format!("refs/heads/{branch}"))
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "remote proof does not list landed branch {branch:?} for \
                         checkout {name}; capture a fresh proof or run where \
                         the tool can reach the remote"
                    )
                })?
        }
        None => fetched_tracking_tip(&path, &landed_ref).unwrap_or_else(|| landed_ref.clone()),
    };
    let verify = git_run(
        &path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{resolved_landed}^{{commit}}"),
        ],
        false,
    )?;
    if verify.code != 0 {
        return Err(format!(
            "cannot verify landed ref {landed_ref} in checkout {name}"
        ));
    }
    let ancestor = git_run(
        &path,
        &["merge-base", "--is-ancestor", &head, &resolved_landed],
        false,
    )?;
    if ancestor.code != 0 && ancestor.code != 1 {
        return Err(format!(
            "cannot compare checkout HEAD {head} with landed ref {landed_ref}: {}",
            ancestor.stderr.trim()
        ));
    }
    if ancestor.code == 1 {
        return Err(format!(
            "checkout {name} HEAD {head} is not an ancestor of configured landed ref {landed_ref}; no PR label or status substitutes for ancestry"
        ));
    }
    let mut updated = checkout.clone();
    if let Some(object) = updated.as_object_mut() {
        object.insert("head".to_string(), json!(head));
        object.insert("containing_remote_refs".to_string(), json!(remote_refs));
    }
    Ok(updated)
}

pub(crate) fn record_layout(cfg: &Cfg, record: &Value) -> Result<String> {
    let layout = record
        .get("layout")
        .and_then(Value::as_str)
        .unwrap_or(&cfg.layout)
        .to_string();
    if !matches!(layout.as_str(), "nested" | "flat") {
        return Err(format!(
            "invalid layout {}; expected 'nested' or 'flat'",
            py_repr(&layout)
        ));
    }
    Ok(layout)
}

pub(crate) fn assert_record_paths(cfg: &Cfg, record: &Value) -> Result<()> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let recorded_root: Option<PathBuf> = if slot_type == "validate" {
        crate::active_state::decode_recorded_validate_root(
            record.get("validate_root"),
            "record",
            slot_type,
        )?
    } else {
        None
    };
    // The row's own root resolves it (#2698), as in Python: a legacy
    // row must not anchor symlink checks at the configured scratch.
    let owned_cfg;
    let cfg = if slot_type == "validate" {
        owned_cfg = {
            let mut cloned = cfg.clone();
            cloned.validate_root = recorded_root.clone();
            cloned
        };
        &owned_cfg
    } else {
        cfg
    };
    let slot_dir =
        crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded_root.as_deref())?;
    if slot_type == "validate" {
        if let Some(root) = recorded_root.as_ref().or(cfg.validate_root.as_ref()) {
            ensure_no_symlink_components(root, &slot_dir, "slot")?;
        } else {
            ensure_no_symlink_components(&cfg.root, &slot_dir, "slot")?;
        }
    } else {
        ensure_no_symlink_components(&cfg.root, &slot_dir, "slot")?;
    }
    let layout = record_layout(cfg, record)?;
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if layout == "flat" && checkouts.len() != 1 {
        return Err(format!(
            "slot {slot} has multiple checkouts under flat layout"
        ));
    }
    for checkout in &checkouts {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        validate_name(name, "checkout name")?;
        let remote = checkout
            .get("remote")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let expected_landed = landed_ref_for_remote(cfg, remote)?;
        if checkout.get("landed_ref").and_then(Value::as_str) != Some(expected_landed.as_str()) {
            return Err(format!(
                "slot {slot} checkout {name} differs from configured authority"
            ));
        }
        let vcs = checkout.get("vcs").and_then(Value::as_str).unwrap_or("git");
        let recorded_path = checkout
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // Eden mounts live outside the project since #1730; in-slot
        // rows created before it (<slot>/checkout, or the legacy
        // <slot>/<name> form) stay readable, exactly as Python's
        // `_assert_record_paths` and the active-state reader accept
        // them. The journal reader uses this copy, so without the
        // dispatch a finish journal carrying an in-slot Eden
        // checkout refused the whole Rust audit (#3478
        // eden-buck-out-clean).
        if vcs == "eden" {
            let mount = crate::active_state::eden_mount_path(cfg, slot, slot_type);
            if recorded_path == mount.to_string_lossy() {
                let actual = stored_path(cfg, recorded_path, "checkout path")?;
                if actual != mount {
                    return Err(format!("slot {slot} checkout path identity changed"));
                }
                continue;
            }
        }
        let mut expected_abs = if vcs == "eden" {
            slot_dir.join("checkout")
        } else if layout == "flat" {
            slot_dir.clone()
        } else {
            slot_dir.join(name)
        };
        if vcs == "eden" {
            let legacy = if layout == "flat" {
                slot_dir.clone()
            } else {
                slot_dir.join(name)
            };
            if recorded_path == crate::active_state::stored_spelling(cfg, &legacy)? {
                expected_abs = legacy;
            }
        }
        if slot_type == "validate" {
            if let Some(root) = recorded_root.as_ref().or(cfg.validate_root.as_ref()) {
                ensure_no_symlink_components(root, &expected_abs, "checkout")?;
            } else {
                ensure_no_symlink_components(&cfg.root, &expected_abs, "checkout")?;
            }
        } else {
            ensure_no_symlink_components(&cfg.root, &expected_abs, "checkout")?;
        }
        let expected_relative = match &recorded_root {
            Some(root) if expected_abs.starts_with(root) => {
                expected_abs.to_string_lossy().into_owned()
            }
            _ => crate::active_state::stored_spelling(cfg, &expected_abs)?,
        };
        if recorded_path != expected_relative {
            return Err(format!(
                "slot {slot} checkout {name} path does not match its slot: {} != {}",
                py_repr(recorded_path),
                py_repr(&expected_relative)
            ));
        }
        let actual = stored_path(cfg, recorded_path, "checkout path")?;
        if actual != expected_abs {
            return Err(format!("slot {slot} checkout path identity changed"));
        }
        // An Eden backing lives outside the project by design
        // (#1204), so it never takes the Git sibling rule.
        if vcs != "eden" {
            let repository_raw = checkout
                .get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default();
            stored_repository_path(cfg, repository_raw)?;
        }
    }
    Ok(())
}

pub(crate) fn assert_slot_contents(cfg: &Cfg, record: &Value) -> Result<PathBuf> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let recorded = if slot_type == "validate" {
        crate::active_state::decode_recorded_validate_root(
            record.get("validate_root"),
            "record",
            slot_type,
        )?
    } else {
        None
    };
    let slot_dir =
        crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded.as_deref())?;
    let metadata = std::fs::symlink_metadata(&slot_dir);
    let unsafe_dir = match &metadata {
        Ok(found) => !found.is_dir() || found.file_type().is_symlink(),
        Err(_) => true,
    };
    if unsafe_dir {
        return Err(format!(
            "slot directory is missing or unsafe: {}",
            slot_dir.display()
        ));
    }
    let image_record = cfg
        .control
        .join("slot-images")
        .join(slot_type)
        .join(slot)
        .join("IMAGE.json");
    if image_record.exists() || image_record.is_symlink() {
        return Err(format!(
            "slot {slot} is image-backed; finish stays with the Python edition for image-backed slots"
        ));
    }
    let layout = record_layout(cfg, record)?;
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if layout == "flat" {
        if checkouts.len() != 1 {
            return Err(format!(
                "slot {slot} does not have exactly one checkout under flat layout"
            ));
        }
        // The row's own spelling (#2698), as Python: a scratch flat
        // slot is absolute, a legacy one project-relative, and an
        // Eden checkout names its outside mount or an in-slot form.
        let checkout = &checkouts[0];
        let mut expected = Vec::new();
        if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
            expected.push(
                crate::active_state::eden_mount_path(cfg, slot, slot_type)
                    .to_string_lossy()
                    .into_owned(),
            );
            for form in [slot_dir.join("checkout"), slot_dir.clone()] {
                expected.push(crate::active_state::record_stored_spelling(
                    cfg,
                    &form,
                    recorded.as_deref(),
                )?);
            }
        } else {
            expected.push(crate::active_state::record_stored_spelling(
                cfg,
                &slot_dir,
                recorded.as_deref(),
            )?);
        }
        if !checkout
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| expected.iter().any(|form| form == path))
        {
            return Err(format!(
                "slot {slot} checkout path does not equal the flat slot root"
            ));
        }
        return Ok(slot_dir);
    }
    let expected_names: Vec<String> = checkouts
        .iter()
        .filter_map(|checkout| {
            checkout
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let mut allowed: Vec<String> = expected_names.clone();
    if slot_type == "agent" {
        allowed.push("HANDOFF.md".to_string());
    }
    if slot_type == "validate" {
        allowed.push("cargo-home".to_string());
    }
    let entries = std::fs::read_dir(&slot_dir).map_err(|error| {
        format!(
            "cannot inspect slot directory {}: {error}",
            slot_dir.display()
        )
    })?;
    let mut actual: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot inspect slot directory {}: {error}",
                slot_dir.display()
            )
        })?;
        actual.push(entry.file_name().to_string_lossy().into_owned());
    }
    let extras: Vec<&String> = actual
        .iter()
        .filter(|name| !allowed.iter().any(|item| item == *name))
        .collect();
    let missing: Vec<&String> = expected_names
        .iter()
        .filter(|name| !actual.iter().any(|item| item == *name))
        .collect();
    if !extras.is_empty() || !missing.is_empty() {
        let mut details: Vec<String> = Vec::new();
        if !extras.is_empty() {
            details.push(format!(
                "unexpected entries {}",
                extras
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !missing.is_empty() {
            details.push(format!(
                "missing checkouts {}",
                missing
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Err(format!(
            "slot directory does not match its record: {}",
            details.join("; ")
        ));
    }
    Ok(slot_dir)
}

/// Longest create-time offline reason, in characters, an offline slot's
/// finish quotes (#3493); longer text is cut with `...`.
const OFFLINE_LIMITATION_REASON_LIMIT: usize = 200;

/// The offline reason in a verified event list for one slot lifetime.
///
/// Newest first; only a `slot-created` active-state event for this slot
/// whose recorded `created_at` equals the active record's counts, so an
/// earlier slot of the same name never lends its declaration. A
/// missing or blank reason answers `None`.
pub(crate) fn offline_reason_in_events(
    events: &[Value],
    slot: &str,
    created_at: &str,
) -> Option<String> {
    for event in events.iter().rev() {
        if event.get("kind").and_then(Value::as_str) != Some("active-state-recorded") {
            continue;
        }
        let Some(payload) = event.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if payload.get("action").and_then(Value::as_str) != Some("slot-created")
            || payload.get("slot").and_then(Value::as_str) != Some(slot)
        {
            continue;
        }
        let Some(created) = payload.get("record").and_then(Value::as_object) else {
            continue;
        };
        if created.get("created_at").and_then(Value::as_str) != Some(created_at) {
            continue;
        }
        return payload
            .get("evidence")
            .and_then(|evidence| evidence.get("offline_reason"))
            .and_then(Value::as_str)
            .filter(|reason| !python_strip(reason).is_empty())
            .map(str::to_string);
    }
    None
}

/// The reason this slot was declared offline at create, or `None` (#3493).
///
/// Mirrors the Python `_slot_offline_reason`: `create --offline-reason`
/// records the reason only in the `slot-created` event's evidence, the
/// event chain is the registry's own append-only history (read-only to a
/// slot box), and an unreadable or unverifiable chain, a registry with no
/// derived event log, or a slot created online all answer `None`, so the
/// caller keeps the authoritative remote checks.
pub(crate) fn slot_offline_reason(cfg: &Cfg, record: &Value) -> Option<String> {
    let machine = record.get("machine").and_then(Value::as_str)?;
    let slot = record.get("slot").and_then(Value::as_str)?;
    let created_at = record.get("created_at").and_then(Value::as_str)?;
    validate_name(machine, "machine").ok()?;
    let directory = cfg.control.join(format!("EVENTS.{machine}"));
    if !matches!(
        crate::global_state::event_log_status(&directory),
        crate::global_state::EventLogStatus::Derived
    ) {
        return None;
    }
    let events = crate::global_state::load_event_chain_filtered(
        &directory,
        machine,
        &["active-state-recorded"],
    )
    .ok()?;
    offline_reason_in_events(&events, slot, created_at)
}

/// Python's `str.isspace` for one character: Unicode `White_Space` plus the
/// four ASCII separators U+001C..U+001F that Python also counts.
fn python_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

fn python_strip(text: &str) -> &str {
    text.trim_matches(python_space)
}

/// `" ".join(reason.split())`, cut to the limit with `...` (characters).
fn offline_reason_shown(reason: &str) -> String {
    let shown = reason
        .split(python_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if shown.chars().count() > OFFLINE_LIMITATION_REASON_LIMIT {
        let mut cut: String = shown
            .chars()
            .take(OFFLINE_LIMITATION_REASON_LIMIT - 3)
            .collect();
        cut.push_str("...");
        cut
    } else {
        shown
    }
}

/// The handoff limitation an offline slot's `verb` records (#3493): `finish`,
/// or `recovery` for `recover-unbound-owner`.
pub(crate) fn offline_limitation(reason: &str, verb: &str) -> String {
    format!(
        "slot declared offline at create ({}): {verb} made no remote probe, so commit accounting rests on the checkout's recorded remote-tracking refs, not on a fresh listing of the remote",
        offline_reason_shown(reason)
    )
}

/// What an offline slot's finish says when commits are unaccounted (#3493).
pub(crate) fn offline_unaccounted_remedy(reason: &str) -> String {
    format!(
        "state: REFUSED -- no handoff was recorded. This slot was declared offline at create ({}), so finish asked the remote nothing: only the remote-tracking refs the checkout already holds count as published. remedy: publish the named commits and refresh those refs where the network is reachable (for example run `git push` and `git fetch` in the checkout through the team's network route), or rerun finish with --discard-unaccounted to keep them in a verified local bundle and record their SHAs",
        offline_reason_shown(reason)
    )
}

/// Gather finish accounting for one record (preconditions + classify).
fn gather_finish_accounting(
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    slot_path: &Path,
) -> Result<(Vec<Value>, Vec<AccountingEntry>)> {
    let (final_checkouts, entries, _ignored) = gather_finish_accounting_judged(
        cfg,
        config,
        record,
        slot_path,
        crate::remove_write::IgnoredMode::Refuse,
        true,
    )?;
    Ok((final_checkouts, entries))
}

#[allow(clippy::type_complexity)]
pub(crate) fn gather_finish_accounting_judged(
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    slot_path: &Path,
    ignored_mode: crate::remove_write::IgnoredMode,
    refresh_remote: bool,
) -> Result<(
    Vec<Value>,
    Vec<AccountingEntry>,
    BTreeMap<String, Vec<crate::remove_write::IgnoredFile>>,
)> {
    // #3493: a slot declared offline at create is not asked for a remote
    // listing it already said it cannot give. What stands in for it is the
    // checkout's recorded remote-tracking refs, read as `unpushed` reads
    // them without a refresh, plus the remote identity digest recorded at
    // create, which the checkout judgement still compares first. A commit
    // those refs don't contain stays unaccounted; nothing here reads "could
    // not ask" as "contained".
    let refresh_remote = refresh_remote && slot_offline_reason(cfg, record).is_none();
    let mut entries: Vec<AccountingEntry> = Vec::new();
    let mut final_checkouts: Vec<Value> = Vec::new();
    let checkouts_now = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let recorded_paths: Vec<PathBuf> = checkouts_now
        .iter()
        .map(|checkout| {
            stored_path(
                cfg,
                checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "checkout path",
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut ignored_sink: BTreeMap<String, Vec<crate::remove_write::IgnoredFile>> = BTreeMap::new();
    for checkout in &checkouts_now {
        let repository_raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (_stored, repository) = stored_repository_path(cfg, repository_raw)?;
        final_checkouts.push(assert_checkout_safe_judged(
            cfg,
            config,
            checkout,
            &repository,
            Some(&mut entries),
            ignored_mode,
            Some(&mut ignored_sink),
            None,
            refresh_remote,
        )?);
        let remote = checkout
            .get("remote")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let landed_ref = checkout
            .get("landed_ref")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let checkout_name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        for listed in listed_worktrees(&repository)? {
            if recorded_paths.contains(&listed) {
                continue;
            }
            if !listed.starts_with(slot_path) {
                continue;
            }
            let head = git(&listed, &["rev-parse", "--verify", "HEAD^{commit}"])?
                .trim()
                .to_string();
            let branch = checkout_branch(&listed).unwrap_or_else(|_| "HEAD".to_string());
            let mut entry = classify_commits(
                &format!(
                    "{}+nested:{}",
                    checkout_name,
                    listed.file_name().unwrap_or_default().to_string_lossy()
                ),
                &listed,
                &remote,
                &landed_ref,
                &head,
                None,
            )?;
            entry.bundle_ref = Some(if branch == "HEAD" {
                "HEAD".to_string()
            } else {
                format!("refs/heads/{branch}")
            });
            entries.push(entry);
        }
    }
    Ok((final_checkouts, entries, ignored_sink))
}

/// (checkout, HEAD, landed tip) for revalidating a lock-free gather.
fn finish_checkout_tips(cfg: &Cfg, record: &Value) -> Vec<(String, String, String)> {
    let mut tips = Vec::new();
    if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
        for checkout in checkouts {
            let name = checkout
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let landed_ref = checkout
                .get("landed_ref")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (head, landed) = match stored_path(
                cfg,
                checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "checkout path",
            ) {
                Ok(path) => {
                    let head = git(&path, &["rev-parse", "--verify", "HEAD^{commit}"])
                        .map(|value| value.trim().to_string())
                        .unwrap_or_default();
                    let landed = git(
                        &path,
                        &["rev-parse", "--verify", &format!("{landed_ref}^{{commit}}")],
                    )
                    .map(|value| value.trim().to_string())
                    .unwrap_or_default();
                    (head, landed)
                }
                Err(_) => (String::new(), String::new()),
            };
            tips.push((name, head, landed));
        }
    }
    tips
}

/// Finish accounting gathered with no mutation lock held (#1488).
struct PreparedFinishAccounting {
    record: Value,
    tips: Vec<(String, String, String)>,
    final_checkouts: Vec<Value>,
    entries: Vec<AccountingEntry>,
}

fn prepare_finish_accounting(
    root: Option<&Path>,
    cfg: &Cfg,
    selected: &str,
    config: &Value,
    slot: &str,
) -> Option<PreparedFinishAccounting> {
    let active = active_document(root, cfg, selected).ok()?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()?;
    register_foreign_commons(cfg, &record);
    if !record
        .get("handoff")
        .cloned()
        .unwrap_or(Value::Null)
        .is_null()
    {
        return None;
    }
    assert_record_paths(cfg, &record).ok()?;
    let slot_path = assert_slot_contents(cfg, &record).ok()?;
    let (final_checkouts, entries) =
        gather_finish_accounting(cfg, config, &record, &slot_path).ok()?;
    let tips = finish_checkout_tips(cfg, &record);
    Some(PreparedFinishAccounting {
        record,
        tips,
        final_checkouts,
        entries,
    })
}

/// Record the finish handoff for the named slot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_slot(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    agent: &str,
    owner_pid: i64,
    expected_generation: i64,
    validation: &[String],
    limitations: &[String],
    discard_unaccounted: bool,
    archive_ignored: bool,
    discard_ignored: bool,
) -> Result<Value> {
    require_fixture()?;
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    validate_name(agent, "agent")?;
    crate::hold_write::report_dead_findings(root, slot)?;
    if validation.is_empty() || validation.iter().any(|item| item.trim().is_empty()) {
        return Err("finish requires at least one non-empty --validation entry".to_string());
    }
    if limitations.iter().any(|item| item.trim().is_empty()) {
        return Err("finish limitations must be non-empty".to_string());
    }
    if archive_ignored && discard_ignored {
        return Err(
            "--archive-ignored and --discard-ignored cannot be supplied together. state: REFUSED -- no handoff was recorded"
                .to_string(),
        );
    }
    let ignored_mode = if archive_ignored {
        crate::remove_write::IgnoredMode::Archive
    } else if discard_ignored {
        crate::remove_write::IgnoredMode::Discard
    } else {
        crate::remove_write::IgnoredMode::Refuse
    };
    let supplied = read_process_identity(owner_pid)?;
    assert_caller(&supplied, "owner")?;
    // Accounting gathered with no lock held (#1488); reused under the
    // lock only while the record and checkout tips still match.
    let prepared = prepare_finish_accounting(root, &cfg, &selected, &config, slot);
    // Keeps the configuration locks while queueing (#2000): the handoff accounting is judged against the configuration's provisioned allowlist and layout.
    let _locks = acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    refuse_partial_state_allow_seals(&cfg.control)?;
    validate_global(root, &cfg)?;
    let active = active_document(root, &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    register_foreign_commons(&cfg, &record);
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation != expected_generation {
        return Err(format!(
            "stale generation for slot {slot}: expected {expected_generation}, current {generation}"
        ));
    }
    let record_agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if record_agent != agent {
        return Err(format!(
            "ownership mismatch for slot {slot}: expected {record_agent}, got {agent}"
        ));
    }
    let owner_value = record.get("owner").cloned().unwrap_or(Value::Null);
    if owner_value.is_null() {
        return Err(format!(
            "slot {slot} has no bound owner process; adopt it first"
        ));
    }
    let recorded_owner = Identity {
        pid: owner_value.get("pid").and_then(Value::as_i64).unwrap_or(0),
        start_ticks: owner_value
            .get("start_ticks")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        boot_id: owner_value
            .get("boot_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        host_id: owner_value
            .get("host_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        cgroup_path: owner_value
            .get("cgroup_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        namespace_pid: crate::status_state::optional_namespace_pid(&owner_value),
        pidns_inode: crate::status_state::optional_pidns_inode(&owner_value),
    };
    if supplied != recorded_owner {
        let (state, detail) = process_state(Some(&recorded_owner));
        return Err(format!(
            "owner process generation mismatch for slot {slot}; recorded owner is {state}: {detail}"
        ));
    }
    assert_caller(&supplied, "owner")?;
    refuse_seal_overlap_action(&cfg, &record, "finish")?;
    let journals = parse_journals(root)?;
    let journal_names: Vec<String> = journals
        .get("journals")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if seal_paths(&cfg).is_empty() {
        if let Some(first) = journal_names.first() {
            return Err(crate::journals_state::journal_blocker_message(
                &cfg.control,
                first,
            ));
        }
    } else if journal_names
        .iter()
        .any(|name| name.contains(&format!(".{}.", slot.chars().count())) && name.contains(slot))
    {
        return Err(format!(
            "finish target '{slot}' overlaps private validation finish for '{slot}'"
        ));
    }
    refuse_target_storage(root, slot)?;
    if !record
        .get("handoff")
        .cloned()
        .unwrap_or(Value::Null)
        .is_null()
    {
        return Err(format!("slot {slot} already has a recorded handoff"));
    }
    // A slot declared offline at create makes no remote probe here (#3493);
    // its handoff says so, and a refusal names what to do.
    let offline_reason = slot_offline_reason(&cfg, &record);
    assert_record_paths(&cfg, &record)?;
    let slot_path = assert_slot_contents(&cfg, &record)?;
    let checkouts_now = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let recorded_paths: Vec<PathBuf> = checkouts_now
        .iter()
        .map(|checkout| {
            stored_path(
                &cfg,
                checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "checkout path",
            )
        })
        .collect::<Result<Vec<_>>>()?;
    if ignored_mode != crate::remove_write::IgnoredMode::Refuse
        && checkouts_now
            .iter()
            .any(|checkout| checkout.get("vcs").and_then(Value::as_str) == Some("eden"))
    {
        return Err(
            "--archive-ignored and --discard-ignored apply to Git checkouts only; Eden checkouts keep refusing ignored content. state: REFUSED -- no handoff was recorded"
                .to_string(),
        );
    }
    let (final_checkouts, entries, ignored_sink) = match &prepared {
        Some(prepared)
            if prepared.record == record
                && finish_checkout_tips(&cfg, &record) == prepared.tips =>
        {
            (
                prepared.final_checkouts.clone(),
                prepared.entries.clone(),
                BTreeMap::new(),
            )
        }
        _ => {
            gather_finish_accounting_judged(&cfg, &config, &record, &slot_path, ignored_mode, true)?
        }
    };
    let (landed_count, open_count, unaccounted) = accounting_totals(&entries);
    if !unaccounted.is_empty() && !discard_unaccounted {
        let mut message = accounting_refusal(slot, &entries);
        if let Some(reason) = &offline_reason {
            message.push('\n');
            message.push_str(&offline_unaccounted_remedy(reason));
        }
        return Err(message);
    }
    let mut discarded: Vec<String> = Vec::new();
    let mut bundle_paths: Vec<String> = Vec::new();
    if !unaccounted.is_empty() && discard_unaccounted {
        discarded = unaccounted.iter().map(|(sha, _)| sha.clone()).collect();
        let archive_dir = cfg.control.join("wrkslots-salvage");
        std::fs::create_dir_all(&archive_dir)
            .map_err(|error| format!("cannot create salvage archive: {error}"))?;
        for (index, checkout) in checkouts_now.iter().enumerate() {
            let name = checkout
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let related: Vec<&AccountingEntry> = entries
                .iter()
                .filter(|entry| {
                    entry.checkout == name || entry.checkout.starts_with(&format!("{name}+nested:"))
                })
                .collect();
            let bad = related
                .iter()
                .flat_map(|entry| entry.unaccounted.iter())
                .any(|(sha, _)| discarded.contains(sha));
            if !bad {
                continue;
            }
            let path = &recorded_paths[index];
            let landed_ref = checkout
                .get("landed_ref")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let bundle = archive_dir.join(format!("finish-{slot}-{name}-{generation}.bundle"));
            if bundle.exists() {
                std::fs::remove_file(&bundle)
                    .map_err(|error| format!("cannot replace discard bundle: {error}"))?;
            }
            let mut args: Vec<String> = vec![
                "bundle".to_string(),
                "create".to_string(),
                bundle.to_string_lossy().into_owned(),
                "HEAD".to_string(),
            ];
            for entry in &related {
                if let Some(reference) = &entry.bundle_ref {
                    args.push(reference.clone());
                }
            }
            args.push(format!("^{landed_ref}"));
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            git(path, &arg_refs)?;
            git(path, &["bundle", "verify", &bundle.to_string_lossy()])?;
            // Before anything relies on it (#1785): it must also
            // verify against stores that survive this checkout.
            verify_bundle_against_surviving(&cfg, checkout, path, &bundle)?;
            bundle_paths.push(bundle.to_string_lossy().into_owned());
        }
    }
    // Record the ignored decision (#1686): archive first when asked,
    // exactly as the Python edition does under the same lock hold.
    let mut ignored_entries: Vec<Value> = Vec::new();
    let mut ignored_archive_entries: Vec<Value> = Vec::new();
    if !ignored_sink.is_empty() {
        let disposition = if ignored_mode == crate::remove_write::IgnoredMode::Archive {
            "archived"
        } else {
            "discarded"
        };
        let total_ignored: u64 = ignored_sink
            .values()
            .flat_map(|files| files.iter())
            .map(|item| item.size)
            .sum();
        let mut archives: BTreeMap<String, Value> = BTreeMap::new();
        if ignored_mode == crate::remove_write::IgnoredMode::Archive {
            if total_ignored > crate::remove_write::IGNORED_ARCHIVE_LIMIT_BYTES {
                return Err(format!(
                    "gitignored files outside the known regenerable caches total {total_ignored} bytes, above the {}-byte --archive-ignored limit; preserve them by hand or rerun with --discard-ignored. state: REFUSED -- no handoff was recorded",
                    crate::remove_write::IGNORED_ARCHIVE_LIMIT_BYTES
                ));
            }
            for (index, checkout) in checkouts_now.iter().enumerate() {
                let name = checkout
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let Some(files) = ignored_sink.get(&name) else {
                    continue;
                };
                let context = crate::remove_write::IgnoredContext {
                    machine: &selected,
                    slot,
                    generation,
                    archive_root: &cfg.control,
                };
                archives.insert(
                    name.clone(),
                    crate::remove_write::archive_ignored_files(
                        &context,
                        &name,
                        &recorded_paths[index],
                        files,
                    )?,
                );
            }
        }
        for (name, files) in &ignored_sink {
            for item in files {
                ignored_entries.push(json!({
                    "checkout": name,
                    "path": item.path,
                    "bytes": item.size,
                    "sha256": item.sha256,
                    "disposition": disposition,
                }));
            }
            if let Some(archive) = archives.get(name) {
                ignored_archive_entries.push(json!({
                    "checkout": name,
                    "archive_root": archive["archive_root"],
                    "path": archive["path"],
                    "bytes": archive["bytes"],
                    "sha256": archive["sha256"],
                }));
            }
        }
    }
    // Bounded evidence (#1772, level 3): the manifest receipt is
    // written and fsynced before the event below may reference its
    // summary. Below the writer ceiling the full list stays inline,
    // the equally checked older form, as with the level-2 sidecar.
    let bounded = crate::remove_write::writer_ceiling(&config) >= 3;
    let ignored_summary = if ignored_entries.is_empty() || !bounded {
        Value::Null
    } else {
        crate::remove_write::write_ignored_manifest(
            &cfg.control,
            &selected,
            slot,
            Some(generation),
            "handoff",
            &ignored_entries,
        )?
    };
    let continuation = format!(
        "wrkslots remove {slot} --coordinator-pid <current-coordinator-pid> --expected-generation {generation}"
    );
    let mut recorded_limitations: Vec<String> = limitations.to_vec();
    if let Some(reason) = &offline_reason {
        recorded_limitations.push(offline_limitation(reason, "finish"));
    }
    let mut updated = record.clone();
    if let Some(object) = updated.as_object_mut() {
        object.insert("checkouts".to_string(), json!(final_checkouts));
        let mut handoff = json!({
            "recorded_at": utc_now(),
            "validation": validation,
            "limitations": recorded_limitations,
            "continuation": continuation,
        });
        if !discarded.is_empty() {
            handoff["discarded_unaccounted"] = json!(discarded);
        }
        if !ignored_entries.is_empty() {
            handoff["ignored_files"] = json!(if bounded {
                ignored_entries
                    .iter()
                    .take(crate::remove_write::IGNORED_EVIDENCE_INLINE_LIMIT)
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                ignored_entries.clone()
            });
            if bounded {
                handoff["ignored_summary"] = ignored_summary.clone();
            }
        }
        if !ignored_archive_entries.is_empty() {
            handoff["ignored_archives"] = json!(ignored_archive_entries.clone());
        }
        object.insert("handoff".to_string(), handoff);
    }
    ensure_event_log(root, &cfg, &selected)?;
    let previous_revision = active.get("revision").and_then(Value::as_i64).unwrap_or(0);
    // Reload through the same loader immediately before publication:
    // the revision and the target record must not have moved under
    // the locks since they were first loaded.
    let reloaded = active_document(root, &cfg, &selected)?;
    let reloaded_record = reloaded
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        });
    if reloaded
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        != previous_revision
        || reloaded_record != Some(&record)
    {
        return Err(format!(
            "active state changed before finish publication for slot '{slot}'; preserve it and retry"
        ));
    }
    let previous_digest = canonical_sha256(&record).map_err(|error| error.to_string())?;
    let mut accounting = json!({
        "landed": landed_count,
        "open": open_count,
        "unaccounted": unaccounted.len(),
        "discarded_unaccounted": discarded,
        "discard_bundles": bundle_paths,
        "ignored_files": if bounded { ignored_entries.iter().take(crate::remove_write::IGNORED_EVIDENCE_INLINE_LIMIT).cloned().collect::<Vec<_>>() } else { ignored_entries.clone() },
        "ignored_archives": ignored_archive_entries,
    });
    if !ignored_summary.is_null() {
        if let Some(object) = accounting.as_object_mut() {
            object.insert("ignored_summary".to_string(), ignored_summary.clone());
        }
    }
    append_event(
        &cfg,
        &selected,
        "active-state-recorded",
        json!({
            "action": "handoff-recorded",
            "slot": slot,
            "previous_revision": previous_revision,
            "revision": previous_revision + 1,
            "previous_record_sha256": previous_digest,
            "record": updated,
            "evidence": {
                "validation": validation,
                "accounting": accounting,
            },
        }),
    )?;
    let mut slots: Vec<Value> = active
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in slots.iter_mut() {
        if item.get("slot").and_then(Value::as_str) == Some(slot) {
            *item = updated.clone();
        }
    }
    let mut document = active.clone();
    if let Some(object) = document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_revision + 1));
        object.insert("slots".to_string(), json!(slots));
    }
    let active_path = cfg.control.join(format!("ACTIVE.{selected}.json"));
    atomic_write_json(&active_path, &document)?;
    validate_global(root, &cfg)?;
    let after = active_document(root, &cfg, &selected)?;
    let before_slots = active
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let after_slots = after
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let unrelated_before: Vec<&Value> = before_slots
        .iter()
        .filter(|item| item.get("slot").and_then(Value::as_str) != Some(slot))
        .collect();
    let unrelated_after: Vec<&Value> = after_slots
        .iter()
        .filter(|item| item.get("slot").and_then(Value::as_str) != Some(slot))
        .collect();
    if unrelated_before != unrelated_after {
        return Err(format!(
            "mutation of slot '{slot}' changed an unrelated registry row"
        ));
    }
    Ok(json!({
        "machine": selected,
        "slot": slot,
        "generation": generation,
        "outcome": "handoff recorded",
        "continuation": continuation,
        "accounting": {
            "landed": landed_count,
            "open": open_count,
            "unaccounted": unaccounted.len(),
            "discarded_unaccounted": discarded,
            "discard_bundles": bundle_paths,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: &str = "git@authority.invalid:org/repository.git";
    const REWRITTEN: &str = "https://authority.invalid/org/repository.git";

    #[test]
    fn caller_rewrite_validation_fails_closed_1609() {
        // #1609: accepted spellings and every unsafe class, without
        // network; the same table the other edition is held to.
        for (recorded, target) in [
            (RECORDED, REWRITTEN),
            (RECORDED, "https://AUTHORITY.INVALID/org/repository.git"),
            (
                "ssh://git@authority.invalid/org/repository.git",
                "https://authority.invalid:443/org/repository/",
            ),
            (
                "git+ssh://git@authority.invalid/org/repository.git",
                REWRITTEN,
            ),
            (
                "ssh://git@ssh.github.com:443/org/repository.git",
                "https://github.com/org/repository.git",
            ),
        ] {
            assert_eq!(caller_rewrite_rejection(recorded, target), None, "{target}");
        }
        for target in [
            "https://authority.invalid/other/repository.git",
            "https://other.invalid/org/repository.git",
            "https://authority.invalid/Org/repository.git",
            "http://authority.invalid/org/repository.git",
            "file:///tmp/remote.git",
            "/tmp/remote.git",
            "https://alias/org/repository.git",
            "https://user:secret@authority.invalid/org/repository.git",
            "https://authority.invalid/org/repository.git?token=secret",
            "https://authority.invalid/org/repository.git#fragment",
            "https://authority.invalid/org/repository .git",
            "https://authority.invalid/org/\x1brepository.git",
            "https://authority.invalid/org\\repository.git",
            "https://authority.invalid/org/%2e%2e/repository.git",
            "https://authority.invalid/org/../org/repository.git",
            "https://authority.invalid:22/org/repository.git",
            "https://authority.invalid:8443/org/repository.git",
            "https://authority.invalid:/org/repository.git",
            "https://authority.invalid",
            "https:///org/repository.git",
            "ssh://git@authority.invalid/org/repository.git",
        ] {
            assert!(
                caller_rewrite_rejection(RECORDED, target).is_some(),
                "{target:?}"
            );
        }
        assert!(caller_rewrite_rejection(
            "git@alias:org/repository.git",
            "https://alias.invalid/org/repository.git"
        )
        .is_some());
        assert!(caller_rewrite_rejection(
            "ssh://git@authority.invalid:2222/org/repository.git",
            REWRITTEN
        )
        .is_some());

        for url in [
            RECORDED,
            "alias:org/repository.git",
            "ssh://git@authority.invalid/org/repository.git",
            "ssh+git://git@authority.invalid/org/repository.git",
        ] {
            assert!(is_ssh_remote_url(url), "{url}");
        }
        for url in [
            REWRITTEN,
            "git://authority.invalid/org/repository.git",
            "file:///tmp/remote.git",
            "/tmp/remote:remote.git",
            "./remote:remote.git",
            "remote.git",
            "C:\\remote.git",
            "",
        ] {
            assert!(!is_ssh_remote_url(url), "{url}");
        }

        assert_eq!(
            redacted_remote_url(
                "https://user:SECRET@authority.invalid/org/repository.git?token=Q#F"
            ),
            "https://<redacted>@authority.invalid/org/repository.git?<redacted>"
        );
        let shown = redacted_remote_url("https://authority.invalid/org/\x1brepository.git");
        assert!(
            !shown.contains('\x1b') && shown.contains("\\x1b"),
            "{shown}"
        );
    }

    #[test]
    fn caller_proxy_diagnostic_is_redacted_1609() {
        let proxy = "http://proxy-user:PROXYSECRET@proxy.invalid:8080";
        assert_eq!(
            redact_caller_proxy(
                &format!("failed {proxy} proxy-user:PROXYSECRET PROXYSECRET"),
                &[proxy, ""],
            ),
            "failed <redacted proxy> <redacted> <redacted>"
        );
        assert!(is_caller_proxy_env("WRKSLOTS_CALLER_HTTP_PROXY"));
        assert!(is_caller_proxy_env("WRKSLOTS_CALLER_HTTPS_PROXY"));
        assert!(!is_caller_proxy_env("https_proxy"));
    }

    #[test]
    fn applied_rewrite_fetch_refuses_another_transport_1609() {
        // The applied-rewrite entry validates again, before any
        // listing: neither another repository nor a respelling of a
        // non-SSH authority can be named through it.
        let checkout =
            std::env::temp_dir().join(format!("wrkslotsd-1609-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&checkout);
        std::fs::create_dir_all(&checkout).expect("checkout");
        git(&checkout, &["init", "-q", "-b", "main"]).expect("init");
        git(&checkout, &["remote", "add", "origin", RECORDED]).expect("origin");
        let refused = fetch_remote_with_caller_rewrite(
            &checkout,
            "origin",
            "refs/remotes/origin/main",
            RECORDED,
            "https://authority.invalid/other/repository.git",
            None,
        )
        .expect_err("another repository is refused");
        assert!(refused.contains("different repository"), "{refused}");
        git(&checkout, &["remote", "set-url", "origin", REWRITTEN]).expect("https origin");
        let refused = fetch_remote_with_caller_rewrite(
            &checkout,
            "origin",
            "refs/remotes/origin/main",
            REWRITTEN,
            "https://authority.invalid/org/repository",
            None,
        )
        .expect_err("a non-SSH authority is refused");
        assert!(refused.contains("not SSH"), "{refused}");
        let _ = std::fs::remove_dir_all(&checkout);
    }

    #[test]
    fn rewritten_fetch_ignores_a_local_second_hop_1609() {
        use std::os::unix::fs::PermissionsExt as _;

        // #1609: authority capture and the caller resolver each apply
        // insteadOf only once, so a global SSH-to-HTTPS rule is
        // accepted even when the checkout's own config maps that
        // HTTPS spelling on to another repository. The fetch must
        // not contact that local second hop. The accepted URL is
        // served by a real Git remote helper over a local bare
        // repository; the second hop names a different one, whose
        // inventory a checkout-local fetch would refuse. The checkout
        // already tracks the older head, so the scratch fetch must
        // also offer it as a have instead of downloading the whole
        // history again. The fetch runs in a child test process,
        // because its HOME and PATH must not be changed for tests
        // running beside this one.
        if let Some(base) = std::env::var_os("WRKSLOTS_1609_SECOND_HOP") {
            fetch_remote_honouring_caller_rewrite(
                &PathBuf::from(base).join("checkout"),
                "origin",
                "refs/remotes/origin/main",
                RECORDED,
                None,
            )
            .expect("rewritten fetch");
            return;
        }

        fn seed(base: &Path, name: &str, text: &str) -> PathBuf {
            let path = base.join(name);
            std::fs::create_dir_all(&path).expect("seed");
            git(&path, &["init", "-q", "-b", "main"]).expect("init seed");
            git(&path, &["config", "user.name", "Wrkslots Test"]).expect("name");
            git(&path, &["config", "user.email", "wrkslots@example.invalid"]).expect("email");
            std::fs::write(path.join("file.txt"), text).expect("file");
            git(&path, &["add", "file.txt"]).expect("add");
            git(&path, &["commit", "-q", "-m", name]).expect("commit");
            path
        }

        let base =
            std::env::temp_dir().join(format!("wrkslotsd-1609-second-hop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("base");
        let good_seed = seed(&base, "good-seed", "one\n");
        git(&good_seed, &["branch", "side"]).expect("side branch");
        let side_tip = git(&good_seed, &["rev-parse", "side"])
            .expect("side tip")
            .trim()
            .to_string();
        std::fs::write(good_seed.join("file.txt"), "two\n").expect("second file");
        git(&good_seed, &["commit", "-q", "-a", "-m", "two"]).expect("second commit");
        let good_tip = git(&good_seed, &["rev-parse", "HEAD"])
            .expect("good tip")
            .trim()
            .to_string();
        let good = base.join("good.git");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--bare",
                "--",
                &good_seed.to_string_lossy(),
                &good.to_string_lossy(),
            ],
        )
        .expect("good remote");
        let evil_seed = seed(&base, "evil-seed", "evil\n");
        let evil_root = base.join("evil");
        let evil = evil_root.join("org/repository.git");
        std::fs::create_dir_all(evil.parent().expect("evil parent")).expect("evil parent");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--bare",
                "--",
                &evil_seed.to_string_lossy(),
                &evil.to_string_lossy(),
            ],
        )
        .expect("evil remote");

        let checkout = base.join("checkout");
        std::fs::create_dir_all(&checkout).expect("checkout");
        git(&checkout, &["init", "-q", "-b", "main"]).expect("init checkout");
        git(&checkout, &["remote", "add", "origin", RECORDED]).expect("origin");
        git(
            &checkout,
            &[
                "config",
                &format!("url.{}/.insteadOf", evil_root.display()),
                "https://authority.invalid/",
            ],
        )
        .expect("local second hop");
        // The checkout holds every commit but the moved main head,
        // tracking both branches at the older tip.
        git(
            &checkout,
            &[
                "fetch",
                "-q",
                "--no-tags",
                &good.to_string_lossy(),
                "+refs/heads/side:refs/remotes/origin/main",
                "+refs/heads/side:refs/remotes/origin/side",
            ],
        )
        .expect("preload checkout");
        // The case is reachable only if the local rule is live and
        // the recorded authority is still the SSH spelling.
        assert_eq!(
            git(&checkout, &["ls-remote", "--get-url", "--", REWRITTEN])
                .expect("local expansion")
                .trim(),
            evil.display().to_string()
        );
        assert_eq!(
            remote_authority(&checkout, "origin").expect("authority").1,
            RECORDED
        );
        let home = base.join("caller-home");
        std::fs::create_dir_all(&home).expect("caller home");
        std::fs::write(
            home.join(".gitconfig"),
            "[url \"https://authority.invalid/\"]\n\tinsteadOf = git@authority.invalid:\n",
        )
        .expect("caller config");

        let path = std::env::var_os("PATH").expect("PATH");
        let real_git = std::env::split_paths(&path)
            .map(|directory| directory.join("git"))
            .find(|candidate| {
                std::fs::metadata(candidate)
                    .map(|metadata| {
                        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                    })
                    .unwrap_or(false)
            })
            .expect("git on PATH");
        let exec_path = Command::new(&real_git)
            .arg("--exec-path")
            .output()
            .expect("git exec path");
        assert!(exec_path.status.success());
        let upload_pack = PathBuf::from(
            String::from_utf8(exec_path.stdout)
                .expect("exec path")
                .trim(),
        )
        .join("git-upload-pack");
        let tools = base.join("tools");
        std::fs::create_dir_all(&tools).expect("tools");
        let script = |name: &str, text: &str| {
            let path = tools.join(name);
            std::fs::write(&path, text).expect("script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("executable script");
        };
        script(
            "git",
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
             case \"$arg\" in\n\
             fetch|ls-remote) GIT_EXEC_PATH=$WRKSLOTS_1609_TOOLS; export GIT_EXEC_PATH ;;\n\
             esac\n\
             done\n\
             exec \"$WRKSLOTS_1609_REAL_GIT\" \"$@\"\n",
        );
        script(
            "git-remote-https",
            "#!/bin/sh\n\
             printf '%s\\n' \"$2\" >> \"$WRKSLOTS_1609_HELPER_LOG\"\n\
             IFS= read -r line\n\
             [ \"$line\" = capabilities ] || exit 1\n\
             printf 'connect\\n\\n'\n\
             IFS= read -r line\n\
             [ \"$line\" = 'connect git-upload-pack' ] || exit 1\n\
             printf '\\n'\n\
             unset GIT_OBJECT_DIRECTORY\n\
             tee -a \"$WRKSLOTS_1609_PACKET_LOG\" | \
             exec \"$WRKSLOTS_1609_UPLOAD_PACK\" \"$WRKSLOTS_1609_REMOTE\"\n",
        );
        let helper_log = base.join("helper-calls.txt");
        let packet_log = base.join("packets.txt");
        let mut child = Command::new(std::env::current_exe().expect("test binary"));
        child
            .args([
                "--exact",
                "finish_write::tests::rewritten_fetch_ignores_a_local_second_hop_1609",
                "--nocapture",
            ])
            .env("WRKSLOTS_1609_SECOND_HOP", &base)
            .env("WRKSLOTS_1609_TOOLS", &tools)
            .env("WRKSLOTS_1609_REAL_GIT", &real_git)
            .env("WRKSLOTS_1609_UPLOAD_PACK", &upload_pack)
            .env("WRKSLOTS_1609_REMOTE", &good)
            .env("WRKSLOTS_1609_HELPER_LOG", &helper_log)
            .env("WRKSLOTS_1609_PACKET_LOG", &packet_log)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(tools.clone()).chain(std::env::split_paths(&path)),
                )
                .expect("child PATH"),
            );
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                child.env_remove(&key);
            }
        }
        // The caller config under test is the global one above.
        child.env("GIT_CONFIG_NOSYSTEM", "1");
        let output = child.output().expect("child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        assert!(
            stderr.contains("caller insteadOf rewrite applied"),
            "{stdout}\n{stderr}"
        );

        // The listing and the fetch both contacted the accepted URL,
        // and its heads and objects were adopted.
        assert_eq!(
            std::fs::read_to_string(&helper_log).expect("helper log"),
            format!("{REWRITTEN}\n{REWRITTEN}\n")
        );
        // Sharing the object directory alone negotiates nothing:
        // the packets the client sent must offer the tracked older
        // tip as a have, so only the moved head travels.
        let packets = std::fs::read(&packet_log).expect("packet log");
        let have = format!("have {side_tip}");
        assert!(
            packets
                .windows(have.len())
                .any(|window| window == have.as_bytes()),
            "no have for the tracked tip in {}",
            String::from_utf8_lossy(&packets)
        );
        assert_eq!(
            git(&checkout, &["rev-parse", "refs/remotes/origin/main"])
                .expect("tracking main")
                .trim(),
            good_tip
        );
        assert_eq!(
            git(&checkout, &["rev-parse", "refs/remotes/origin/side"])
                .expect("tracking side")
                .trim(),
            side_tip
        );
        git(
            &checkout,
            &["cat-file", "-e", &format!("{good_tip}^{{commit}}")],
        )
        .expect("fetched object");
        assert_eq!(
            git(&checkout, &["for-each-ref", "refs/wrkslotsd-finish-fetch/"])
                .expect("scratch refs"),
            ""
        );
        assert_eq!(
            remote_authority(&checkout, "origin").expect("authority").1,
            RECORDED
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn promisor_object_store_detection_1609() {
        // #1609: either record of a partial clone counts, as in the
        // Python edition; an explicit false or empty one does not.
        let base =
            std::env::temp_dir().join(format!("wrkslotsd-1609-promisor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("base");
        git(&base, &["init", "-q", "-b", "main"]).expect("init");
        let common = common_directory(&base).expect("common");
        let promisor = || is_promisor_object_store(&base, &common).expect("promisor");
        assert!(!promisor());
        git(&base, &["config", "remote.origin.promisor", "false"]).expect("false");
        git(&base, &["config", "extensions.partialclone", ""]).expect("empty");
        assert!(!promisor());
        git(&base, &["config", "remote.origin.promisor", "yes"]).expect("yes");
        assert!(promisor());
        git(&base, &["config", "remote.origin.promisor", "false"]).expect("false again");
        git(&base, &["config", "extensions.partialclone", "origin"]).expect("extension");
        assert!(promisor());
        git(&base, &["config", "extensions.partialclone", ""]).expect("empty again");
        assert!(!promisor());
        std::fs::write(common.join("objects/pack/kept.promisor"), "").expect("pack marker");
        assert!(promisor());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rewritten_fetch_negotiates_and_keeps_incomplete_stores_unseeded_1609() {
        use std::os::unix::fs::PermissionsExt as _;

        // #1609: a moved head must travel alone when the store is
        // complete, offered both the tracked older tip and an
        // advertised tip no tracking ref names. A shallow or
        // promisor store claims neither, so its heads and trees
        // arrive unseeded, and a shallow remote is refused. The
        // transport is a real upload-pack behind the SSH command,
        // recording the packets sent and every byte received.
        fn rev(path: &Path, spec: &str) -> String {
            git(path, &["rev-parse", spec])
                .expect("rev-parse")
                .trim()
                .to_string()
        }
        fn holds(path: &Path, spec: &str) -> bool {
            Command::new("git")
                .arg("-C")
                .arg(path)
                .args(["cat-file", "-e", spec])
                .env_remove("GIT_DIR")
                .env_remove("GIT_OBJECT_DIRECTORY")
                .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
                .env_remove("GIT_WORK_TREE")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_NO_LAZY_FETCH", "1")
                .stderr(std::process::Stdio::null())
                .status()
                .expect("cat-file")
                .success()
        }
        fn contains(bytes: &[u8], needle: &str) -> bool {
            bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        }
        fn transport(base: &Path, name: &str, remote: &Path) -> (String, PathBuf, PathBuf) {
            let packets = base.join(format!("{name}-packets"));
            let received = base.join(format!("{name}-received"));
            let script = base.join(format!("{name}-ssh"));
            for path in [&packets, &received, &script, remote] {
                assert!(!path.display().to_string().contains('\''));
            }
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\n\
                     unset GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_DIR\n\
                     tee -a '{}' | git upload-pack '{}' | tee -a '{}'\n",
                    packets.display(),
                    remote.display(),
                    received.display()
                ),
            )
            .expect("transport script");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("executable transport");
            (format!("'{}'", script.display()), packets, received)
        }
        fn clone_at(base: &Path, url: &str, name: &str, extra: &[&str]) -> PathBuf {
            let path = base.join(name);
            let mut args: Vec<String> = vec!["clone".to_string(), "-q".to_string()];
            args.extend(extra.iter().map(|arg| arg.to_string()));
            args.push(url.to_string());
            args.push(path.to_string_lossy().into_owned());
            git(base, &args.iter().map(String::as_str).collect::<Vec<_>>()).expect("clone");
            path
        }

        let base =
            std::env::temp_dir().join(format!("wrkslotsd-1609-haves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let seed = base.join("seed");
        std::fs::create_dir_all(&seed).expect("seed");
        git(&seed, &["init", "-q", "-b", "main"]).expect("init seed");
        git(&seed, &["config", "user.name", "Wrkslots Test"]).expect("name");
        git(&seed, &["config", "user.email", "wrkslots@example.invalid"]).expect("email");
        // Incompressible enough that the whole history is far larger
        // than the one small commit that later moves main.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for index in 0..5 {
            let mut text = String::new();
            for _ in 0..8000 {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                text.push_str(&format!("{state:016x}\n"));
            }
            std::fs::write(seed.join("file.txt"), text).expect("file");
            git(&seed, &["add", "file.txt"]).expect("add");
            git(&seed, &["commit", "-q", "-m", &format!("c{index}")]).expect("commit");
        }
        let old_main = rev(&seed, "HEAD");
        git(&seed, &["checkout", "-q", "-b", "known", "HEAD~2"]).expect("known branch");
        std::fs::write(seed.join("known.txt"), "known\n").expect("known file");
        git(&seed, &["add", "known.txt"]).expect("add known");
        git(&seed, &["commit", "-q", "-m", "known"]).expect("known commit");
        let known_tip = rev(&seed, "HEAD");
        git(&seed, &["checkout", "-q", "main"]).expect("main again");
        let remote = base.join("remote.git");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--bare",
                "--",
                &seed.to_string_lossy(),
                &remote.to_string_lossy(),
            ],
        )
        .expect("remote");
        git(&remote, &["config", "uploadpack.allowFilter", "true"]).expect("allow filter");
        let url = format!("file://{}", remote.display());
        let normal = clone_at(&base, &url, "normal", &[]);
        // Known stays in the store, named by no tracking ref: only
        // the advertised inventory can offer it.
        git(&normal, &["update-ref", "-d", "refs/remotes/origin/known"])
            .expect("drop known tracking");
        let shallow_source = clone_at(&base, &url, "shallow-source", &["--depth=2"]);
        assert!(shallow_source.join(".git/shallow").exists());
        let partial = clone_at(&base, &url, "partial", &["--filter=tree:0"]);
        assert!(
            is_promisor_object_store(&partial, &common_directory(&partial).expect("common"))
                .expect("promisor")
        );
        assert!(!holds(&partial, &format!("{known_tip}^{{tree}}")));
        let shallow_victim = clone_at(&base, &url, "shallow-victim", &[]);

        std::fs::write(seed.join("new.txt"), "new\n").expect("new file");
        git(&seed, &["add", "new.txt"]).expect("add new");
        git(&seed, &["commit", "-q", "-m", "moved"]).expect("moved commit");
        let new_main = rev(&seed, "HEAD");
        git(&seed, &["push", "-q", &remote.to_string_lossy(), "main"]).expect("push moved");
        let advertised: BTreeMap<String, String> = [
            ("refs/heads/known".to_string(), known_tip.clone()),
            ("refs/heads/main".to_string(), new_main.clone()),
        ]
        .into_iter()
        .collect();
        let expected: BTreeMap<String, String> = [
            (format!("{FINISH_FETCH_SCRATCH}known"), known_tip.clone()),
            (format!("{FINISH_FETCH_SCRATCH}main"), new_main.clone()),
        ]
        .into_iter()
        .collect();
        let fetch = |checkout: &Path, ssh: &str| {
            fetch_rewritten_scratch_inventory(
                checkout,
                "origin",
                "ssh://authority.invalid/org/repository.git",
                &advertised,
                Some(ssh),
                None,
            )
        };

        let (ssh, packets, received) = transport(&base, "normal", &remote);
        assert_eq!(fetch(&normal, &ssh).expect("normal fetch"), expected);
        let packets = std::fs::read(&packets).expect("normal packets");
        for tip in [&old_main, &known_tip] {
            assert!(
                contains(&packets, &format!("have {tip}")),
                "no have for {tip} in {}",
                String::from_utf8_lossy(&packets)
            );
        }
        let received = std::fs::read(&received).expect("normal received");
        assert!(
            received.len() < 60_000,
            "a moved head received {} bytes, not the incremental pack",
            received.len()
        );
        assert_eq!(
            git(&normal, &["for-each-ref", "refs/wrkslots-have/"]).expect("have refs"),
            ""
        );

        for (name, checkout) in [("partial", &partial), ("shallow-source", &shallow_source)] {
            let (ssh, packets, _received) = transport(&base, name, &remote);
            assert_eq!(fetch(checkout, &ssh).expect("unseeded fetch"), expected);
            let packets = std::fs::read(&packets).expect("unseeded packets");
            assert!(
                !contains(&packets, "have "),
                "{name} offered a have its store cannot back: {}",
                String::from_utf8_lossy(&packets)
            );
            // No lazy fetch may heal these: the trees create checks
            // out arrived with the heads.
            assert!(holds(checkout, &format!("{new_main}^{{tree}}")), "{name}");
            assert!(holds(checkout, &format!("{known_tip}^{{tree}}")), "{name}");
        }

        let shallow_remote = base.join("shallow.git");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--bare",
                "--depth=2",
                &url,
                &shallow_remote.to_string_lossy(),
            ],
        )
        .expect("shallow remote");
        let (ssh, _packets, _received) = transport(&base, "shallow-remote", &shallow_remote);
        let refused = fetch(&shallow_victim, &ssh).expect_err("shallow remote refused");
        assert!(
            refused.contains("the remote is a shallow repository")
                && refused.contains("No tracking ref was adopted"),
            "{refused}"
        );
        assert_eq!(rev(&shallow_victim, "refs/remotes/origin/main"), old_main);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod foreign_common_tests {
    use super::*;

    #[test]
    fn common_is_foreign_judges_every_slot_root() {
        // #2698: the own slot comes from the record, never a hardcoded
        // agent directory, and a common under the agent, legacy,
        // configured or recorded validation root is foreign outside
        // it. worktrees ends in slots/, so the legacy validation root
        // is its sibling and cannot pass through the agent root.
        let base =
            std::env::temp_dir().join(format!("wrkslotsd-foreign-common-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let scratch = base.join("scratch-root");
        let recorded = base.join("recorded-root");
        let legacy = project.join("worktrees/validate");
        // Only the .git directories themselves: a .git in any ancestor
        // would let the parent-chain tail answer instead of the roots.
        for common in [
            scratch.join("val/repo/.git"),
            scratch.join("other/repo/.git"),
            recorded.join("val/repo/.git"),
            recorded.join("other/repo/.git"),
            legacy.join("val/repo/.git"),
            legacy.join("other/repo/.git"),
            project.join("worktrees/slots/agent-a/repo/.git"),
            base.join("upstream/.git"),
        ] {
            std::fs::create_dir_all(&common).unwrap();
        }
        let cfg = Cfg {
            root: project.clone(),
            worktrees: project.join("worktrees/slots"),
            control: project.join("worktrees"),
            layout: "nested".to_owned(),
            default_remote: "origin".to_owned(),
            default_landed_ref: "refs/remotes/origin/main".to_owned(),
            machine: "node-a".to_owned(),
            harness_repo: None,
            build_cache_root: None,
            eden_mount_root: None,
            eden_in_image_mounts: false,
            validate_root: Some(scratch.clone()),
            eden_backing_root: None,
            eden_backing_paths: Vec::new(),
            validation_exclusion_roots: Vec::new(),
            remote_ssh_commands: Vec::new(),
            config_sha256: String::new(),
            worktrees_image: None,
            worktrees_image_state: "disabled".to_owned(),
        };
        let scratch_row = json!({
            "slot": "val",
            "slot_type": "validate",
            "validate_root": scratch.to_string_lossy(),
            "checkouts": [{"path": scratch.join("val/repo").to_string_lossy()}],
        });
        assert!(common_is_foreign(
            &cfg,
            &scratch_row,
            &scratch.join("other/repo/.git")
        ));
        assert!(!common_is_foreign(
            &cfg,
            &scratch_row,
            &scratch.join("val/repo/.git")
        ));
        // A recorded root the configuration no longer names still
        // judges its own row: registration can run before the
        // root-change guard refuses the registry.
        let recorded_row = json!({
            "slot": "val",
            "slot_type": "validate",
            "validate_root": recorded.to_string_lossy(),
            "checkouts": [{"path": recorded.join("val/repo").to_string_lossy()}],
        });
        assert!(common_is_foreign(
            &cfg,
            &recorded_row,
            &recorded.join("other/repo/.git")
        ));
        assert!(!common_is_foreign(
            &cfg,
            &recorded_row,
            &recorded.join("val/repo/.git")
        ));
        // No recorded root is a legacy row, even with one configured:
        // its own slot stays under the legacy sibling.
        let legacy_row = json!({
            "slot": "val",
            "slot_type": "validate",
            "checkouts": [{"path": "worktrees/validate/val/repo"}],
        });
        assert!(common_is_foreign(
            &cfg,
            &legacy_row,
            &legacy.join("other/repo/.git")
        ));
        assert!(!common_is_foreign(
            &cfg,
            &legacy_row,
            &legacy.join("val/repo/.git")
        ));
        let agent_row = json!({
            "slot": "agent-a",
            "slot_type": "agent",
            "checkouts": [{"path": "worktrees/slots/agent-a/repo"}],
        });
        assert!(common_is_foreign(
            &cfg,
            &agent_row,
            &scratch.join("val/repo/.git")
        ));
        assert!(!common_is_foreign(
            &cfg,
            &agent_row,
            &project.join("worktrees/slots/agent-a/repo/.git")
        ));
        assert!(!common_is_foreign(
            &cfg,
            &scratch_row,
            &base.join("upstream/.git")
        ));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod validate_root_contents_tests {
    use super::*;

    #[test]
    fn flat_and_cargo_home_contents_use_the_records_root() {
        let base = std::env::temp_dir().join(format!(
            "wrkslotsd-validate-contents-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let scratch = base.join("scratch");
        let mut cfg = crate::active_state::test_cfg(project.clone());
        cfg.validate_root = Some(scratch.clone());
        cfg.layout = "flat".to_owned();
        std::fs::create_dir_all(scratch.join("v1")).unwrap();
        let flat = json!({
            "slot": "v1", "slot_type": "validate", "layout": "flat",
            "validate_root": scratch.to_string_lossy(),
            "checkouts": [{"name": "repo", "vcs": "git",
                           "path": scratch.join("v1").to_string_lossy()}],
        });
        assert_eq!(
            assert_slot_contents(&cfg, &flat).expect("flat scratch"),
            scratch.join("v1")
        );
        // A legacy flat row under a configured root keeps its
        // project-relative spelling.
        std::fs::create_dir_all(project.join("worktrees/validate/v2")).unwrap();
        let legacy = json!({
            "slot": "v2", "slot_type": "validate", "layout": "flat",
            "checkouts": [{"name": "repo", "vcs": "git", "path": "worktrees/validate/v2"}],
        });
        assert!(assert_slot_contents(&cfg, &legacy).is_ok());
        // cargo-home with the key unset, as Python allows every
        // validate row; an agent row still refuses it.
        cfg.validate_root = None;
        cfg.layout = "nested".to_owned();
        for dir in [
            "worktrees/validate/v3/repo",
            "worktrees/validate/v3/cargo-home",
            "worktrees/a1/repo",
            "worktrees/a1/cargo-home",
        ] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
        }
        let nested = json!({
            "slot": "v3", "slot_type": "validate",
            "checkouts": [{"name": "repo", "path": "worktrees/validate/v3/repo"}],
        });
        assert!(assert_slot_contents(&cfg, &nested).is_ok());
        let agent = json!({
            "slot": "a1", "slot_type": "agent",
            "checkouts": [{"name": "repo", "path": "worktrees/a1/repo"}],
        });
        assert!(assert_slot_contents(&cfg, &agent).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod offline_finish_tests {
    use super::*;
    use std::fs;

    fn created_event(slot: &str, created_at: &str, evidence: Value) -> (String, Value) {
        (
            "active-state-recorded".to_string(),
            json!({
                "action": "slot-created",
                "slot": slot,
                "record": {"slot": slot, "created_at": created_at, "machine": "node-a"},
                "evidence": evidence,
                "revision": 1,
            }),
        )
    }

    /// A verified chain on disk: the same canonical digests the loader checks.
    fn write_chain(directory: &Path, machine: &str, events: &[(String, Value)]) {
        fs::create_dir_all(directory).unwrap();
        let mut previous = "0".repeat(64);
        for (index, (kind, payload)) in events.iter().enumerate() {
            let mut core = json!({
                "schema": 1,
                "machine": machine,
                "sequence": index + 1,
                "previous_sha256": previous,
                "recorded_at": "2026-12-28T00:00:00+00:00",
                "kind": kind,
                "payload": payload,
            });
            let digest = canonical_sha256(&core).unwrap();
            core["sha256"] = json!(digest);
            fs::write(
                directory.join(format!("{:020}.json", index + 1)),
                serde_json::to_vec(&core).unwrap(),
            )
            .unwrap();
            previous = digest;
        }
    }

    fn record(slot: &str, created_at: &str) -> Value {
        json!({"slot": slot, "created_at": created_at, "machine": "node-a"})
    }

    fn fixture(name: &str) -> (PathBuf, Cfg) {
        let root = std::env::temp_dir().join(format!(
            "wrkslotsd-offline-finish-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("worktrees")).unwrap();
        let cfg = crate::active_state::test_cfg(root.clone());
        (root, cfg)
    }

    #[test]
    fn an_offline_slot_answers_its_recorded_reason() {
        let (root, cfg) = fixture("offline");
        write_chain(
            &cfg.control.join("EVENTS.node-a"),
            "node-a",
            &[created_event(
                "slot-a",
                "2026-12-28T00:00:00Z",
                json!({"offline_reason": "proxy 403"}),
            )],
        );
        assert_eq!(
            slot_offline_reason(&cfg, &record("slot-a", "2026-12-28T00:00:00Z")).as_deref(),
            Some("proxy 403")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_online_slot_answers_none() {
        let (root, cfg) = fixture("online");
        write_chain(
            &cfg.control.join("EVENTS.node-a"),
            "node-a",
            &[created_event(
                "slot-a",
                "2026-12-28T00:00:00Z",
                json!({"slot_type": "agent"}),
            )],
        );
        assert_eq!(
            slot_offline_reason(&cfg, &record("slot-a", "2026-12-28T00:00:00Z")),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_reused_slot_name_never_inherits_an_earlier_declaration() {
        let (root, cfg) = fixture("reused");
        write_chain(
            &cfg.control.join("EVENTS.node-a"),
            "node-a",
            &[
                created_event(
                    "slot-a",
                    "2026-12-27T00:00:00Z",
                    json!({"offline_reason": "first lifetime"}),
                ),
                created_event("slot-a", "2026-12-28T00:00:00Z", json!({})),
            ],
        );
        assert_eq!(
            slot_offline_reason(&cfg, &record("slot-a", "2026-12-28T00:00:00Z")),
            None
        );
        assert_eq!(
            slot_offline_reason(&cfg, &record("slot-a", "2026-12-27T00:00:00Z")).as_deref(),
            Some("first lifetime")
        );
        // A different slot's declaration is never lent either.
        assert_eq!(
            slot_offline_reason(&cfg, &record("slot-b", "2026-12-27T00:00:00Z")),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_blank_reason_is_no_declaration() {
        for blank in ["", "  ", "\t\u{1f}\n"] {
            let events = [created_event(
                "slot-a",
                "t",
                json!({"offline_reason": blank}),
            )];
            let loaded: Vec<Value> = events
                .iter()
                .map(|(kind, payload)| json!({"kind": kind, "payload": payload}))
                .collect();
            assert_eq!(
                offline_reason_in_events(&loaded, "slot-a", "t"),
                None,
                "{blank:?}"
            );
        }
    }

    #[test]
    fn an_unreadable_chain_or_a_registry_without_one_answers_none() {
        let (root, cfg) = fixture("unreadable");
        let record = record("slot-a", "2026-12-28T00:00:00Z");
        // No event log at all: the snapshot-only registry.
        assert_eq!(slot_offline_reason(&cfg, &record), None);
        // A log whose chain is broken proves nothing: the online checks stay.
        let directory = cfg.control.join("EVENTS.node-a");
        write_chain(
            &directory,
            "node-a",
            &[created_event(
                "slot-a",
                "2026-12-28T00:00:00Z",
                json!({"offline_reason": "proxy 403"}),
            )],
        );
        assert!(slot_offline_reason(&cfg, &record).is_some());
        let first = directory.join("00000000000000000001.json");
        let tampered = fs::read_to_string(&first)
            .unwrap()
            .replace("proxy 403", "proxy 404");
        fs::write(&first, tampered).unwrap();
        assert_eq!(slot_offline_reason(&cfg, &record), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_limitation_and_the_remedy_say_what_stood_in_for_the_listing() {
        assert_eq!(
            offline_limitation("proxy 403", "finish"),
            "slot declared offline at create (proxy 403): finish made no remote probe, so commit accounting rests on the checkout's recorded remote-tracking refs, not on a fresh listing of the remote"
        );
        assert_eq!(
            offline_limitation("proxy 403", "recovery"),
            "slot declared offline at create (proxy 403): recovery made no remote probe, so commit accounting rests on the checkout's recorded remote-tracking refs, not on a fresh listing of the remote"
        );
        let remedy = offline_unaccounted_remedy("proxy 403");
        assert!(remedy.starts_with(
            "state: REFUSED -- no handoff was recorded. This slot was declared offline at create (proxy 403), so finish asked the remote nothing: "
        ));
        assert!(remedy.ends_with(
            "or rerun finish with --discard-unaccounted to keep them in a verified local bundle and record their SHAs"
        ));
    }

    #[test]
    fn the_quoted_reason_is_normalised_and_capped_like_python() {
        // `" ".join(reason.split())`: runs of spaces, tabs and newlines collapse.
        assert_eq!(offline_reason_shown("a \t b\n\nc  "), "a b c");
        // Python also counts U+001F as a separator.
        assert_eq!(offline_reason_shown("a\u{1f}b"), "a b");
        // 200 characters pass untouched; 201 are cut to 197 plus an ellipsis.
        let exact = "x".repeat(200);
        assert_eq!(offline_reason_shown(&exact), exact);
        let long = "y".repeat(201);
        let shown = offline_reason_shown(&long);
        assert_eq!(shown.chars().count(), 200);
        assert!(shown.ends_with("..."));
        // Characters, not bytes: multibyte text is cut on code points.
        let wide = "\u{e9}".repeat(201);
        let cut = offline_reason_shown(&wide);
        assert_eq!(cut.chars().count(), 200);
        assert_eq!(
            cut.chars().take(197).collect::<String>(),
            "\u{e9}".repeat(197)
        );
    }
}
