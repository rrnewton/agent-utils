//! Writer: create linked worktrees and register a slot.
//!
//! Reproduces the existing `create` mutation for the worktree
//! representation: coordinator/owner authorization, the create
//! plan (repository, branch, start, remote authority, fetch),
//! the CREATE journal lifecycle with progress events, post-
//! provision hooks, the `slot-created` active-state event, and
//! journal completion. Slot-image provisioning, validate-batch
//! seals, and interrupted-create classification stay with the
//! Python edition in this slice: their presence refuses here.
//! Fixture registries only until the edition cutover (see
//! `ensure_states::require_fixture`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::active_state::{load_cfg, slot_directory, Cfg};
use crate::config_validate::{load_config, validate_name};
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state_allow_seals,
    require_fixture, utc_now,
};
use crate::hold_write::validate_global;
use crate::journals_state::parse_journals;
use crate::status_state::{read_process_identity, Identity};

type Result<T> = std::result::Result<T, String>;

fn git(repo: &Path, args: &[&str]) -> Result<String> {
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
        .env_clear();
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") {
            command.env(key, value);
        }
    }
    let output = command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_ssh(
    repo: &Path,
    args: &[&str],
    ssh_command: Option<&str>,
    proxy: Option<&crate::finish_write::CallerProxy>,
) -> Result<String> {
    // #1940: like `git`, with a declared per-remote SSH command scoped
    // to this one network command. #1609: the extracted caller proxy
    // keys are scoped to it too, by environment.
    let mut command = Command::new("git");
    command.args(["--no-replace-objects", "-c", "core.useReplaceRefs=false"]);
    if let Some(proxy) = proxy {
        proxy.apply_args(&mut command);
    }
    command.arg("-C").arg(repo).args(args).env_clear();
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") && !crate::finish_write::is_caller_proxy_env(&key) {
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
    if let Some(ssh) = ssh_command {
        command.env("GIT_SSH_COMMAND", ssh);
    }
    let output = command
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let stderr = match proxy {
            Some(proxy) => proxy.redact(&stderr),
            None => stderr,
        };
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_ok(repo: &Path, args: &[&str]) -> bool {
    git(repo, args).is_ok()
}

/// Run Git like `git`, returning (success, stdout, stderr) untrimmed.
fn git_output(repo: &Path, args: &[&str]) -> (bool, String, String) {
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
        .env_clear();
    for (key, value) in std::env::vars() {
        if !key.starts_with("GIT_") {
            command.env(key, value);
        }
    }
    match command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .output()
    {
        Ok(output) => (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        Err(error) => (false, String::new(), format!("cannot run git: {error}")),
    }
}

/// The configured `identity` (#1096) as (name, email); None when absent.
pub(crate) fn configured_author(config: &Value) -> Option<(String, String)> {
    let section = config.get("identity")?.as_object()?;
    Some((
        section.get("name")?.as_str()?.to_string(),
        section.get("email")?.as_str()?.to_string(),
    ))
}

fn common_dir(repo: &Path) -> Result<PathBuf> {
    let common = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(common.trim().to_string()))
}

fn shared_config(repo: &Path) -> Result<String> {
    Ok(common_dir(repo)?
        .join("config")
        .to_string_lossy()
        .into_owned())
}

/// Whether `common` is a submodule's module git dir: a git dir below a
/// superproject's `.git/modules/`. Git's submodule machinery (re)writes
/// `core.worktree` into such a config on connect/update, so enabling
/// `extensions.worktreeConfig` there is never safe (#1941). Mirrors
/// `_is_submodule_common_dir`.
fn is_submodule_common_dir(common: &Path) -> bool {
    let parts: Vec<String> = common
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == ".git" && pair[1] == "modules")
}

/// One boolean Git config value, judged the way Git judges it,
/// mirroring `_config_bool`. Comparing the text with `true` missed
/// `yes`, `on`, `1`, `TRUE` and a valueless key, and only Git's own
/// reader tells a valueless key from an empty one.
fn config_bool(repo: &Path, file: &str, key: &str) -> Option<bool> {
    let (ok, value, _) = git_output(
        repo,
        &["config", "--file", file, "--type=bool", "--get", key],
    );
    ok.then(|| value.trim() == "true")
}

/// Pin a linked worktree's own location in its `config.worktree`,
/// mirroring `_pin_linked_worktree`.
///
/// Git writes `core.worktree` back into a submodule's common config
/// on every submodule update in the primary, however carefully
/// preparation moved it out, and with `extensions.worktreeConfig`
/// on, a linked worktree without a value of its own resolves that
/// relative shared value from its admin directory and reports the
/// module git dir itself. A per-worktree value is read after the
/// common config, so later shared writes can't redirect this
/// worktree. Only a worktree a shared value can hurt gets the pin:
/// the extension is on, the common config holds `core.worktree` or
/// `core.bare=true`, the repository is a submodule's module git dir,
/// or a pin already stands and a rename may have staled it. The
/// pointers are read directly and the file is written from outside
/// any repository, so a checkout that's already broken heals the
/// same way, and so the pin can stand before a hook flips the
/// extension on. Submodule sharing itself stays with the Python
/// edition; this covers the linked worktrees this edition adds and
/// the fence repair that must repoint their pins.
pub(crate) fn pin_linked_worktree(checkout: &Path) -> Result<bool> {
    let git_file = checkout.join(".git");
    if git_file.is_symlink() || !git_file.is_file() {
        return Ok(false);
    }
    let Ok(value) = std::fs::read_to_string(&git_file) else {
        return Ok(false);
    };
    let value = value.trim();
    let Some(named) = value.strip_prefix("gitdir:") else {
        return Ok(false);
    };
    if value.contains('\n') {
        return Ok(false);
    }
    let raw = PathBuf::from(named.trim());
    let admin = if raw.is_absolute() {
        raw
    } else {
        checkout.join(raw)
    };
    if admin.is_symlink() {
        return Ok(false);
    }
    let Ok(admin) = admin.canonicalize() else {
        return Ok(false);
    };
    let commondir = admin.join("commondir");
    // Both pointers have to agree, as in Python: a registration left
    // behind by a removed worktree can't claim whatever unrelated
    // directory later took its path.
    let link = admin.join("gitdir");
    let points_back = !link.is_symlink()
        && std::fs::read_to_string(&link).is_ok_and(|named| {
            let named = PathBuf::from(named.trim());
            let resolved = if named.is_absolute() {
                named
            } else {
                admin.join(named)
            };
            resolved.canonicalize().ok() == git_file.canonicalize().ok()
                && git_file.canonicalize().is_ok()
        });
    if !admin.is_dir() || commondir.is_symlink() || !commondir.is_file() || !points_back {
        return Ok(false);
    }
    let Ok(named_common) = std::fs::read_to_string(&commondir) else {
        return Ok(false);
    };
    let named_common = PathBuf::from(named_common.trim());
    let common = if named_common.is_absolute() {
        named_common
    } else {
        admin.join(named_common)
    };
    let Ok(common) = common.canonicalize() else {
        return Ok(false);
    };
    if admin.parent() != Some(common.join("worktrees").as_path()) {
        return Ok(false);
    }
    pin_proved_worktree(checkout, &admin, &common)
}

/// Pin a checkout whose admin the caller already proved, as Python's
/// `_pin_linked_worktree(admin=...)` does. The fence repair has
/// checked that the `.git` file names an admin of exactly its
/// repository and has just rewritten the `gitdir` link, so re-reading
/// the pointers there could only skip the pin silently -- the `.git`
/// file naming that admin through a symlinked path, or a missing
/// `commondir`, both did exactly that while Python wrote the pin.
pub(crate) fn pin_proved_worktree(checkout: &Path, admin: &Path, common: &Path) -> Result<bool> {
    let config = admin.join("config.worktree");
    if config.is_symlink() {
        return Err(format!(
            "linked worktree config is a symlink: {}",
            config.display()
        ));
    }
    let get = |file: &Path, key: &str| {
        let (ok, value, _) = git_output(
            Path::new("/"),
            &["config", "--file", &file.to_string_lossy(), "--get", key],
        );
        ok.then(|| value.trim().to_string())
    };
    let shared = common.join("config");
    let pinned = config.is_file() && get(&config, "core.worktree").is_some();
    let shared_text = shared.to_string_lossy().into_owned();
    if !(pinned
        || config_bool(Path::new("/"), &shared_text, "extensions.worktreeConfig") == Some(true)
        || get(&shared, "core.worktree").is_some()
        || config_bool(Path::new("/"), &shared_text, "core.bare") == Some(true)
        || is_submodule_common_dir(common))
    {
        return Ok(false);
    }
    let absolute = if checkout.is_absolute() {
        checkout.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot read the current directory: {error}"))?
            .join(checkout)
    };
    for (key, value) in [
        ("core.worktree", absolute.to_string_lossy().into_owned()),
        ("core.bare", "false".to_string()),
    ] {
        // --replace-all, because a hand-edited file can hold the
        // key twice and plain `git config` then refuses it.
        git(
            Path::new("/"),
            &[
                "config",
                "--file",
                &config.to_string_lossy(),
                "--replace-all",
                key,
                &value,
            ],
        )?;
    }
    Ok(true)
}

/// One repository's worktree-config state (#1435): whether the
/// extension is on, a `core.worktree` is still in the common config,
/// and `core.bare=true` is set there. The one reader both the identity
/// refusal and the identity apply step use, mirroring
/// `_inspect_worktree_config`, so the two cannot drift apart.
fn worktree_config_state(repo: &Path) -> Result<(String, bool, bool, bool)> {
    let shared = shared_config(repo)?;
    let get = |key: &str| {
        let (ok, value, _) = git_output(repo, &["config", "--file", &shared, "--get", key]);
        if ok {
            Some(value.trim().to_string())
        } else {
            None
        }
    };
    let extension = config_bool(repo, &shared, "extensions.worktreeConfig") == Some(true);
    let has_core_worktree = get("core.worktree").is_some();
    let bare_true = config_bool(repo, &shared, "core.bare") == Some(true);
    Ok((shared, extension, has_core_worktree, bare_true))
}

fn author_refusal(shared: &str, has_core_worktree: bool, bare_true: bool) -> String {
    let mut found = Vec::new();
    if bare_true {
        found.push("core.bare=true");
    }
    if has_core_worktree {
        found.push("core.worktree");
    }
    if found.is_empty() {
        return author_shared_refusal(shared, None);
    }
    format!(
        "configuration.identity needs extensions.worktreeConfig in {shared}, which also sets {}; with the extension on, Git applies that to every linked worktree. Move it into the main worktree's config.worktree (see git-worktree(1), CONFIGURATION FILE) or remove identity from the configuration",
        found.join(" and ")
    )
}

/// Refusal for an identity create on a shared repo with the switch off
/// (#2600), mirroring `_identity_shared_extension_refusal`: the switch
/// can only live in the common config, so the repository owner enables
/// it once in the main checkout, or the identity goes away.
fn author_shared_refusal(shared: &str, main_checkout: Option<&Path>) -> String {
    let where_ = match main_checkout {
        Some(path) => format!(" in the repository's main checkout ({})", path.display()),
        None => " in the repository's main checkout".to_string(),
    };
    format!(
        "configuration.identity needs extensions.worktreeConfig in {shared}, but that is the repository's shared config and a slot create will not write it. remedy: the repository owner runs 'git config extensions.worktreeConfig true'{where_} once, or remove identity from the configuration"
    )
}

/// Refuse, before create writes anything, a repository whose shared
/// config holds `core.bare=true` or `core.worktree`: once
/// `extensions.worktreeConfig` is on, Git applies those to every
/// linked worktree (#1096). Mirrors `_assert_git_identity_supported`.
/// The identity caller refuses rather than moving the value; moving it
/// is the explicit shared-submodule preparation's job (#1435).
pub(crate) fn assert_author_supported(repositories: &[PathBuf]) -> Result<()> {
    let mut seen: Vec<&PathBuf> = Vec::new();
    for repository in repositories {
        if seen.contains(&repository) {
            continue;
        }
        seen.push(repository);
        // Identity is skipped (and logged) for a submodule's module git
        // dir instead of refused (#1941); see apply_author.
        if is_submodule_common_dir(&common_dir(repository)?) {
            continue;
        }
        let (shared, extension, has_core_worktree, bare_true) = worktree_config_state(repository)?;
        if bare_true || has_core_worktree {
            return Err(author_refusal(&shared, has_core_worktree, bare_true));
        }
        if !extension {
            // The identity lands in the slot's linked worktree, which
            // never owns this common config (#2600).
            return Err(author_shared_refusal(&shared, Some(repository)));
        }
    }
    Ok(())
}

/// Enable `extensions.worktreeConfig` for the identity, refusing while
/// the common config still holds `core.worktree` (#1435). Mirrors
/// `_ensure_worktree_config_enabled` with moving disabled.
fn ensure_worktree_config(repo: &Path) -> Result<()> {
    let (shared, extension, has_core_worktree, bare_true) = worktree_config_state(repo)?;
    // Identity never flips a submodule's module git dir (#1941): Git
    // (re)writes core.worktree there on submodule connect/update.
    if is_submodule_common_dir(&common_dir(repo)?) {
        return Err(author_refusal(&shared, has_core_worktree, bare_true));
    }
    if has_core_worktree || bare_true {
        return Err(author_refusal(&shared, has_core_worktree, bare_true));
    }
    if !extension {
        // Write the switch only from the checkout that owns the common
        // config (#2600); a linked worktree of a shared repo refuses.
        let git_dir = git(repo, &["rev-parse", "--absolute-git-dir"])?;
        if Path::new(git_dir.trim()) != common_dir(repo)?.as_path() {
            return Err(author_shared_refusal(&shared, None));
        }
        git(
            repo,
            &[
                "config",
                "--file",
                &shared,
                "extensions.worktreeConfig",
                "true",
            ],
        )?;
    }
    Ok(())
}

/// Set the configured identity privately in every new checkout
/// (#1096): `git config --worktree` in the slot's own checkout, plain
/// `git config` in each populated submodule whose Git directory is
/// private to the slot. Mirrors `_apply_slot_git_identity`.
pub(crate) fn apply_author(
    root: &Path,
    created: &[Value],
    author: &(String, String),
    journal_path: &Path,
) -> Result<()> {
    let (name, email) = author;
    let settings = [("user.name", name.as_str()), ("user.email", email.as_str())];
    for checkout in created {
        let checkout_name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let path = root.join(
            checkout
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        // Never enable extensions.worktreeConfig on a submodule's module
        // git dir (#1941); skip this checkout's identity and log it.
        let skipped_submodule_repo = is_submodule_common_dir(&common_dir(&path)?);
        let private = (|| -> Result<String> {
            if !skipped_submodule_repo {
                ensure_worktree_config(&path)?;
                for (key, value) in settings {
                    git(&path, &["config", "--worktree", key, value])?;
                }
            }
            git(&path, &["rev-parse", "--absolute-git-dir"])
        })()
        .map_err(|error| {
            format!(
                "cannot set configuration.identity in checkout {checkout_name}: {error}; slot was left for inspection with journal {}. Fix the cause and run 'wrkslots recover'",
                journal_path.display()
            )
        })?;
        if skipped_submodule_repo {
            eprintln!(
                "identity: WARNING checkout={checkout_name}: not set: repository is a shared submodule git dir; extensions.worktreeConfig is never enabled there, identity skipped"
            );
        } else {
            eprintln!("identity: checkout={checkout_name} worktree config: {name} <{email}>");
        }
        let canonical = |value: &Path| value.canonicalize().unwrap_or_else(|_| value.to_path_buf());
        let roots = [canonical(Path::new(&private)), canonical(&path)];
        let mut outcomes = Vec::new();
        submodule_authors(&path, "", &roots, &settings, &mut outcomes);
        for (relative, outcome) in outcomes {
            let warning = if outcome == "set" { "" } else { "WARNING " };
            eprintln!(
                "identity: {warning}checkout={checkout_name} submodule={relative}: {outcome}"
            );
        }
    }
    Ok(())
}

fn submodule_authors(
    repository: &Path,
    prefix: &str,
    roots: &[PathBuf],
    settings: &[(&str, &str)],
    outcomes: &mut Vec<(String, String)>,
) {
    let modules = repository.join(".gitmodules");
    if modules.is_symlink() || !modules.is_file() {
        return;
    }
    let modules_text = modules.to_string_lossy().into_owned();
    let (listed_ok, listed, listed_err) = git_output(
        repository,
        &["config", "--file", &modules_text, "-z", "--list"],
    );
    if !listed_ok {
        let display = if prefix.is_empty() { "." } else { prefix };
        outcomes.push((
            display.to_string(),
            format!("not set: cannot read .gitmodules: {}", listed_err.trim()),
        ));
        return;
    }
    let mut declared: Vec<(String, String)> = Vec::new();
    for entry in listed.split('\0') {
        let Some((key, value)) = entry.split_once('\n') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("submodule.") else {
            continue;
        };
        let Some((module, option)) = rest.rsplit_once('.') else {
            continue;
        };
        if module.is_empty() || option != "path" {
            continue;
        }
        match declared.iter_mut().find(|(name, _)| name == module) {
            Some(existing) => existing.1 = value.to_string(),
            None => declared.push((module.to_string(), value.to_string())),
        }
    }
    for (module, raw) in declared {
        let display = format!("{prefix}{raw}");
        let relative = Path::new(&raw);
        if relative.is_absolute()
            || relative.components().next().is_none()
            || relative
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            outcomes.push((display, "not set: unsafe path in .gitmodules".to_string()));
            continue;
        }
        if !git_ok(
            repository,
            &["config", "--get", &format!("submodule.{module}.url")],
        ) {
            continue;
        }
        let nested = repository.join(relative);
        if nested.is_symlink()
            || !nested.is_dir()
            || !crate::create_text::submodule_populated(&nested)
        {
            outcomes.push((
                display,
                "not set: initialised but missing (no checkout at this path)".to_string(),
            ));
            continue;
        }
        let (Ok(git_dir), Ok(common)) = (
            git(&nested, &["rev-parse", "--absolute-git-dir"]),
            git(
                &nested,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            ),
        ) else {
            outcomes.push((
                display,
                "not set: Git cannot open this submodule".to_string(),
            ));
            continue;
        };
        let canonical = |value: &str| {
            Path::new(value)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(value))
        };
        let module_dir = canonical(&git_dir);
        if module_dir != canonical(&common)
            || !roots.iter().any(|root| module_dir.starts_with(root))
        {
            outcomes.push((
                display,
                format!(
                    "not set: its Git directory {} is not private to this slot",
                    module_dir.display()
                ),
            ));
            continue;
        }
        if let Some(error) = settings
            .iter()
            .find_map(|(key, value)| git(&nested, &["config", key, value]).err())
        {
            outcomes.push((display, format!("not set: {error}")));
            continue;
        }
        outcomes.push((display.clone(), "set".to_string()));
        submodule_authors(&nested, &format!("{display}/"), roots, settings, outcomes);
    }
}

fn identity_value(identity: &Identity) -> Value {
    crate::status_state::identity_to_value(identity)
}

/// Slot-created evidence (#1929): the offline reason lives only
/// here, which old readers treat as opaque for slot-created.
fn evidence_value(slot_type: &str, coordinator: &Identity, offline_reason: Option<&str>) -> Value {
    let mut evidence = json!({
        "slot_type": slot_type,
        "coordinator_authorized": true,
        "coordinator": identity_value(coordinator),
    });
    if let Some(reason) = offline_reason {
        if let Some(object) = evidence.as_object_mut() {
            object.insert(
                "offline_reason".to_string(),
                Value::String(reason.to_string()),
            );
        }
    }
    evidence
}

fn parent_pid(pid: i64) -> Option<i64> {
    let raw = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let closing = text.rfind(") ")?;
    let fields: Vec<&str> = text[closing + 2..].split_whitespace().collect();
    fields.get(1).and_then(|value| value.parse().ok())
}

fn assert_caller(identity: &Identity, label: &str) -> Result<()> {
    let mut current: Option<i64> = Some(std::process::id() as i64);
    let mut seen: Vec<i64> = Vec::new();
    for _ in 0..256 {
        let Some(pid) = current else { break };
        if seen.contains(&pid) {
            break;
        }
        seen.push(pid);
        if let Ok(candidate) = read_process_identity(pid) {
            if candidate == *identity {
                return Ok(());
            }
        }
        current = parent_pid(pid);
    }
    Err(format!(
        "{label} PID {} is not in the invoking process ancestry",
        identity.pid
    ))
}

fn descends_from(process: &Identity, ancestor: &Identity) -> bool {
    if read_process_identity(process.pid)
        .map(|now| now != *process)
        .unwrap_or(true)
    {
        return false;
    }
    let mut current: Option<i64> = Some(process.pid);
    let mut seen: Vec<i64> = Vec::new();
    for _ in 0..256 {
        let Some(pid) = current else { break };
        if seen.contains(&pid) {
            break;
        }
        seen.push(pid);
        if read_process_identity(pid)
            .map(|candidate| candidate == *ancestor)
            .unwrap_or(false)
        {
            return true;
        }
        current = parent_pid(pid);
    }
    false
}

fn assignments(values: &[String], label: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for value in values {
        let Some((name, item)) = value.split_once('=') else {
            return Err(format!("{label} must be NAME=VALUE: {value}"));
        };
        validate_name(name, "checkout")?;
        if out.insert(name.to_string(), item.to_string()).is_some() {
            return Err(format!("{label} supplied more than once for {name}"));
        }
    }
    Ok(out)
}

#[derive(Clone)]
struct PlanItem {
    name: String,
    destination: String,
    repository: String,
    branch: String,
    start_point: String,
    remote: String,
    remote_url_sha256: String,
    landed_ref: String,
    attach_existing: bool,
}

fn plan_obj(item: &PlanItem) -> Value {
    let mut value = json!({
        "name": item.name,
        "destination": item.destination,
        "repository": item.repository,
        "branch": item.branch,
        "start_point": item.start_point,
        "remote": item.remote,
        "remote_url_sha256": item.remote_url_sha256,
        "landed_ref": item.landed_ref,
    });
    if item.attach_existing {
        // Only an attach is recorded. Writing the field for ordinary
        // checkouts too would make every create journal unreadable to
        // readers older than CREATE_ATTACH_MIN_VERSION, while omitting
        // it here left an interrupted attach with no state to resume.
        value["attach_existing"] = Value::Bool(true);
    }
    value
}

fn checkout_obj(item: &PlanItem, head: &str) -> Value {
    json!({
        "name": item.name,
        "path": item.destination,
        "repository": item.repository,
        "branch": item.branch,
        "start_point": item.start_point,
        "remote": item.remote,
        "remote_url_sha256": item.remote_url_sha256,
        "landed_ref": item.landed_ref,
        "head": head,
        "containing_remote_refs": [],
        "vcs": "git",
    })
}

fn operation_id() -> String {
    use std::io::Read as _;
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let _ = file.read_exact(&mut bytes);
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn assert_target_clear(
    root: Option<&Path>,
    cfg: &Cfg,
    selected: &str,
    items: &[PlanItem],
) -> Result<()> {
    let document = crate::hold_write::active_document(root, cfg, selected)?;
    let mut occupied: Vec<String> = Vec::new();
    if let Some(slots) = document.get("slots").and_then(Value::as_object) {
        for slot in slots.values() {
            if let Some(checkouts) = slot.get("checkouts").and_then(Value::as_array) {
                for checkout in checkouts {
                    if let Some(path) = checkout.get("path").and_then(Value::as_str) {
                        occupied.push(path.to_string());
                    }
                }
            }
        }
    }
    for item in items {
        let target_abs = cfg.root.join(&item.destination);
        for existing in &occupied {
            let existing_abs = cfg.root.join(existing);
            if existing_abs == target_abs
                || existing_abs.starts_with(&target_abs)
                || target_abs.starts_with(&existing_abs)
            {
                return Err(format!(
                    "create target {} overlaps active checkout {existing}",
                    item.destination
                ));
            }
        }
        let repo_cwd = if PathBuf::from(&item.repository).is_absolute() {
            PathBuf::from(&item.repository)
        } else {
            cfg.root.join(&item.repository)
        };
        let listing = git(&repo_cwd, &["worktree", "list", "--porcelain", "-z"])?;
        for record in crate::git_storage_state::parse_worktree_list_z(listing.as_bytes()) {
            if crate::git_storage_state::worktree_record_path(&record).as_deref()
                == Some(target_abs.as_path())
            {
                return Err(format!(
                    "create target {} is already a registered worktree",
                    item.destination
                ));
            }
        }
    }
    Ok(())
}

/// Retained registry/storage findings as the Python `create`
/// reports them: the filesystem and Git censuses merged and sorted
/// by (machine, slot_type, slot, checkout, kind, detail).
pub(crate) fn retained_findings(root: Option<&Path>) -> Result<Vec<Value>> {
    let mut findings: Vec<Value> = Vec::new();
    for doc in [
        crate::storage_state::parse_storage(root)?,
        crate::git_storage_state::parse_storage_git(root)?,
    ] {
        if let Some(items) = doc.get("findings").and_then(Value::as_array) {
            findings.extend(items.iter().cloned());
        }
    }
    findings.sort_by_key(crate::storage_state::storage_sort_key);
    Ok(findings)
}

fn warn_retained(findings: &[Value]) {
    if findings.is_empty() {
        return;
    }
    eprintln!(
        "WARNING: registry/storage state remains INCONSISTENT ({} finding(s)); this create target is distinct and none of the reported state was changed",
        findings.len()
    );
    for item in findings {
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        let identity = [
            text("machine"),
            text("slot_type"),
            text("slot"),
            text("checkout"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("/");
        eprintln!(
            "INCONSISTENT kind={} target={}: {}",
            text("kind").unwrap_or_default(),
            if identity.is_empty() { "-" } else { &identity },
            text("detail").unwrap_or_default()
        );
        eprintln!("  REMEDY: {}", text("remedy").unwrap_or_default());
    }
}

/// shlex.join-style quoting for the suggested product-only
/// command in the harness refusal.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
        })
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Python `_assert_harness_create_allowed` (#1299): refuse a
/// harness-repo create in harness mode without the heavy opt-in.
#[allow(clippy::too_many_arguments)]
fn assert_harness_create_allowed(
    config: &Value,
    slot: &str,
    slot_type: &str,
    agent: &str,
    task: &str,
    purpose: &str,
    owner_pid: Option<i64>,
    coordinator_pid: i64,
    repos_in: &[String],
    branches_in: &[String],
    include: bool,
    reason: Option<&str>,
) -> Result<()> {
    let has_reason = reason.is_some_and(|text| !text.is_empty());
    if include && !reason.is_some_and(|text| !text.trim().is_empty()) {
        return Err("--include-harness-checkout-i-know-this-is-heavy requires --harness-checkout-reason TEXT naming why a harness checkout is needed".to_string());
    }
    if has_reason && !include {
        return Err(
            "--harness-checkout-reason requires --include-harness-checkout-i-know-this-is-heavy"
                .to_string(),
        );
    }
    let Some(harness_repo) = config.get("harness_repo").and_then(Value::as_str) else {
        if include || has_reason {
            return Err(
                "harness checkout flags require harness_repo/product_repos in configuration"
                    .to_string(),
            );
        }
        return Ok(());
    };
    let products: Vec<String> = config
        .get("product_repos")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let Ok(repositories) = assignments(repos_in, "repository") else {
        return Ok(()); // the plan path reports malformed assignments itself
    };
    let mut unknown: Vec<&String> = repositories
        .keys()
        .filter(|name| name.as_str() != harness_repo && !products.iter().any(|p| p == *name))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!(
            "create names repo(s) not declared as product repos in harness mode: {}; declared products are {}",
            unknown
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            products.join(", ")
        ));
    }
    if !repositories.contains_key(harness_repo) || (include && has_reason) {
        return Ok(());
    }
    let branches = assignments(branches_in, "branch").unwrap_or_default();
    let mut parts: Vec<String> = [
        "wrkslots",
        "create",
        slot,
        "--slot-type",
        slot_type,
        "--coordinator-authorized",
        "--agent",
        agent,
        "--task",
        task,
        "--purpose",
        purpose,
        "--coordinator-pid",
    ]
    .iter()
    .map(|part| part.to_string())
    .collect();
    parts.push(coordinator_pid.to_string());
    if let Some(owner) = owner_pid {
        parts.push("--owner-pid".to_string());
        parts.push(owner.to_string());
    }
    let product_names: Vec<&String> = repositories
        .keys()
        .filter(|name| name.as_str() != harness_repo)
        .collect();
    if product_names.is_empty() {
        for name in &products {
            parts.push("--repo".to_string());
            parts.push(format!("{name}=<{name}-checkout>"));
            parts.push("--branch".to_string());
            parts.push(format!("{name}=<new-branch>"));
        }
    } else {
        for name in product_names {
            parts.push("--repo".to_string());
            parts.push(format!("{name}={}", repositories[name.as_str()]));
            if let Some(branch) = branches.get(name.as_str()) {
                parts.push("--branch".to_string());
                parts.push(format!("{name}={branch}"));
            }
        }
    }
    let command = parts
        .iter()
        .map(|part| shell_quote(part))
        .collect::<Vec<_>>()
        .join(" ");
    Err(format!(
        "create refuses a slot including harness repo '{harness_repo}' in harness mode: a harness checkout copies every product submodule instead of one product. Create the slot from the product repo the task touches instead:\n  {command}\nIf a harness checkout is genuinely required, pass --include-harness-checkout-i-know-this-is-heavy together with --harness-checkout-reason TEXT; the reason is recorded on the slot."
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_slot(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    slot_type: &str,
    coordinator_authorized: bool,
    agent: &str,
    task: &str,
    purpose: &str,
    owner_pid: Option<i64>,
    coordinator_pid: i64,
    repos: &[String],
    remotes_in: &[String],
    remote_urls: &[String],
    branches_in: &[String],
    starts_in: &[String],
    attach_branch: bool,
    override_disk_floor: bool,
    representation: &str,
    task_scope_unit: Option<&str>,
    task_scope_invocation_id: Option<&str>,
    include_harness_checkout: bool,
    harness_checkout_reason: Option<&str>,
    offline_reason: Option<&str>,
) -> Result<Value> {
    create_slot_inner(
        root,
        machine_override,
        slot,
        slot_type,
        coordinator_authorized,
        agent,
        task,
        purpose,
        owner_pid,
        coordinator_pid,
        repos,
        remotes_in,
        remote_urls,
        branches_in,
        starts_in,
        attach_branch,
        override_disk_floor,
        representation,
        task_scope_unit,
        task_scope_invocation_id,
        include_harness_checkout,
        harness_checkout_reason,
        offline_reason,
        false,
    )
}

/// Like [`create_slot`], but the returned value also carries the
/// retained registry/storage findings the Python `create` reports,
/// warned about on stderr before the mutation, as the oracle does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_slot_text(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    slot_type: &str,
    coordinator_authorized: bool,
    agent: &str,
    task: &str,
    purpose: &str,
    owner_pid: Option<i64>,
    coordinator_pid: i64,
    repos: &[String],
    remotes_in: &[String],
    remote_urls: &[String],
    branches_in: &[String],
    starts_in: &[String],
    attach_branch: bool,
    override_disk_floor: bool,
    representation: &str,
    task_scope_unit: Option<&str>,
    task_scope_invocation_id: Option<&str>,
    include_harness_checkout: bool,
    harness_checkout_reason: Option<&str>,
    offline_reason: Option<&str>,
) -> Result<Value> {
    create_slot_inner(
        root,
        machine_override,
        slot,
        slot_type,
        coordinator_authorized,
        agent,
        task,
        purpose,
        owner_pid,
        coordinator_pid,
        repos,
        remotes_in,
        remote_urls,
        branches_in,
        starts_in,
        attach_branch,
        override_disk_floor,
        representation,
        task_scope_unit,
        task_scope_invocation_id,
        include_harness_checkout,
        harness_checkout_reason,
        offline_reason,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_slot_inner(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    slot_type: &str,
    coordinator_authorized: bool,
    agent: &str,
    task: &str,
    purpose: &str,
    owner_pid: Option<i64>,
    coordinator_pid: i64,
    repos: &[String],
    remotes_in: &[String],
    remote_urls: &[String],
    branches_in: &[String],
    starts_in: &[String],
    attach_branch: bool,
    override_disk_floor: bool,
    representation: &str,
    task_scope_unit: Option<&str>,
    task_scope_invocation_id: Option<&str>,
    include_harness_checkout: bool,
    harness_checkout_reason: Option<&str>,
    offline_reason: Option<&str>,
    collect_text: bool,
) -> Result<Value> {
    require_fixture()?;
    if !coordinator_authorized {
        return Err("worktree creation requires a coordinator assignment. state: REFUSED -- no worktree or lifecycle record was changed. remedy: ask the coordinator to assign the slot; an assigned agent may rerun with --coordinator-authorized and its own --owner-pid".to_string());
    }
    let config = load_config(root, machine_override)?;
    assert_harness_create_allowed(
        &config,
        slot,
        slot_type,
        agent,
        task,
        purpose,
        owner_pid,
        coordinator_pid,
        repos,
        branches_in,
        include_harness_checkout,
        harness_checkout_reason,
    )?;
    // Resolve like Python `_requested_representation` before any
    // provisioning side effect, so config -> image refuses here.
    let config_representation = config
        .get("slot_representation")
        .and_then(Value::as_str)
        .unwrap_or("worktree");
    let resolved =
        crate::image_record::resolve_representation(representation, config_representation)?;
    // No per-slot image under a validation root (#2698), before
    // the generic Python-provisioning refusal and any mutation.
    if resolved == "image" && slot_type == "validate" {
        if let Some(root) = config.get("validate_root").and_then(Value::as_str) {
            return Err(crate::image_record::validate_root_image_refusal(
                slot,
                Path::new(root),
            ));
        }
    }
    if let Some(refusal) = crate::image_record::provision_decision(resolved) {
        return Err(refusal.to_string());
    }
    let (cfg, selected) = load_cfg(root, machine_override)?;
    if machine_override.is_none() && std::env::var_os("WRKSLOTS_MACHINE").is_none() {
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        let short = hostname.split('.').next().unwrap_or_default().to_string();
        if selected != short {
            return Err(format!(
                "refusing worktree creation: configured machine shard '{selected}' differs from current host '{short}', and no machine override was supplied"
            ));
        }
    }
    validate_name(slot, "slot")?;
    validate_name(agent, "agent")?;
    crate::adopt_write::validate_agent_name(agent)?;
    if task.is_empty() || purpose.is_empty() {
        return Err("task and purpose must be non-empty".to_string());
    }
    if let Some(reason) = offline_reason {
        if reason.trim().is_empty() {
            return Err("--offline-reason must be non-empty when supplied".to_string());
        }
    }
    let owner = owner_pid.map(read_process_identity).transpose()?;
    let coordinator = read_process_identity(coordinator_pid)?;
    let task_scope = match (task_scope_unit, task_scope_invocation_id) {
        (Some(unit), Some(invocation)) => {
            let Some(owner_ref) = owner.as_ref() else {
                return Err("task scope requires --owner-pid".to_string());
            };
            Some(crate::adopt_write::verify_task_scope(
                owner_ref, unit, invocation,
            )?)
        }
        (None, None) => None,
        _ => {
            return Err(
                "--task-scope-unit and --task-scope-invocation-id must be supplied together"
                    .to_string(),
            );
        }
    };
    // Authorization: owner in caller ancestry, else coordinator in
    // caller ancestry and owner descending from coordinator.
    let authorized = match &owner {
        Some(owner) => {
            assert_caller(owner, "owner").is_ok()
                || (assert_caller(&coordinator, "coordinator").is_ok()
                    && descends_from(owner, &coordinator))
        }
        None => assert_caller(&coordinator, "coordinator").is_ok(),
    };
    if !authorized {
        return Err(match &owner {
            Some(owner) => format!(
                "owner PID {} is not in the invoking process ancestry and does not descend from coordinator PID {}",
                owner.pid, coordinator.pid
            ),
            None => format!(
                "coordinator PID {} is not in the invoking process ancestry",
                coordinator.pid
            ),
        });
    }
    // Global lock order (#2000, #2833): the configuration check
    // first, released before queueing, then the ACTIVE registry
    // locks with the SHA gate, as the Python edition's mutation
    // locks take them. This create used to take the ACTIVE locks
    // first, which inverted against every Python mutation and could
    // deadlock cross-edition until a wait timed out.
    let _locks =
        crate::hold_write::acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    refuse_partial_state_allow_seals(&cfg.control)?;
    if !crate::heartbeat_write::seal_paths(&cfg).is_empty() {
        return Err(
            "validation-batch seals stay with the Python edition in this slice".to_string(),
        );
    }
    let journals = parse_journals(root)?;
    if let Some(names) = journals.get("journals").and_then(Value::as_array) {
        if let Some(first) = names.first().and_then(Value::as_str) {
            return Err(crate::journals_state::journal_blocker_message(
                &cfg.control,
                first,
            ));
        }
    }
    validate_global(root, &cfg)?;
    crate::ensure_states::ensure_states_locked(root, &cfg, &selected)?;
    if slot_type == "agent" && slot == "validate" {
        return Err(
            "slot name 'validate' is reserved for the validation representation directory"
                .to_string(),
        );
    }
    for machine in crate::global_state::discover_machines(&cfg.control)? {
        let archive = crate::archive_state::parse_archive(root, Some(&machine))?;
        if let Some(records) = archive.get("records").and_then(Value::as_array) {
            if records
                .iter()
                .any(|record| record.get("slot").and_then(Value::as_str) == Some(slot))
            {
                return Err(format!(
                    "finished slots are never reused; slot '{slot}' is already archived on {machine}"
                ));
            }
        }
        if machine != selected {
            let (other_active, _) = crate::active_state::parse_state_ordered(root, Some(&machine))?;
            if let Some(slots) = other_active.get("slots").and_then(Value::as_array) {
                if slots
                    .iter()
                    .any(|record| record.get("slot").and_then(Value::as_str) == Some(slot))
                {
                    return Err(format!("slot '{slot}' is already active on {machine}"));
                }
            }
        }
    }
    // Slot/agent free + cap.
    let active = crate::hold_write::active_document(root, &cfg, &selected)?;
    if let Some(slots) = active.get("slots").and_then(Value::as_array) {
        for record in slots {
            if record.get("slot").and_then(Value::as_str) == Some(slot) {
                return Err(format!("slot '{slot}' is already active on {selected}"));
            }
            if slot_type == "agent"
                && record.get("slot_type").and_then(Value::as_str) == Some("agent")
                && record.get("agent").and_then(Value::as_str) == Some(agent)
                && record
                    .get("import_source")
                    .map(Value::is_null)
                    .unwrap_or(true)
            {
                let other = record
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Err(format!(
                    "agent '{agent}' already owns slot '{other}' on {selected}"
                ));
            }
        }
        if let Some(cap) = config.get("max_active_slots").and_then(Value::as_i64) {
            if (slots.len() as i64) >= cap {
                return Err(format!(
                    "machine {selected} already holds {} active slot(s) against max_active_slots={cap}; finish or remove a slot before allocating another",
                    slots.len()
                ));
            }
        }
    }
    // Disk floors (active only when all three thresholds are set).
    let advisory = config.get("disk_advisory_bytes").and_then(Value::as_i64);
    let emergency = config.get("disk_emergency_bytes").and_then(Value::as_i64);
    let provisioning = config
        .get("disk_provisioning_floor_bytes")
        .and_then(Value::as_i64);
    if let (Some(advisory_floor), Some(emergency_floor), Some(provisioning_floor)) =
        (advisory, emergency, provisioning)
    {
        let free = free_bytes(&create_disk_anchor(&cfg, slot_type))?;
        if free < advisory_floor {
            eprintln!(
                "WARNING: free space {:.1} GiB is below the advisory floor {:.1} GiB",
                free as f64 / 1073741824.0,
                advisory_floor as f64 / 1073741824.0
            );
        }
        if free < emergency_floor {
            return Err(format!(
                "free space {:.1} GiB is below the emergency floor {:.1} GiB; stop builds, publish durable work, and run 'wrkslots audit' and 'wrkslots clean-caches', then retry. --override-disk-floor does not bypass the emergency floor",
                free as f64 / 1073741824.0,
                emergency_floor as f64 / 1073741824.0
            ));
        }
        if free < provisioning_floor {
            if override_disk_floor {
                eprintln!(
                    "WARNING: --override-disk-floor accepted {:.1} GiB free against the provisioning floor {:.1} GiB",
                    free as f64 / 1073741824.0,
                    provisioning_floor as f64 / 1073741824.0
                );
            } else {
                return Err(format!(
                    "free space {:.1} GiB is below the provisioning floor {:.1} GiB; run 'wrkslots audit' and 'wrkslots clean-caches', then retry. Use --override-disk-floor only after inspecting the pressure",
                    free as f64 / 1073741824.0,
                    provisioning_floor as f64 / 1073741824.0
                ));
            }
        }
    }
    let slot_path = slot_directory(&cfg, slot, slot_type)?;
    let precreated_validate_slot = precreated_validate_slot(&cfg, &slot_path, slot_type);
    if (slot_path.exists() || slot_path.is_symlink()) && !precreated_validate_slot {
        return Err(format!("slot path already exists: {}", slot_path.display()));
    }
    // Plan.
    let repositories = assignments(repos, "repository")?;
    let remotes = assignments(remotes_in, "remote")?;
    let trusted_urls = assignments(remote_urls, "trusted remote URL")?;
    let mut branches = assignments(branches_in, "branch")?;
    let starts = assignments(starts_in, "start point")?;
    if repositories.is_empty() {
        return Err("create requires at least one --repo NAME=PATH".to_string());
    }
    if cfg.layout == "flat" && repositories.len() != 1 {
        return Err("flat layout requires exactly one repository per slot".to_string());
    }
    if slot_type == "validate" && branches.is_empty() {
        for name in repositories.keys() {
            branches.insert(
                name.clone(),
                format!("wrkslots/validate/{selected}/{slot}/{name}"),
            );
        }
    }
    if branches.keys().collect::<Vec<_>>() != repositories.keys().collect::<Vec<_>>() {
        return Err("branches must exactly match repositories".to_string());
    }
    for (mapping, label) in [
        (&starts, "start point"),
        (&remotes, "remote"),
        (&trusted_urls, "trusted remote URL"),
    ] {
        for name in mapping.keys() {
            if !repositories.contains_key(name) {
                return Err(format!("{label} supplied for unknown repository: {name}"));
            }
        }
    }
    let default_remote = config
        .get("default_remote")
        .and_then(Value::as_str)
        .unwrap_or("origin");
    let default_landed = config
        .get("default_landed_ref")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let landed_prefix = format!("refs/remotes/{default_remote}/");
    if !default_landed.starts_with(&landed_prefix) {
        return Err(format!(
            "default_landed_ref must be under the configured default remote {default_remote}"
        ));
    }
    let mut plan: Vec<PlanItem> = Vec::new();
    let mut commons: Vec<PathBuf> = Vec::new();
    for (name, raw_repository) in &repositories {
        if raw_repository.starts_with('/') {
            return Err(format!(
                "repository path must be relative to the parent of the project root: {raw_repository}"
            ));
        }
        let (stored_repository, repository, _resolved) =
            crate::active_state::stored_repository_parts(&cfg, raw_repository)?;
        let top = git(&repository, &["rev-parse", "--show-toplevel"])?;
        // Compare paths, not the string git printed: String == PathBuf
        // is newer than the declared 1.85 MSRV, and the Python
        // edition judges Path against Path here too.
        if Path::new(&top) != repository {
            return Err(format!(
                "repository path is not its Git worktree root: {}",
                repository.display()
            ));
        }
        let common = git(&repository, &["rev-parse", "--git-common-dir"])?;
        let common_path = if Path::new(&common).is_absolute() {
            PathBuf::from(common)
        } else {
            repository.join(common)
        };
        if commons.contains(&common_path) {
            return Err("the same Git repository was supplied more than once".to_string());
        }
        commons.push(common_path);
        let branch = branches.get(name).cloned().unwrap_or_default();
        if !git_ok(&repository, &["check-ref-format", "--branch", &branch]) {
            return Err(format!("invalid branch name: {branch}"));
        }
        let branch_already_exists = git_ok(
            &repository,
            &["show-ref", "--verify", &format!("refs/heads/{branch}")],
        );
        if branch_already_exists && !attach_branch {
            return Err(format!("local branch already exists: {branch}"));
        }
        let remote = remotes
            .get(name)
            .map(|value| value.as_str())
            .unwrap_or(default_remote);
        let landed_ref = default_landed.replacen(
            "refs/remotes/origin/",
            &format!("refs/remotes/{remote}/"),
            1,
        );
        if !landed_ref.starts_with(&format!("refs/remotes/{remote}/")) {
            return Err(format!(
                "landed ref for {name} must be under refs/remotes/{remote}/"
            ));
        }
        let url = git(&repository, &["remote", "get-url", remote])?;
        if let Some(trusted) = trusted_urls.get(name) {
            if trusted != &url {
                return Err(format!(
                    "remote '{remote}' URL differs from trusted provisioning input"
                ));
            }
        }
        let url_sha = format!("{:x}", Sha256::digest(url.as_bytes()));
        // #1929: --offline-reason skips the create-time remote fetch.
        if offline_reason.is_none() && (slot_type != "validate" || !starts.contains_key(name)) {
            // #1609: only an applied caller rewrite routes create
            // through the shared isolated fetch. An exact or ignored
            // rewrite keeps this fetch of the recorded remote, with
            // the same extracted caller proxy keys.
            let transport_url =
                crate::finish_write::caller_rewrite_transport_url(&repository, &url);
            if transport_url != url {
                crate::finish_write::fetch_remote_with_caller_rewrite(
                    &repository,
                    remote,
                    &landed_ref,
                    &url,
                    &transport_url,
                    cfg.ssh_command(remote).as_deref(),
                )?;
            } else {
                let proxy = crate::finish_write::caller_proxy_config(&repository, &url);
                git_ssh(
                    &repository,
                    &[
                        "fetch",
                        "--no-tags",
                        "--no-auto-maintenance",
                        remote,
                        &format!("+refs/heads/*:refs/remotes/{remote}/*"),
                    ],
                    cfg.ssh_command(remote).as_deref(),
                    (!proxy.is_empty()).then_some(&proxy),
                )?;
            }
        }
        let (start_point, attach_existing) = if branch_already_exists {
            let listed = git(&repository, &["worktree", "list", "--porcelain", "-z"])?;
            for record in crate::git_storage_state::parse_worktree_list_z(listed.as_bytes()) {
                if crate::git_storage_state::worktree_record_text(&record, "branch")
                    == format!("refs/heads/{branch}")
                {
                    return Err(format!(
                        "cannot attach local branch {branch}: already checked out in another worktree"
                    ));
                }
            }
            let local_sha = git(
                &repository,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/heads/{branch}^{{commit}}"),
                ],
            )?;
            let containing = git(
                &repository,
                &[
                    "for-each-ref",
                    "--contains",
                    &local_sha,
                    "--format=%(refname)",
                    &format!("refs/remotes/{remote}"),
                ],
            )?;
            if containing.lines().all(|line| line.trim().is_empty()) {
                let short_sha: String = local_sha.chars().take(12).collect();
                return Err(format!(
                    "cannot attach local branch {branch}: tip {short_sha} is not contained in any ref on remote '{remote}'; push or inspect it first"
                ));
            }
            let remote_branch_ref = format!("refs/remotes/{remote}/{branch}");
            let resolved = if let Some(explicit) = starts.get(name) {
                git(
                    &repository,
                    &["rev-parse", "--verify", &format!("{explicit}^{{commit}}")],
                )?
            } else if git_ok(&repository, &["show-ref", "--verify", &remote_branch_ref]) {
                git(
                    &repository,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("{remote_branch_ref}^{{commit}}"),
                    ],
                )?
            } else {
                local_sha
            };
            (resolved, true)
        } else {
            let start_ref = starts
                .get(name)
                .map(|value| value.as_str())
                .unwrap_or(&landed_ref);
            let resolved = git(
                &repository,
                &["rev-parse", "--verify", &format!("{start_ref}^{{commit}}")],
            )?;
            (resolved, false)
        };
        let slot_dir = slot_directory(&cfg, slot, slot_type)?;
        let destination_abs = if cfg.layout == "flat" {
            slot_dir.clone()
        } else {
            slot_dir.join(name)
        };
        let destination_relative = crate::active_state::stored_spelling(&cfg, &destination_abs)?;
        let destination = cfg.root.join(&destination_relative);
        if destination.exists() || destination.is_symlink() {
            return Err(format!(
                "checkout destination already exists: {}",
                destination.display()
            ));
        }
        // Target-clear: branch not registered to another worktree.
        let listed = git(&repository, &["worktree", "list", "--porcelain", "-z"])?;
        for record in crate::git_storage_state::parse_worktree_list_z(listed.as_bytes()) {
            if crate::git_storage_state::worktree_record_text(&record, "branch")
                == format!("refs/heads/{branch}")
            {
                return Err(format!(
                    "branch {branch} is already checked out in another worktree"
                ));
            }
        }
        plan.push(PlanItem {
            name: name.clone(),
            destination: destination_relative,
            repository: stored_repository.clone(),
            branch,
            start_point,
            remote: remote.to_string(),
            remote_url_sha256: url_sha,
            landed_ref,
            attach_existing,
        });
    }
    plan.sort_by(|left, right| left.name.cmp(&right.name));
    assert_target_clear(root, &cfg, &selected, &plan)?;
    let author = configured_author(&config);
    if author.is_some() {
        let mut repositories = Vec::new();
        for item in &plan {
            let (_, repository, _) =
                crate::active_state::stored_repository_parts(&cfg, &item.repository)?;
            repositories.push(repository);
        }
        assert_author_supported(&repositories)?;
    }
    let retained = if collect_text {
        let mut findings = retained_findings(root)?;
        if precreated_validate_slot {
            // The consumer's pre-created root is this create's own
            // target, not a directory without a row (#2698).
            findings.retain(|item| {
                !(item.get("kind").and_then(Value::as_str) == Some("directory-without-row")
                    && item.get("slot").and_then(Value::as_str) == Some(slot)
                    && item.get("slot_type").and_then(Value::as_str) == Some(slot_type))
            });
        }
        warn_retained(&findings);
        findings
    } else {
        Vec::new()
    };
    crate::hold_write::report_dead_findings(root, slot)?;
    if let Some(point) = crate::storage_state::dead_mount_at(&slot_path) {
        return Err(format!(
            "{}; it lies in slot {slot}, the slot this command acts on, so the command refuses and nothing was changed\nremedy: {}",
            crate::storage_state::dead_mount_detail(&point, Some(slot)),
            crate::storage_state::dead_mount_remedy(&point)
        ));
    }
    // Journal + worktrees.
    if let Some(parent) = slot_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create slot parent {}: {error}", parent.display()))?;
    }
    let created_at = utc_now();
    let ttl = config
        .get("heartbeat_ttl_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(60);
    let configured_hooks: Vec<String> =
        crate::config_validate::post_provision_hooks_for(&config, slot_type);
    let hooks: Vec<String> = if offline_reason.is_some() {
        Vec::new()
    } else {
        configured_hooks.clone()
    };
    let journal_path = cfg.control.join(format!(
        "CREATE.{}.{}.{}.{}.journal",
        selected.chars().count(),
        selected,
        slot.chars().count(),
        slot
    ));
    let mut created: Vec<Value> = Vec::new();
    let op_id = operation_id();
    let make_journal = |created: &Vec<Value>,
                        heartbeat_at: &str,
                        hook_progress: i64,
                        hook_failure: &Value|
     -> Value {
        let mut journal = json!({
            "schema": 2,
            "kind": "create",
            "machine": selected,
            "slot": slot,
            "agent": agent,
            "task": task,
            "purpose": purpose,
            "slot_type": slot_type,
            "created_at": created_at,
            "heartbeat_at": heartbeat_at,
            "heartbeat_ttl_seconds": ttl,
            "owner": owner.as_ref().map(identity_value).unwrap_or(Value::Null),
            "coordinator_lease": identity_value(&coordinator),
            "planned": plan.iter().map(plan_obj).collect::<Vec<_>>(),
            "created": created.clone(),
            "post_provision_hooks": hooks,
            "hook_progress": hook_progress,
            "hook_failure": hook_failure.clone(),
            "failure_policy": "leave-for-inspection",
            "operation_id": op_id,
        });
        if let Some(scope) = &task_scope {
            // An unscoped create omits the key, as Python does. Writing
            // null here made every interrupted journal this writer left
            // unreadable to both editions.
            journal["task_scope"] = scope.clone();
        }
        if let Some(reason) = harness_checkout_reason.filter(|text| !text.is_empty()) {
            if let Some(object) = journal.as_object_mut() {
                object.insert(
                    "harness_checkout_reason".to_string(),
                    Value::String(reason.to_string()),
                );
            }
        }
        if plan.iter().any(|item| item.attach_existing) {
            journal["x"] = json!({
                "min_wrkslots_version": crate::config_validate::CREATE_ATTACH_MIN_VERSION,
            });
        }
        journal
    };
    ensure_event_log(root, &cfg, &selected)?;
    let write_journal = |cfg: &Cfg, payload: &Value| -> Result<()> {
        append_event(
            cfg,
            &selected,
            "operation-progress-recorded",
            json!({
                "slot": slot,
                "operation": "create",
                "journal_path": journal_path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
                "journal": payload,
            }),
        )?;
        atomic_write_json(&journal_path, payload)
    };
    let mut heartbeat_at = created_at.clone();
    write_journal(
        &cfg,
        &make_journal(&created, &heartbeat_at, 0, &Value::Null),
    )?;
    if cfg.layout == "nested" {
        std::fs::create_dir_all(&slot_path).map_err(|error| {
            format!(
                "cannot create slot directory {}: {error}",
                slot_path.display()
            )
        })?;
    }
    for item in &plan {
        let (_, repository, _) =
            crate::active_state::stored_repository_parts(&cfg, &item.repository)?;
        let destination = cfg.root.join(&item.destination);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "cannot create checkout parent {}: {error}",
                    parent.display()
                )
            })?;
        }
        let branch_flag = if item.attach_existing { "-B" } else { "-b" };
        git(
            &repository,
            &[
                "worktree",
                "add",
                branch_flag,
                &item.branch,
                &destination.to_string_lossy(),
                &item.start_point,
            ],
        )?;
        // Before hooks run: a hook can flip extensions.worktreeConfig
        // on a repository that's itself a submodule, and the pin is
        // what keeps that flip from redirecting this checkout.
        pin_linked_worktree(&destination)?;
        let head = git(&destination, &["rev-parse", "HEAD"])?;
        created.push(checkout_obj(item, &head));
        write_journal(
            &cfg,
            &make_journal(&created, &heartbeat_at, 0, &Value::Null),
        )?;
    }
    // Post-provision hooks.
    if offline_reason.is_some() && !configured_hooks.is_empty() {
        eprintln!(
            "offline create: skipping {} configured post-provision hook(s); the slot is not fully provisioned, and recovery won't run them either",
            configured_hooks.len()
        );
    }
    let total = (created.len() * hooks.len()) as i64;
    let mut progress: i64 = 0;
    for (checkout_index, checkout) in created.iter().enumerate() {
        let checkout_name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let path = cfg.root.join(
            checkout
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        // Hooks are Git provisioning steps; an Eden (Sapling) mount
        // or any checkout without a Git working tree has nothing for
        // them to act on (#1731). Skip, advancing progress so the
        // journal plan recomputes identically on recovery.
        let skips_hooks = checkout.get("vcs").and_then(Value::as_str) == Some("eden")
            || !path.join(".git").exists();
        if skips_hooks {
            for _hook in hooks.iter() {
                progress += 1;
                write_journal(
                    &cfg,
                    &make_journal(&created, &heartbeat_at, progress, &Value::Null),
                )?;
            }
            continue;
        }
        for (hook_index, hook) in hooks.iter().enumerate() {
            let running = json!({
                "checkout": checkout_name,
                "hook_index": hook_index,
                "command": hook,
                "status": "running",
            });
            write_journal(
                &cfg,
                &make_journal(&created, &heartbeat_at, progress, &running),
            )?;
            let output = Command::new("/bin/sh")
                .args(["-c", hook])
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .env_remove("GIT_OBJECT_DIRECTORY")
                .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
                .env_remove("GIT_NAMESPACE")
                .env_remove("GIT_PREFIX")
                .current_dir(&path)
                .env(
                    "WRKSLOTS_PROJECT_ROOT",
                    cfg.root.to_string_lossy().into_owned(),
                )
                .env(
                    "WRKSLOTS_SLOT",
                    if cfg.layout == "nested" {
                        slot.to_string()
                    } else {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    },
                )
                .env("WRKSLOTS_CHECKOUT", path.to_string_lossy().into_owned())
                .env("WRKSLOTS_CHECKOUT_NAME", &checkout_name)
                .env("WRKSLOTS_SLOT_TYPE", slot_type)
                .output();
            // A failed hook journals only its return code, as Python
            // and recycle do; its stderr belongs in the refusal, not
            // the journal, where recovery rightly refused it as
            // impossible completion details.
            use std::os::unix::process::ExitStatusExt as _;
            let failed = match &output {
                Ok(output) if output.status.success() => None,
                Ok(output) => Some((
                    json!({
                        "checkout": checkout_name,
                        "hook_index": hook_index,
                        "command": hook,
                        "status": "failed",
                        "returncode": output.status.code().map(i64::from).unwrap_or_else(|| -i64::from(output.status.signal().unwrap_or(0))),
                    }),
                    String::from_utf8_lossy(&output.stderr)
                        .trim()
                        .chars()
                        .take(512)
                        .collect::<String>(),
                )),
                Err(error) => Some((
                    json!({
                        "checkout": checkout_name,
                        "hook_index": hook_index,
                        "command": hook,
                        "status": "failed-to-start",
                        "detail": error.to_string(),
                    }),
                    error.to_string(),
                )),
            };
            if let Some((failure, detail)) = failed {
                write_journal(
                    &cfg,
                    &make_journal(&created, &heartbeat_at, progress, &failure),
                )?;
                return Err(format!(
                    "post-provision hook {hook_index} for checkout {checkout_name} failed: {detail}. state: PRESERVED -- worktrees were left in place and the create journal records the failure. remedy: fix the hook, then run 'wrkslots recover' to inspect or retry"
                ));
            }
            progress += 1;
            write_journal(
                &cfg,
                &make_journal(&created, &heartbeat_at, progress, &Value::Null),
            )?;
            let _ = checkout_index;
        }
    }
    if let Some(author) = &author {
        apply_author(&cfg.root, &created, author, &journal_path)?;
    }
    // Record what provisioning made, so finish can tell build output
    // from dirty work (#1369).
    for checkout in created.iter_mut() {
        let path = cfg.root.join(
            checkout
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let entries = crate::finish_write::snapshot_provisioned(&cfg, &path)?;
        if !entries.is_empty() {
            if let Some(object) = checkout.as_object_mut() {
                object.insert("provisioned".to_string(), Value::Array(entries));
            }
        }
    }
    heartbeat_at = utc_now();
    write_journal(
        &cfg,
        &make_journal(&created, &heartbeat_at, total, &Value::Null),
    )?;
    // Re-verify process generations and checkout identity before
    // publication (the journal stays for recovery on refusal).
    if let Some(owner_ref) = &owner {
        let now = read_process_identity(owner_ref.pid)?;
        if now != *owner_ref {
            return Err(
                "owner process generation changed during create; recovery journal is preserved"
                    .to_string(),
            );
        }
        assert_caller(owner_ref, "owner")?;
    }
    let coordinator_now = read_process_identity(coordinator.pid)?;
    if coordinator_now != coordinator {
        return Err(
            "coordinator process generation changed during create; recovery journal is preserved"
                .to_string(),
        );
    }
    for (item, checkout) in plan.iter().zip(created.iter()) {
        let destination = cfg.root.join(&item.destination);
        let head = git(&destination, &["rev-parse", "HEAD"])?;
        let recorded = checkout
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if head != recorded {
            return Err(format!(
                "checkout identity changed for {}; recovery journal is preserved",
                item.name
            ));
        }
        let branch_ref = git(&destination, &["symbolic-ref", "HEAD"])?;
        if branch_ref != format!("refs/heads/{}", item.branch) {
            return Err(format!(
                "checkout branch changed for {}; recovery journal is preserved",
                item.name
            ));
        }
        let url = git(&destination, &["remote", "get-url", &item.remote])?;
        if format!("{:x}", Sha256::digest(url.as_bytes())) != item.remote_url_sha256 {
            return Err(format!(
                "checkout remote changed for {}; recovery journal is preserved",
                item.name
            ));
        }
    }
    // Register the record.
    let state = crate::hold_write::active_document(root, &cfg, &selected)?;
    let previous_revision = state.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let record = json!({
        "slot": slot,
        "agent": agent,
        "task": task,
        "purpose": purpose,
        "slot_type": slot_type,
        "machine": selected,
        "generation": 1,
        "created_at": created_at,
        "heartbeat_at": heartbeat_at,
        "heartbeat_ttl_seconds": ttl,
        "owner": owner.as_ref().map(identity_value).unwrap_or(Value::Null),
        "coordinator_lease": identity_value(&coordinator),
        "coordinator_recovery_note": Value::Null,
        "handoff": Value::Null,
        "checkouts": created,
    });
    let mut record = record;
    if let Some(scope) = &task_scope {
        if let Some(object) = record.as_object_mut() {
            object.insert("task_scope".to_string(), scope.clone());
        }
    }
    // A validate row records its configured root (#2698), exactly as
    // Python: validate + configured only, else the key stays absent.
    if slot_type == "validate" {
        if let Some(root) = &cfg.validate_root {
            if let Some(object) = record.as_object_mut() {
                object.insert(
                    "validate_root".to_string(),
                    Value::String(root.to_string_lossy().into_owned()),
                );
            }
        }
    }
    if let Some(reason) = harness_checkout_reason {
        if let Some(object) = record.as_object_mut() {
            object.insert(
                "harness_checkout_reason".to_string(),
                Value::String(reason.to_string()),
            );
        }
    }
    let record = record;
    let mut slots: Vec<Value> = state
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    slots.push(record.clone());
    slots.sort_by(|left, right| {
        left.get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                right
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
    });
    append_event(
        &cfg,
        &selected,
        "active-state-recorded",
        json!({
            "action": "slot-created",
            "slot": slot,
            "previous_revision": previous_revision,
            "revision": previous_revision + 1,
            "previous_record_sha256": Value::Null,
            "record": record,
            "evidence": evidence_value(slot_type, &coordinator, offline_reason),
        }),
    )?;
    let mut document = state.clone();
    if let Some(object) = document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_revision + 1));
        object.insert("slots".to_string(), json!(slots));
    }
    let active_path = cfg.control.join(format!("ACTIVE.{selected}.json"));
    atomic_write_json(&active_path, &document)?;
    append_event(
        &cfg,
        &selected,
        "operation-completed",
        json!({
            "slot": slot,
            "operation": "create",
            "journal_path": journal_path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        }),
    )?;
    if journal_path.exists() || journal_path.is_symlink() {
        std::fs::remove_file(&journal_path).map_err(|error| {
            format!("cannot remove journal {}: {error}", journal_path.display())
        })?;
    }
    let mut result = json!({
        "machine": selected,
        "slot": slot,
        "slot_type": slot_type,
        "agent": agent,
        "generation": 1,
        "owner_process": if owner.is_some() { "bound" } else { "unbound" },
        "checkouts": record.get("checkouts").cloned().unwrap_or(json!([])),
    });
    if collect_text {
        if let Some(object) = result.as_object_mut() {
            object.insert(
                "retained_storage_inconsistencies".to_string(),
                Value::Array(retained),
            );
        }
    }
    Ok(result)
}

/// Whether an existing slot directory is the consumer's empty
/// root (#2698), mirroring Python `_precreated_validate_slot`:
/// only a validate slot under a configured root, a real directory
/// this user owns, not group/world-writable, on its parent's
/// device, with no entries at all. Anything else keeps the
/// ordinary "slot path already exists" refusal; a flat checkout
/// destination still refuses in the plan, as in Python.
fn precreated_validate_slot(cfg: &Cfg, slot_path: &Path, slot_type: &str) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    if slot_type != "validate" || cfg.validate_root.is_none() {
        return false;
    }
    let Ok(metadata) = slot_path.symlink_metadata() else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    let Some(parent) = slot_path.parent() else {
        return false;
    };
    let Ok(parent_metadata) = parent.symlink_metadata() else {
        return false;
    };
    metadata.uid() == rustix::process::getuid().as_raw()
        && metadata.mode() & 0o022 == 0
        && metadata.dev() == parent_metadata.dev()
        && std::fs::read_dir(slot_path).is_ok_and(|mut entries| entries.next().is_none())
}

/// Whose filesystem the create disk floors judge (#2698): the
/// slot being created -- the configured validation root for a
/// validate slot, else the managed project root. One floor set,
/// applied to that filesystem alone; the audit disk report keeps
/// naming the project.
fn create_disk_anchor(cfg: &Cfg, slot_type: &str) -> PathBuf {
    if slot_type == "validate" {
        if let Some(root) = &cfg.validate_root {
            return root.clone();
        }
    }
    crate::storage_state::managed_root(cfg)
}

fn free_bytes(path: &Path) -> Result<i64> {
    // A configured root may not exist yet; its nearest existing
    // ancestor is on the filesystem the slot will be created on.
    let path = path
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .unwrap_or(path);
    let mut command = Command::new("df");
    command.args(["-B1", "--output=avail"]).arg(path);
    let output = command
        .output()
        .map_err(|error| format!("cannot measure free space at {}: {error}", path.display()))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .nth(1)
        .and_then(|line| line.trim().parse().ok())
        .ok_or_else(|| format!("cannot measure free space at {}", path.display()))
}

#[cfg(test)]
mod validate_root_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn precreated_validate_slot_adoption_and_disk_anchor() {
        let base =
            std::env::temp_dir().join(format!("wrkslotsd-precreated-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let scratch = base.join("scratch");
        let slot = scratch.join("v1");
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::create_dir_all(project.join("worktrees")).unwrap();
        let mut cfg = crate::active_state::test_cfg(project.clone());
        cfg.validate_root = Some(scratch.clone());
        assert!(precreated_validate_slot(&cfg, &slot, "validate"));
        assert!(!precreated_validate_slot(&cfg, &slot, "agent"));
        assert_eq!(create_disk_anchor(&cfg, "validate"), scratch);
        assert_eq!(create_disk_anchor(&cfg, "agent"), project.join("worktrees"));
        // Group/world-writable, non-empty, a symlink, and the key
        // unset all keep the ordinary refusal. (Owner and device
        // cannot be faked unprivileged; both are checked above.)
        std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!precreated_validate_slot(&cfg, &slot, "validate"));
        std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(slot.join("x"), "x").unwrap();
        assert!(!precreated_validate_slot(&cfg, &slot, "validate"));
        std::fs::remove_file(slot.join("x")).unwrap();
        std::os::unix::fs::symlink(&slot, scratch.join("v2")).unwrap();
        assert!(!precreated_validate_slot(
            &cfg,
            &scratch.join("v2"),
            "validate"
        ));
        cfg.validate_root = None;
        assert!(!precreated_validate_slot(&cfg, &slot, "validate"));
        assert_eq!(
            create_disk_anchor(&cfg, "validate"),
            project.join("worktrees")
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
