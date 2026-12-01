//! Idempotent resolution of the Herdr server/workspace/tab/pane chain.
//!
//! The on-disk cache is only an optimization.  Every cached ID is checked against live Herdr
//! state, including the workspace and tab labels and the pane's liveness, before it can select
//! a pane.  A pane left dead by a failed Herdr restore (listed, but restore-errored or answering
//! `pane_not_found` to `process-info`) is replaced -- tab closed and re-created under the same
//! label -- on either resolution path instead of being handed back on every run.  Cache updates
//! use an inter-process advisory lock and a unique temporary-file rename so concurrent callers
//! cannot tear the document or silently discard each other's entries.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::client::{HerdrApi, Pane};
use crate::config::{render_tab_name, Config};
use crate::error::{HerdrRunError, Result};
use crate::evict;
use crate::output;
use crate::state::{open_lock_file, pane_lock_path, session_lock_path};
use crate::textfmt::{json_pretty, quote, strict_json};

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A fully resolved destination pane and the session objects created to obtain it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    /// Herdr workspace identifier.
    pub workspace_id: String,
    /// Herdr tab identifier.
    pub tab_id: String,
    /// Herdr pane identifier.
    pub pane_id: String,
    /// Expected and live-validated workspace label.
    pub workspace_label: String,
    /// Expected and live-validated tab label.
    pub tab_label: String,
    /// Session levels created by this resolution, in creation order.
    pub created: Vec<String>,
    /// Whether the result came from a revalidated cache entry.
    pub from_cache: bool,
    /// The pane lock, when resolution took this tab over from another agent and must hand the
    /// lock it judged the tab under to the run ([`crate::evict::reuse_idle_tab`]).
    pub reservation: Option<evict::PaneReservation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheRecord {
    workspace_id: String,
    tab_id: String,
    pane_id: String,
    #[serde(default)]
    workspace_label: Option<String>,
    #[serde(default)]
    tab_label: Option<String>,
}

/// Render the configured restricted tab-label template for `agent`.
///
/// Only literal text, doubled opening or closing braces, and the exact `agent` and `project`
/// placeholders are accepted. Attribute access, conversions, format specifications, positional
/// fields, and unmatched braces are configuration errors.
pub fn tab_label_for(config: &Config, agent: &str) -> Result<String> {
    let project = Path::new(&config.project_root)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("project");
    render_tab_name(&config.tab_name, agent, project)
}

/// Return the session-cache path for `config`.
#[must_use]
pub fn cache_path(config: &Config) -> PathBuf {
    Path::new(&config.project_root)
        .join(&config.spool_dir)
        .join("session-cache.json")
}

/// Ensure and resolve the destination pane for `agent`.
///
/// When `use_cache` is true, a cache hit is used only after all IDs and labels agree with the live
/// session.  Cache read or write failures never prevent label-based resolution.
pub fn resolve_target<A: HerdrApi + ?Sized>(
    client: &A,
    config: &Config,
    agent: &str,
    use_cache: bool,
) -> Result<Target> {
    let lock_path = session_lock_path()?;
    let lock = open_lock_file(&lock_path)?;
    FileExt::lock_exclusive(&lock).map_err(|error| {
        HerdrRunError::unavailable(format!(
            "cannot lock Herdr session resolution at {}: {error}",
            lock_path.display()
        ))
    })?;
    resolve_target_locked(client, config, agent, use_cache)
}

fn resolve_target_locked<A: HerdrApi + ?Sized>(
    client: &A,
    config: &Config,
    agent: &str,
    use_cache: bool,
) -> Result<Target> {
    let tab_label = tab_label_for(config, agent)?;
    let cwd = resolved_cwd(config)?;
    let cwd = cwd.to_str().ok_or_else(|| {
        HerdrRunError::config(format!(
            "working directory is not valid UTF-8: {}",
            cwd.display()
        ))
    })?;
    let key = format!("{}\0{tab_label}", config.workspace);
    let path = cache_path(config);
    let mut created = Vec::new();

    if client.ensure_server()? {
        created.push("server".to_owned());
    }

    if use_cache && created.is_empty() {
        if let Some(cached) = load_cache(&path, &key) {
            if cache_still_valid(client, &cached, &config.workspace, &tab_label)? {
                return Ok(Target {
                    workspace_id: cached.workspace_id,
                    tab_id: cached.tab_id,
                    pane_id: cached.pane_id,
                    workspace_label: config.workspace.clone(),
                    tab_label,
                    created,
                    from_cache: true,
                    reservation: None,
                });
            }
        }
    }

    let mut reservation = None;
    let (workspace_id, tab_id) = match client.workspace_id_for_label(&config.workspace)? {
        Some(workspace_id) => {
            let tab_id = match client.tab_id_for_label(&workspace_id, &tab_label)? {
                Some(tab_id) => {
                    let server_just_started = created.iter().any(|level| level == "server");
                    replace_if_dead(
                        client,
                        config,
                        &workspace_id,
                        &tab_id,
                        &tab_label,
                        cwd,
                        &mut created,
                        server_just_started,
                    )?
                }
                None => {
                    if let Some(reuse) = evict::reuse_idle_tab(
                        client,
                        config,
                        &workspace_id,
                        agent,
                        &tab_label,
                        epoch_seconds_now(),
                        Path::new("/proc"),
                    ) {
                        reservation = Some(reuse.reservation);
                        reuse.tab_id
                    } else {
                        enforce_pane_cap(client, config, &workspace_id, agent, Path::new("/proc"))?;
                        let tab_id = client.create_tab(&workspace_id, &tab_label, cwd)?;
                        created.push("tab".to_owned());
                        tab_id
                    }
                }
            };
            (workspace_id, tab_id)
        }
        None => {
            // A new workspace already has one root tab. Rename it instead of leaving a redundant
            // default tab and adding another one.
            let (workspace_id, root_tab_id, _root_pane_id) =
                client.create_workspace(&config.workspace, cwd)?;
            client.rename_tab(&root_tab_id, &tab_label)?;
            created.extend(["workspace".to_owned(), "tab".to_owned()]);
            (workspace_id, root_tab_id)
        }
    };

    let pane_id = pane_of_tab(client, &workspace_id, &tab_id)?;
    if let Some(held) = &reservation {
        if held.pane_id != pane_id {
            // Judged unsplit under the lock a moment ago; a different pane now means somebody
            // rearranged the tab, and the lock held is not this pane's.
            return Err(HerdrRunError::unavailable(format!(
                "tab {tab_id} was taken over for this agent with pane {} but now holds pane {pane_id}; nothing was executed",
                held.pane_id
            )));
        }
    }
    let target = Target {
        workspace_id,
        tab_id,
        pane_id,
        workspace_label: config.workspace.clone(),
        tab_label,
        created,
        from_cache: false,
        reservation,
    };
    // The cache is deliberately non-authoritative. A read-only or damaged spool must not turn a
    // usable live Herdr session into a failed command.
    let _ = store_cache(&path, &key, &target);
    Ok(target)
}

fn epoch_seconds_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// Make room for ANOTHER tab once the workspace is already at `max_panes`, or refuse.
///
/// Agents are coined continuously and every one that runs a command leaves a tab behind, so the
/// command workspace grows without bound until the Herdr server itself becomes the bottleneck
/// (measured: 260 panes, >1000% CPU, every control call timing out). At the ceiling the
/// least-recently-used tab whose shell is provably idle is closed and the new tab takes its place
/// (see [`crate::evict`]); a tab running a command is never closed. Only when no tab is idle does
/// this refuse, with one legible message naming the remedy.
///
/// Checked ONLY on the create path. An agent whose tab already exists must never be locked out of
/// it -- a cap that can break work in progress is a cap that gets switched off -- and a cap that
/// refused an existing tab would also make the failure arrive at a random later moment rather than
/// when a new tab is actually being added.
fn enforce_pane_cap<A: HerdrApi + ?Sized>(
    client: &A,
    config: &Config,
    workspace_id: &str,
    agent: &str,
    proc_root: &Path,
) -> Result<()> {
    if config.max_panes == 0 {
        return Ok(());
    }
    let mut existing = client.panes(Some(workspace_id))?.len() as u64;
    // Bounded: a close that the listing never reflects must not turn into closing every tab.
    let mut budget = existing.saturating_sub(config.max_panes) + 1;
    let mut skipped = Vec::new();
    while existing >= config.max_panes && budget > 0 {
        budget -= 1;
        match evict::evict_one(client, config, workspace_id, agent, proc_root)? {
            Ok(_) => existing = client.panes(Some(workspace_id))?.len() as u64,
            Err(reasons) => {
                skipped = reasons;
                break;
            }
        }
    }
    if existing < config.max_panes {
        return Ok(());
    }
    let source = config
        .source_path
        .as_deref()
        .unwrap_or("your .herdr-run.yaml");
    let mut message = format!(
        "workspace {} already holds {existing} pane(s) and max_panes is {}; refusing to open a tab for this agent. Run 'herdr-run reap' to see which tabs are provably finished and can be closed, or raise max_panes in {source} (0 disables the cap).",
        quote(&config.workspace),
        config.max_panes
    );
    if !skipped.is_empty() {
        message.push(' ');
        message.push_str(&evict::describe_skipped(&skipped));
    }
    Err(HerdrRunError::unavailable(message))
}

/// The directory a new workspace or tab starts in: the configured `cwd`, else the project root.
///
/// An absolute path is passed through exactly as written, and the pane's `cd` resolves it; a
/// relative one is resolved lexically against the project root.
fn resolved_cwd(config: &Config) -> Result<PathBuf> {
    let root = Path::new(&config.project_root);
    let cwd = match config.cwd.as_deref() {
        Some(cwd) if !cwd.is_empty() => Path::new(cwd),
        _ => root,
    };
    if cwd.is_absolute() {
        return Ok(cwd.to_path_buf());
    }
    let joined = root.join(cwd);
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.parent().is_some() {
                    normalized.pop();
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

fn pane_of_tab<A: HerdrApi + ?Sized>(
    client: &A,
    workspace_id: &str,
    tab_id: &str,
) -> Result<String> {
    let panes = client
        .panes(Some(workspace_id))?
        .into_iter()
        .filter(|pane| pane.tab_id == tab_id)
        .collect::<Vec<_>>();
    match panes.as_slice() {
        [] => Err(HerdrRunError::unavailable(format!(
            "tab {tab_id} has no pane"
        ))),
        [pane] => Ok(pane.pane_id.clone()),
        _ => {
            let ids = panes
                .iter()
                .map(|pane| pane.pane_id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(HerdrRunError::unavailable(format!(
                "tab {tab_id} has {} panes ({ids}); herdr-run needs an unsplit tab. Close the extra panes or point tab_name at a different tab.",
                panes.len()
            )))
        }
    }
}

/// Undo `textfmt::quote` escaping, so escaped JSON can be parsed.
///
/// A failed control call's detail is shown through `display()`, which quotes the whole
/// detail when Herdr's error text holds a line break or a non-ASCII character (a deleted
/// directory's name, say). The envelope is still in there, escaped; decoding the escapes
/// recovers it.
fn decode_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(escaped @ ('"' | '\\')) => out.push(escaped),
            Some('u') if chars.peek() == Some(&'{') => {
                chars.next();
                let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    None => {
                        out.push('\\');
                        out.push('u');
                        out.push('{');
                        out.push_str(&hex);
                        out.push('}');
                    }
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Herdr's error code from a failed control call's text, or `None` when unparseable.
///
/// The code is read out of the parsed JSON envelope, never matched as a substring: an
/// error body that merely mentions a code (another code's message, a non-JSON preview, a
/// timeout that never reached Herdr) yields `None`, and `None` is not evidence of
/// anything. The text is tried as-is and with `display()` quoting undone.
/// The `display()`-quoted detail in a failure message, when it is quoted at all.
///
/// Failure text is `<purpose>: <detail>`. `display()` wraps the whole detail in
/// `"..."`; decoding is offered only when the detail (everything after the purpose
/// separator) starts AND ends with a quote. Escaped quotes inside an unquoted detail
/// (a stderr line that merely contains `\"`) are not a quoted detail and never decode.
fn quoted_detail(error_text: &str) -> Option<&str> {
    let detail = match error_text.split_once(": ") {
        Some((_purpose, detail)) => detail,
        None => error_text,
    };
    let segment = detail.trim();
    (segment.len() >= 2 && segment.starts_with('"') && segment.ends_with('"')).then_some(segment)
}

pub(crate) fn error_code(error_text: &str) -> Option<String> {
    if error_text.contains("herdr returned non-JSON output:") {
        // That message reports a call that SUCCEEDED (exit 0) with unparseable stdout; the
        // quoted preview is stdout content, never a Herdr error envelope, however much it
        // looks like one.
        return None;
    }
    let mut candidates = vec![error_text.to_owned()];
    if let Some(quoted) = quoted_detail(error_text) {
        candidates.push(decode_quoted(quoted));
    }
    for candidate in candidates {
        let Some(start) = candidate.find('{') else {
            continue;
        };
        let document = serde_json::Deserializer::from_str(&candidate[start..])
            .into_iter::<serde_json::Value>()
            .next()
            .and_then(|parsed| parsed.ok());
        let Some(document) = document else {
            continue;
        };
        if let Some(code) = document
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(|code| code.as_str())
        {
            return Some(code.to_owned());
        }
    }
    None
}

/// Positive evidence that `pane` is dead, or `None` when it is not proven dead.
///
/// A pane left behind by a failed Herdr restore is still listed, but it has no process.
/// `process-info` is always asked (one call): a pane whose process answers is alive, even
/// when the listing still carries a restore error -- a person may have restarted the pane
/// in place after the failed restore. Death needs `process-info` to answer with the
/// `pane_not_found` error envelope: it is the only code that names a missing process,
/// and an envelope with any other code proves Herdr answered, not that the process is
/// gone. A restore error whose `process-info` failed WITHOUT an envelope (a timeout, an
/// invoke failure) is refused outright (exit 69): behind that timeout the pane may be
/// live. Any other failure is NOT evidence: failing closed only costs a refused
/// replacement, while closing a live or human-used pane would destroy work. The restore
/// error still matters: it is what lets a `pane_not_found` count on the run that just
/// started the server, and what turns an unenveloped failure into a refusal.
///
/// When this run just started the Herdr server, the session may still be restoring: only
/// a restore error confirmed by the silent process counts, and a bare `pane_not_found`
/// is left for the next run.
fn dead_pane_reason<A: HerdrApi + ?Sized>(
    client: &A,
    pane: &Pane,
    server_just_started: bool,
) -> Result<Option<&'static str>> {
    let restore_error = pane
        .restore_error
        .as_deref()
        .filter(|text| !text.is_empty());
    match client.process_info(&pane.pane_id) {
        Ok(_) => Ok(None),
        Err(error) => {
            let code = error_code(&error.to_string());
            if code.as_deref() == Some("pane_not_found") {
                if server_just_started && restore_error.is_none() {
                    return Ok(None);
                }
                return Ok(Some("pane process-info reports pane_not_found"));
            }
            if restore_error.is_some() && code.is_none() {
                return Err(HerdrRunError::unavailable(format!(
                    "pane {} carries a restore error, but process-info failed without a Herdr error envelope ({error}); refusing to judge it",
                    quote(&pane.pane_id)
                )));
            }
            // Any other envelope code proves Herdr answered, not that the process is
            // gone: only pane_not_found names a missing process, so nothing else counts
            // as death.
            Ok(None)
        }
    }
}

/// Close a proven-dead pane's tab and re-create it under the same label; return the tab id.
///
/// Only ever called for a pane in the configured command workspace, under the account-global
/// resolution lock. The pane's own lock is taken without waiting (the same lock reap takes
/// before a close), and the pane is re-listed and re-judged under it, so a pane another
/// invocation just re-created is never closed. The re-list must still show the tab holding
/// exactly this one pane: closing a tab that gained a live sibling in the meantime would
/// kill that sibling. A close that fails leaves the session as it is; a re-create that
/// fails has already closed the old tab, and the next run re-creates it (the cache is not
/// republished, so the next resolution finds no tab under the label). Failures are reported
/// plainly (exit 69); there is no retry loop.
#[allow(clippy::too_many_arguments)]
fn replace_dead_pane<A: HerdrApi + ?Sized>(
    client: &A,
    config: &Config,
    workspace_id: &str,
    tab_id: &str,
    pane: &Pane,
    tab_label: &str,
    cwd: &str,
    created: &mut Vec<String>,
    server_just_started: bool,
) -> Result<String> {
    let lock_path = pane_lock_path(&pane.pane_id)?;
    let lock = open_lock_file(&lock_path)?;
    match lock.try_lock_exclusive() {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Err(HerdrRunError::unavailable(format!(
                "pane {} looks dead, but another herdr-run holds its pane lock; not replacing it",
                quote(&pane.pane_id)
            )));
        }
        Err(error) => {
            return Err(HerdrRunError::unavailable(format!(
                "cannot lock dead pane {} before replacing it: {error}",
                quote(&pane.pane_id)
            )));
        }
    }
    // Re-judged first, then re-listed, then closed at once: the gap between the last
    // check and the close holds nothing but the listing it is checked against.
    let Some(reason) = dead_pane_reason(client, pane, server_just_started)? else {
        // Another invocation re-created the pane in the meantime: use it as it stands.
        return Ok(tab_id.to_owned());
    };
    let listed = client.panes(Some(workspace_id)).map_err(|error| {
        HerdrRunError::unavailable(format!(
            "cannot re-list panes before replacing dead pane {}: {error}",
            quote(&pane.pane_id)
        ))
    })?;
    let current = listed.iter().find(|item| item.pane_id == pane.pane_id);
    let Some(current) = current else {
        return Err(HerdrRunError::unavailable(format!(
            "pane {} changed before it could be replaced; leaving the session as it is",
            quote(&pane.pane_id)
        )));
    };
    if current.tab_id != tab_id || current.workspace_id != workspace_id {
        return Err(HerdrRunError::unavailable(format!(
            "pane {} changed before it could be replaced; leaving the session as it is",
            quote(&pane.pane_id)
        )));
    }
    let siblings = listed.iter().filter(|item| item.tab_id == tab_id).count();
    if siblings != 1 {
        return Err(HerdrRunError::unavailable(format!(
            "tab {} held one pane when surveyed but holds {siblings} now; refusing to close it with a live sibling inside",
            quote(tab_id)
        )));
    }
    if pane
        .restore_error
        .as_deref()
        .is_some_and(|text| !text.is_empty())
        && !current
            .restore_error
            .as_deref()
            .is_some_and(|text| !text.is_empty())
    {
        // The verdict leaned on the surveyed listing's restore error; if Herdr has since
        // cleared it (a restart in place), that evidence is gone.
        return Err(HerdrRunError::unavailable(format!(
            "pane {} no longer carries its restore error; refusing to replace it on stale evidence",
            quote(&pane.pane_id)
        )));
    }
    client.close_tab(tab_id).map_err(|error| {
        HerdrRunError::unavailable(format!(
            "cannot close dead restored pane {} (tab {}): {error}; leaving the session as it is",
            quote(&pane.pane_id),
            quote(tab_id)
        ))
    })?;
    let new_tab_id = client
        .create_tab(workspace_id, tab_label, cwd)
        .map_err(|error| {
            HerdrRunError::unavailable(format!(
                "closed dead restored pane {} (tab {}) but cannot re-create its tab: {error}; the next run will re-create it",
                quote(&pane.pane_id),
                quote(tab_id)
            ))
        })?;
    created.push("tab".to_owned());
    output::diagnostic(&format!(
        "herdr-run: replaced dead restored pane {} (tab {}) in workspace {}: {reason}",
        quote(&pane.pane_id),
        quote(tab_id),
        quote(&config.workspace)
    ));
    Ok(new_tab_id)
}

/// Replace `tab_id`'s pane when it is proven dead; otherwise return `tab_id` unchanged.
#[allow(clippy::too_many_arguments)]
fn replace_if_dead<A: HerdrApi + ?Sized>(
    client: &A,
    config: &Config,
    workspace_id: &str,
    tab_id: &str,
    tab_label: &str,
    cwd: &str,
    created: &mut Vec<String>,
    server_just_started: bool,
) -> Result<String> {
    let panes = client
        .panes(Some(workspace_id))?
        .into_iter()
        .filter(|pane| pane.tab_id == tab_id)
        .collect::<Vec<_>>();
    let [pane] = panes.as_slice() else {
        // No pane (the caller reports it) or a split tab (refused as ambiguous): neither is
        // a dead-pane replacement, and closing anything here would be a guess.
        return Ok(tab_id.to_owned());
    };
    if dead_pane_reason(client, pane, server_just_started)?.is_none() {
        return Ok(tab_id.to_owned());
    }
    replace_dead_pane(
        client,
        config,
        workspace_id,
        tab_id,
        pane,
        tab_label,
        cwd,
        created,
        server_just_started,
    )
}

fn cache_still_valid<A: HerdrApi + ?Sized>(
    client: &A,
    cached: &CacheRecord,
    workspace_label: &str,
    tab_label: &str,
) -> Result<bool> {
    if cached
        .workspace_label
        .as_deref()
        .is_some_and(|label| label != workspace_label)
        || cached
            .tab_label
            .as_deref()
            .is_some_and(|label| label != tab_label)
        || !client.pane_exists(&cached.pane_id)
    {
        return Ok(false);
    }
    // Resolve by the configured label, not merely by cached ID. Besides detecting ID reuse, this
    // exercises the client's duplicate-label refusal instead of letting a cache hide ambiguity. A
    // lookup that fails is a cache MISS, never a failed run: the cache is an optimisation, and the
    // label-based path below asks the same questions again and reports its own errors.
    match client.workspace_id_for_label(workspace_label) {
        Ok(Some(id)) if id == cached.workspace_id => {}
        _ => return Ok(false),
    }
    match client.tab_id_for_label(&cached.workspace_id, tab_label) {
        Ok(Some(id)) if id == cached.tab_id => {}
        _ => return Ok(false),
    }
    let matched = client
        .panes(Some(&cached.workspace_id))?
        .into_iter()
        .find(|pane| {
            pane.pane_id == cached.pane_id
                && pane.tab_id == cached.tab_id
                && pane.workspace_id == cached.workspace_id
        });
    // Liveness is part of re-validation: a pane left dead by a failed restore still
    // satisfies every id/label check above, so without this the cache would hand back a
    // pane with no process behind it on every run.
    Ok(match matched {
        Some(pane) => dead_pane_reason(client, &pane, false)?.is_none(),
        None => false,
    })
}

fn load_cache(path: &Path, key: &str) -> Option<CacheRecord> {
    let contents = fs::read_to_string(path).ok()?;
    let document = strict_json(&contents)?;
    let value = document.as_object()?.get(key)?.clone();
    serde_json::from_value(value).ok()
}

fn store_cache(path: &Path, key: &str, target: &Target) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache has no parent"))?;
    let mut parent_builder = fs::DirBuilder::new();
    parent_builder.recursive(true).mode(0o700).create(parent)?;
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(lock_path)?;
    lock.set_permissions(fs::Permissions::from_mode(0o600))?;
    FileExt::lock_exclusive(&lock)?;

    let mut entries = fs::read_to_string(path)
        .ok()
        .and_then(|contents| match strict_json(&contents) {
            Some(serde_json::Value::Object(entries)) => Some(entries),
            _ => None,
        })
        .unwrap_or_default();
    let record = CacheRecord {
        workspace_id: target.workspace_id.clone(),
        tab_id: target.tab_id.clone(),
        pane_id: target.pane_id.clone(),
        workspace_label: Some(target.workspace_label.clone()),
        tab_label: Some(target.tab_label.clone()),
    };
    entries.insert(
        key.to_owned(),
        serde_json::to_value(record).map_err(io::Error::other)?,
    );

    let temporary = unique_temporary(parent);
    let write_result =
        write_cache_temporary(&temporary, &entries).and_then(|()| fs::rename(&temporary, path));
    if write_result.is_ok() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

fn unique_temporary(parent: &Path) -> PathBuf {
    let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".session-cache.{}.{}.tmp",
        std::process::id(),
        sequence
    ))
}

fn write_cache_temporary(
    path: &Path,
    entries: &serde_json::Map<String, serde_json::Value>,
) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut encoded = json_pretty(&serde_json::Value::Object(entries.clone())).into_bytes();
    encoded.push(b'\n');
    file.write_all(&encoded)?;
    file.flush()?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::{Arc, Barrier, Condvar, Mutex};
    use std::thread;

    use crate::client::{Pane, ProcessInfo};

    use super::*;

    /// The exact bytes and files a cache store leaves, shared with the other edition.
    #[test]
    fn golden_session_cache_store_bytes() {
        let document: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/record_cases.json"))
                .expect("golden record cases");
        for row in document["stored"].as_array().expect("stored rows") {
            let root = temporary_root("golden-store");
            let path = root.join("spool").join("session-cache.json");
            if let Some(existing) = row[0].as_str() {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, existing).unwrap();
            }
            let field = |index: usize| row[2][index].as_str().unwrap().to_owned();
            let target = Target {
                workspace_id: field(0),
                tab_id: field(1),
                pane_id: field(2),
                workspace_label: field(3),
                tab_label: field(4),
                created: Vec::new(),
                from_cache: false,
                reservation: None,
            };
            store_cache(&path, row[1].as_str().unwrap(), &target).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), row[3], "{row:?}");
            let mut names = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
            names.sort();
            assert_eq!(serde_json::json!(names), row[4], "{row:?}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// Session-cache entries shared with the other edition: which load, and as what.
    #[test]
    fn golden_session_cache_entries() {
        let document: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/record_cases.json"))
                .expect("golden record cases");
        let root = temporary_root("golden-cache");
        let path = root.join("session-cache.json");
        for row in document["cache"].as_array().expect("cache rows") {
            fs::write(&path, serde_json::to_string(&row[0]).unwrap()).unwrap();
            let shown =
                load_cache(&path, "agent-cmds\u{0}a").map_or(serde_json::Value::Null, |record| {
                    serde_json::json!([
                        record.workspace_id,
                        record.tab_id,
                        record.pane_id,
                        record.workspace_label,
                        record.tab_label
                    ])
                });
            assert_eq!(shown, row[1], "{row:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[derive(Clone)]
    struct FakeHerdr {
        state: Arc<Mutex<FakeState>>,
        create_gate: Option<Arc<CreateGate>>,
    }

    struct CreateGate {
        calls: AtomicUsize,
        entered: (Mutex<bool>, Condvar),
        released: (Mutex<bool>, Condvar),
    }

    impl CreateGate {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                entered: (Mutex::new(false), Condvar::new()),
                released: (Mutex::new(false), Condvar::new()),
            }
        }

        fn block_first_create(&self) {
            let ordinal = self.calls.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            if ordinal != 1 {
                return;
            }
            let (entered, entered_cv) = &self.entered;
            *entered.lock().expect("entered") = true;
            entered_cv.notify_all();
            let (released, released_cv) = &self.released;
            let mut release = released.lock().expect("released");
            while !*release {
                release = released_cv.wait(release).expect("release wait");
            }
        }

        fn wait_until_entered(&self) {
            let (entered, entered_cv) = &self.entered;
            let mut value = entered.lock().expect("entered");
            while !*value {
                value = entered_cv.wait(value).expect("entered wait");
            }
        }

        fn release(&self) {
            let (released, released_cv) = &self.released;
            *released.lock().expect("released") = true;
            released_cv.notify_all();
        }
    }

    struct FakeState {
        start_server: bool,
        workspace_id: Option<String>,
        workspace_label: Option<String>,
        tab_id: Option<String>,
        tab_label: Option<String>,
        panes: Vec<Pane>,
        calls: Vec<String>,
        nonce: String,
        dead: std::collections::HashSet<String>,
        restore_failed: std::collections::HashSet<String>,
        revive_dead_after: std::collections::HashMap<String, usize>,
        dead_probes: std::collections::HashMap<String, usize>,
        fail_process_info: bool,
        failing_close: std::collections::HashSet<String>,
        closed_tabs: Vec<String>,
        restarted: std::collections::HashSet<String>,
        lookalike: std::collections::HashSet<String>,
        split_on_next_list: Option<String>,
        fail_create_tab: bool,
        clear_restore_on_next_list: Option<String>,
        quote_dead_errors: bool,
    }

    impl Default for FakeHerdr {
        fn default() -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    start_server: false,
                    workspace_id: None,
                    workspace_label: None,
                    tab_id: None,
                    tab_label: None,
                    panes: Vec::new(),
                    calls: Vec::new(),
                    nonce: String::new(),
                    dead: std::collections::HashSet::new(),
                    restore_failed: std::collections::HashSet::new(),
                    revive_dead_after: std::collections::HashMap::new(),
                    dead_probes: std::collections::HashMap::new(),
                    fail_process_info: false,
                    failing_close: std::collections::HashSet::new(),
                    closed_tabs: Vec::new(),
                    restarted: std::collections::HashSet::new(),
                    lookalike: std::collections::HashSet::new(),
                    split_on_next_list: None,
                    fail_create_tab: false,
                    clear_restore_on_next_list: None,
                    quote_dead_errors: false,
                })),
                create_gate: None,
            }
        }
    }

    impl FakeHerdr {
        fn with_nonce(nonce: &str) -> Self {
            let fake = Self::default();
            fake.state.lock().expect("state").nonce = nonce.to_owned();
            fake
        }

        fn calls(&self) -> Vec<String> {
            self.state.lock().expect("state").calls.clone()
        }

        fn closed_tabs(&self) -> Vec<String> {
            self.state.lock().expect("state").closed_tabs.clone()
        }

        fn kill(&self, pane_id: &str, restore_failed: bool) {
            let mut state = self.state.lock().expect("state");
            if restore_failed {
                state.restore_failed.insert(pane_id.to_owned());
            } else {
                state.dead.insert(pane_id.to_owned());
            }
        }
    }

    impl HerdrApi for FakeHerdr {
        fn ensure_server(&self) -> Result<bool> {
            let mut state = self.state.lock().expect("state");
            state.calls.push("ensure".to_owned());
            Ok(std::mem::take(&mut state.start_server))
        }

        fn server_running(&self) -> bool {
            true
        }

        fn workspace_id_for_label(&self, label: &str) -> Result<Option<String>> {
            let mut state = self.state.lock().expect("state");
            state.calls.push(format!("workspace:{label}"));
            Ok((state.workspace_label.as_deref() == Some(label))
                .then(|| state.workspace_id.clone())
                .flatten())
        }

        fn create_workspace(&self, label: &str, _cwd: &str) -> Result<(String, String, String)> {
            if let Some(gate) = &self.create_gate {
                gate.block_first_create();
            }
            let mut state = self.state.lock().expect("state");
            state.calls.push("create-workspace".to_owned());
            state.workspace_id = Some("w1".to_owned());
            state.workspace_label = Some(label.to_owned());
            state.tab_id = Some("t1".to_owned());
            let pane_id = format!("p{}1", state.nonce);
            state.panes = vec![Pane {
                pane_id: pane_id.clone(),
                tab_id: "t1".to_owned(),
                workspace_id: "w1".to_owned(),
                restore_error: None,
            }];
            Ok(("w1".to_owned(), "t1".to_owned(), pane_id))
        }

        fn tab_id_for_label(&self, workspace_id: &str, label: &str) -> Result<Option<String>> {
            let state = self.state.lock().expect("state");
            if state.workspace_id.as_deref() != Some(workspace_id)
                || state.tab_label.as_deref() != Some(label)
            {
                return Ok(None);
            }
            Ok(state.tab_id.clone())
        }

        fn create_tab(&self, workspace_id: &str, label: &str, _cwd: &str) -> Result<String> {
            let mut state = self.state.lock().expect("state");
            state.calls.push("create-tab".to_owned());
            if state.fail_create_tab {
                return Err(HerdrRunError::unavailable(format!(
                    "tab create {label}: herdr refused"
                )));
            }
            state.tab_id = Some("t2".to_owned());
            state.tab_label = Some(label.to_owned());
            state.panes = vec![Pane {
                pane_id: format!("p{}2", state.nonce),
                tab_id: "t2".to_owned(),
                workspace_id: workspace_id.to_owned(),
                restore_error: None,
            }];
            Ok("t2".to_owned())
        }

        fn rename_tab(&self, tab_id: &str, label: &str) -> Result<()> {
            let mut state = self.state.lock().expect("state");
            state.calls.push("rename-tab".to_owned());
            state.tab_id = Some(tab_id.to_owned());
            state.tab_label = Some(label.to_owned());
            Ok(())
        }

        fn panes(&self, workspace_id: Option<&str>) -> Result<Vec<Pane>> {
            let mut state = self.state.lock().expect("state");
            let listed = state
                .panes
                .iter()
                .filter(|pane| workspace_id.is_none_or(|wanted| pane.workspace_id == wanted))
                .map(|pane| {
                    let mut pane = pane.clone();
                    if state.restore_failed.contains(&pane.pane_id) {
                        pane.restore_error = Some(
                            "Saved directory is unavailable. Restore the directory and restart this session."
                                .to_owned(),
                        );
                    }
                    pane
                })
                .collect::<Vec<_>>();
            if let Some(pane_id) = state.clear_restore_on_next_list.take() {
                state.restore_failed.remove(&pane_id);
            }
            if let Some(tab_id) = state.split_on_next_list.take() {
                let workspace_id = listed
                    .first()
                    .map(|pane| pane.workspace_id.clone())
                    .unwrap_or_else(|| "w1".to_owned());
                state.panes.push(Pane {
                    pane_id: format!("{tab_id}:split"),
                    tab_id: tab_id.clone(),
                    workspace_id,
                    restore_error: None,
                });
            }
            Ok(listed)
        }

        fn close_tab(&self, tab_id: &str) -> Result<()> {
            let mut state = self.state.lock().expect("state");
            state.calls.push("close-tab".to_owned());
            if state.failing_close.contains(tab_id) {
                return Err(HerdrRunError::unavailable(format!(
                    "tab close {tab_id}: herdr refused"
                )));
            }
            state.closed_tabs.push(tab_id.to_owned());
            state.panes.retain(|pane| pane.tab_id != tab_id);
            if state.tab_id.as_deref() == Some(tab_id) {
                state.tab_id = None;
                state.tab_label = None;
            }
            Ok(())
        }

        fn pane_exists(&self, pane_id: &str) -> bool {
            self.state
                .lock()
                .expect("state")
                .panes
                .iter()
                .any(|pane| pane.pane_id == pane_id)
        }

        fn process_info(&self, pane_id: &str) -> Result<ProcessInfo> {
            let mut state = self.state.lock().expect("state");
            if state.fail_process_info {
                return Err(HerdrRunError::unavailable(
                    "pane process-info: herdr is not answering",
                ));
            }
            if state.lookalike.contains(pane_id) {
                return Err(HerdrRunError::unavailable(format!(
                    "pane process-info {pane_id}: {{\"error\":{{\"code\":\"other_error\",\"message\":\"pane_not_found was ruled out for this pane\"}}}}"
                )));
            }
            if state.dead.contains(pane_id)
                || (state.restore_failed.contains(pane_id) && !state.restarted.contains(pane_id))
            {
                let probes = {
                    let entry = state.dead_probes.entry(pane_id.to_owned()).or_insert(0);
                    *entry += 1;
                    *entry
                };
                let revive = state
                    .revive_dead_after
                    .get(pane_id)
                    .is_some_and(|allowed| probes > *allowed);
                if !revive {
                    let detail = format!(
                        "{{\"error\":{{\"code\":\"pane_not_found\",\"message\":\"no live process for pane {pane_id}; café (deleted)\"}}}}"
                    );
                    let detail = if state.quote_dead_errors {
                        crate::textfmt::display(&detail)
                    } else {
                        detail
                    };
                    return Err(HerdrRunError::unavailable(format!(
                        "pane process-info {pane_id}: {detail}"
                    )));
                }
                state.dead.remove(pane_id);
                state.restore_failed.remove(pane_id);
            }
            Ok(ProcessInfo {
                pane_id: pane_id.to_owned(),
                shell_pid: 100,
                foreground_pgid: 100,
                foreground: vec![(100, "bash".to_owned(), "/bin/bash".to_owned())],
            })
        }

        fn read(&self, _pane_id: &str, _source: &str, _lines: Option<usize>) -> Result<String> {
            unreachable!()
        }

        fn run(&self, _pane_id: &str, _command: &str) -> Result<()> {
            unreachable!()
        }
    }

    fn temporary_root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "herdr-run-session-{name}-{}-{}",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("temporary root");
        path
    }

    fn config(root: &Path) -> Config {
        Config {
            project_root: root.to_string_lossy().into_owned(),
            ..Config::default()
        }
    }

    /// A workspace holding a fixed pane population, so the cap can be checked in both directions.
    ///
    /// The shared `FakeHerdr` above models one tab at a time, which cannot express "the workspace
    /// is already full"; this one carries a pane list and records whether a tab was created.
    struct CapFake {
        panes: Mutex<Vec<Pane>>,
        created: AtomicUsize,
        idle: Mutex<BTreeMap<String, i64>>,
        closed: Mutex<Vec<String>>,
        pane_prefix: String,
        /// When set, `tab close` reports success but the listing never changes.
        sticky_close: bool,
        /// Labels given by `tab rename` or planted by a test, consulted before the filler rule.
        labels: Mutex<BTreeMap<String, String>>,
    }

    impl CapFake {
        fn holding(count: usize) -> Self {
            Self::holding_panes("p", count)
        }

        /// Pane IDs carry `pane_prefix`, so a test that takes real pane locks can use IDs that no
        /// concurrently running test shares.
        fn holding_panes(pane_prefix: &str, count: usize) -> Self {
            Self {
                panes: Mutex::new(
                    (0..count)
                        .map(|index| Pane {
                            pane_id: format!("{pane_prefix}{index}"),
                            tab_id: format!("t{index}"),
                            workspace_id: "w1".to_owned(),
                            restore_error: None,
                        })
                        .collect(),
                ),
                created: AtomicUsize::new(0),
                idle: Mutex::new(BTreeMap::new()),
                closed: Mutex::new(Vec::new()),
                pane_prefix: pane_prefix.to_owned(),
                sticky_close: false,
                labels: Mutex::new(BTreeMap::new()),
            }
        }

        fn closed(&self) -> Vec<String> {
            self.closed.lock().expect("closed").clone()
        }

        fn creates(&self) -> usize {
            self.created.load(AtomicOrdering::SeqCst)
        }
    }

    impl HerdrApi for CapFake {
        fn ensure_server(&self) -> Result<bool> {
            Ok(false)
        }

        fn server_running(&self) -> bool {
            true
        }

        fn workspace_id_for_label(&self, _label: &str) -> Result<Option<String>> {
            Ok(Some("w1".to_owned()))
        }

        fn create_workspace(&self, _label: &str, _cwd: &str) -> Result<(String, String, String)> {
            unreachable!("the workspace already exists")
        }

        fn tab_id_for_label(&self, _workspace_id: &str, label: &str) -> Result<Option<String>> {
            if let Some((tab, _)) = self
                .labels
                .lock()
                .expect("labels")
                .iter()
                .find(|(_, value)| value.as_str() == label)
            {
                return Ok(Some(tab.clone()));
            }
            let panes = self.panes.lock().expect("panes");
            Ok(panes
                .iter()
                .find(|pane| pane.tab_id == format!("t{}", label.trim_start_matches("filler-")))
                .filter(|_| label.starts_with("filler-"))
                .map(|pane| pane.tab_id.clone()))
        }

        fn create_tab(&self, workspace_id: &str, _label: &str, _cwd: &str) -> Result<String> {
            let mut panes = self.panes.lock().expect("panes");
            let index = panes.len() + self.closed.lock().expect("closed").len();
            self.created.fetch_add(1, AtomicOrdering::SeqCst);
            panes.push(Pane {
                pane_id: format!("{}{index}", self.pane_prefix),
                tab_id: format!("t{index}"),
                workspace_id: workspace_id.to_owned(),
                restore_error: None,
            });
            Ok(format!("t{index}"))
        }

        fn rename_tab(&self, tab_id: &str, label: &str) -> Result<()> {
            self.labels
                .lock()
                .expect("labels")
                .insert(tab_id.to_owned(), label.to_owned());
            Ok(())
        }

        fn panes(&self, _workspace_id: Option<&str>) -> Result<Vec<Pane>> {
            Ok(self.panes.lock().expect("panes").clone())
        }

        fn pane_exists(&self, pane_id: &str) -> bool {
            self.panes
                .lock()
                .expect("panes")
                .iter()
                .any(|pane| pane.pane_id == pane_id)
        }

        fn close_tab(&self, tab_id: &str) -> Result<()> {
            let mut closed = self.closed.lock().expect("closed");
            closed.push(tab_id.to_owned());
            if self.sticky_close {
                assert!(closed.len() <= 10, "runaway eviction: {closed:?}");
                return Ok(());
            }
            drop(closed);
            self.panes
                .lock()
                .expect("panes")
                .retain(|pane| pane.tab_id != tab_id);
            Ok(())
        }

        /// Every pane runs `git push` except those given an idle shell.
        fn process_info(&self, pane_id: &str) -> Result<ProcessInfo> {
            let idle = self.idle.lock().expect("idle").get(pane_id).copied();
            Ok(match idle {
                Some(pid) => ProcessInfo {
                    pane_id: pane_id.to_owned(),
                    shell_pid: pid,
                    foreground_pgid: pid,
                    foreground: vec![(pid, "bash".to_owned(), "/bin/bash".to_owned())],
                },
                None => ProcessInfo {
                    pane_id: pane_id.to_owned(),
                    shell_pid: 1,
                    foreground_pgid: 2,
                    foreground: vec![(2, "git".to_owned(), "git push".to_owned())],
                },
            })
        }

        fn read(&self, _pane_id: &str, _source: &str, _lines: Option<usize>) -> Result<String> {
            unreachable!()
        }

        fn run(&self, _pane_id: &str, _command: &str) -> Result<()> {
            unreachable!()
        }
    }

    // Two directions, because a cap that refuses everything also passes a refusal test.

    #[test]
    fn pane_cap_refuses_a_new_tab_once_the_workspace_is_full() {
        let root = temporary_root("cap-full");
        let mut config = config(&root);
        config.max_panes = 3;
        let fake = CapFake::holding(3);
        let error = resolve_target(&fake, &config, "one-too-many", false)
            .expect_err("the cap must refuse a fourth tab");
        assert!(error.to_string().contains("max_panes is 3"), "{error}");
        // Every tab is running a command, so none may be replaced; the refusal says why.
        assert!(
            error
                .to_string()
                .contains("None of its 3 tab(s) could be replaced"),
            "{error}"
        );
        // Refused BEFORE creating anything: the workspace must not grow past the cap even by one.
        assert_eq!(fake.creates(), 0);
        assert!(fake.closed().is_empty());
        assert_eq!(fake.panes(None).unwrap().len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    /// A real session-leading process, so the replacement path reads the live `/proc`.
    fn idle_session_leader() -> std::process::Child {
        std::process::Command::new("setsid")
            .args(["sleep", "60"])
            .spawn()
            .expect("spawn a session leader")
    }

    #[test]
    fn pane_cap_replaces_the_least_recently_used_idle_tab() {
        let root = temporary_root("cap-replace");
        let mut config = config(&root);
        config.max_panes = 3;
        let prefix = format!("cap-replace-{}-p", std::process::id());
        let fake = CapFake::holding_panes(&prefix, 3);
        let mut leader = idle_session_leader();
        let pid = i64::from(leader.id());
        // `setsid` execs `sleep` in place; wait until the child really leads its own session.
        for _ in 0..200 {
            if evict::scan_session(pid, Path::new("/proc")).shell_sid == Some(pid) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        fake.idle
            .lock()
            .expect("idle")
            .insert(format!("{prefix}1"), pid);
        let target = resolve_target(&fake, &config, "newcomer", false).expect("replaced");
        let _ = leader.kill();
        let _ = leader.wait();
        assert_eq!(target.created, ["tab"]);
        assert_eq!(fake.closed(), ["t1"]);
        assert_eq!(fake.creates(), 1);
        assert_eq!(fake.panes(None).unwrap().len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    /// Record one finished run in `pane` (tab `t<index>`), finished `age` seconds ago.
    fn record_finished_run(root: &Path, pane: &str, tab: &str, agent: &str, age: u64, shell: i64) {
        let directory = root
            .join(".herdr-run")
            .join("runs")
            .join(format!("run-{pane}"));
        fs::create_dir_all(&directory).expect("run directory");
        let record = serde_json::json!({
            "agent": agent, "pane_id": pane, "run_id": format!("run-{pane}"), "exit_code": 0,
            "tab": {"id": tab, "label": agent},
            "workspace": {"id": "w1", "label": "agent-cmds"},
            "readiness": {
                "shell_pid": shell,
                "shell_start_ticks": crate::identity::process_start_ticks(shell, Path::new("/proc")),
                "boot_id": crate::identity::current_boot_id(Path::new("/proc")),
            },
        });
        fs::write(directory.join("meta.json"), record.to_string()).expect("meta");
        let marker = directory.join("exit_code");
        fs::write(&marker, "0\n").expect("marker");
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
        fs::File::open(&marker)
            .expect("open marker")
            .set_modified(when)
            .expect("age marker");
    }

    #[test]
    fn a_new_agent_takes_over_the_least_recently_used_idle_tab_once_the_idle_pool_is_full() {
        let root = temporary_root("reuse");
        let mut config = config(&root);
        let prefix = format!("reuse-{}-p", std::process::id());
        let fake = CapFake::holding_panes(&prefix, 2);
        let mut leader = idle_session_leader();
        let pid = i64::from(leader.id());
        for _ in 0..200 {
            if evict::scan_session(pid, Path::new("/proc")).shell_sid == Some(pid) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        for index in 0..2 {
            let pane = format!("{prefix}{index}");
            fake.idle.lock().expect("idle").insert(pane.clone(), pid);
            fake.labels
                .lock()
                .expect("labels")
                .insert(format!("t{index}"), format!("old-{index}"));
            record_finished_run(
                &root,
                &pane,
                &format!("t{index}"),
                &format!("old-{index}"),
                60 - index * 30,
                pid,
            );
        }

        // Below the cap a new agent gets a tab of its own, and the idle ones are left alone.
        config.max_idle_tabs = 3;
        let fresh = resolve_target(&fake, &config, "below", false).expect("new tab");
        assert_eq!(fresh.created, ["tab"]);
        assert!(fresh.reservation.is_none());

        // At the cap the least recently used idle tab (t0, finished 60 s ago) is taken over.
        config.max_idle_tabs = 2;
        let taken = resolve_target(&fake, &config, "newcomer", false).expect("reused");
        let _ = leader.kill();
        let _ = leader.wait();
        assert_eq!(taken.tab_id, "t0");
        assert_eq!(taken.pane_id, format!("{prefix}0"));
        assert!(taken.created.is_empty(), "{:?}", taken.created);
        let held = taken
            .reservation
            .as_ref()
            .expect("the verdict's lock is handed on");
        assert_eq!(held.pane_id, taken.pane_id);
        assert_eq!(fake.creates(), 1);
        assert!(fake.closed().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_cap_stops_closing_when_the_listing_never_shrinks() {
        let root = temporary_root("cap-sticky");
        let mut config = config(&root);
        config.max_panes = 3;
        let prefix = format!("cap-sticky-{}-p", std::process::id());
        let mut fake = CapFake::holding_panes(&prefix, 4);
        fake.sticky_close = true;
        let mut leader = idle_session_leader();
        let pid = i64::from(leader.id());
        for _ in 0..200 {
            if evict::scan_session(pid, Path::new("/proc")).shell_sid == Some(pid) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        fake.idle
            .lock()
            .expect("idle")
            .insert(format!("{prefix}0"), pid);
        let error = enforce_pane_cap(&fake, &config, "w1", "newcomer", Path::new("/proc"))
            .expect_err("a listing that never shrinks must end in a refusal");
        let _ = leader.kill();
        let _ = leader.wait();
        // One close per pane over the cap, plus the one that makes room: never an endless loop.
        assert_eq!(fake.closed(), ["t0", "t0"]);
        assert!(error.to_string().contains("max_panes is 3"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_cap_leaves_room_up_to_the_limit() {
        let root = temporary_root("cap-room");
        let mut config = config(&root);
        config.max_panes = 3;
        let fake = CapFake::holding(2);
        let target = resolve_target(&fake, &config, "third-agent", false).expect("third tab");
        assert_eq!(target.created, ["tab"]);
        assert_eq!(fake.panes(None).unwrap().len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_cap_never_locks_an_agent_out_of_its_existing_tab() {
        let root = temporary_root("cap-existing");
        let mut config = config(&root);
        config.max_panes = 3;
        let fake = CapFake::holding(3);
        let target = resolve_target(&fake, &config, "filler-1", false).expect("existing tab");
        assert_eq!(target.created, Vec::<String>::new());
        assert_eq!(fake.creates(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_cap_of_zero_is_unlimited() {
        let root = temporary_root("cap-zero");
        let mut config = config(&root);
        config.max_panes = 0;
        let fake = CapFake::holding(9);
        let target = resolve_target(&fake, &config, "tenth-agent", false).expect("tenth tab");
        assert_eq!(target.created, ["tab"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_cap_names_the_remedy_rather_than_only_refusing() {
        let root = temporary_root("cap-remedy");
        let mut config = config(&root);
        config.max_panes = 1;
        let fake = CapFake::holding(1);
        let error = resolve_target(&fake, &config, "another", false).expect_err("cap refusal");
        let message = error.to_string();
        assert!(message.contains("herdr-run reap"), "{message}");
        assert!(message.contains("max_panes"), "{message}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restricted_tab_renderer_accepts_only_exact_fields_and_escaped_braces() {
        let root = temporary_root("render").join("project-x");
        fs::create_dir_all(&root).unwrap();
        let mut config = config(&root);
        config.tab_name = "{{{project}}}:{agent}".to_owned();
        assert_eq!(
            tab_label_for(&config, "worker").unwrap(),
            "{project-x}:worker"
        );
        for invalid in [
            "{}",
            "{agent.name}",
            "{agent!r}",
            "{agent:>3}",
            "{agent:",
            "x}",
        ] {
            config.tab_name = invalid.to_owned();
            assert!(tab_label_for(&config, "worker").is_err(), "{invalid}");
        }
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn first_resolution_reuses_root_tab_and_second_uses_validated_cache() {
        let root = temporary_root("cache-hit");
        let config = config(&root);
        let fake = FakeHerdr::default();
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        assert_eq!(first.created, ["workspace", "tab"]);
        assert!(!first.from_cache);
        let second = resolve_target(&fake, &config, "agent", true).unwrap();
        assert!(second.from_cache);
        assert_eq!(first.pane_id, second.pane_id);
        assert_eq!(
            fake.calls()
                .iter()
                .filter(|call| call.as_str() == "create-workspace")
                .count(),
            1
        );
        let path = cache_path(&config);
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(format!("{}.lock", path.display()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_first_resolution_across_projects_creates_session_once() {
        let root = temporary_root("concurrent-resolution");
        let project_one = root.join("project-one");
        let project_two = root.join("project-two");
        fs::create_dir_all(&project_one).unwrap();
        fs::create_dir_all(&project_two).unwrap();
        let first_config = config(&project_one);
        let second_config = config(&project_two);
        let gate = Arc::new(CreateGate::new());
        let fake = FakeHerdr {
            create_gate: Some(gate.clone()),
            ..FakeHerdr::default()
        };

        let first_fake = fake.clone();
        let first =
            thread::spawn(move || resolve_target(&first_fake, &first_config, "agent", true));
        gate.wait_until_entered();

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
        let second_fake = fake.clone();
        let second = thread::spawn(move || {
            started_tx.send(()).unwrap();
            resolve_target(&second_fake, &second_config, "agent", true)
        });
        started_rx.recv().unwrap();
        thread::sleep(std::time::Duration::from_millis(100));
        let calls_while_first_blocked = gate.calls.load(AtomicOrdering::SeqCst);
        gate.release();

        let first_target = first.join().unwrap().unwrap();
        let second_target = second.join().unwrap().unwrap();
        assert_eq!(calls_while_first_blocked, 1);
        assert_eq!(gate.calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(first_target.pane_id, second_target.pane_id);
        assert_eq!(
            fake.calls()
                .iter()
                .filter(|call| call.as_str() == "create-workspace")
                .count(),
            1
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_rejects_reused_workspace_id_with_wrong_label() {
        let root = temporary_root("stale-label");
        let config = config(&root);
        let fake = FakeHerdr::default();
        resolve_target(&fake, &config, "agent", true).unwrap();
        {
            let mut state = fake.state.lock().unwrap();
            state.workspace_label = Some("someone-else".to_owned());
        }
        let second = resolve_target(&fake, &config, "agent", true).unwrap();
        assert!(!second.from_cache);
        assert_eq!(second.created, ["workspace", "tab"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn split_tab_is_refused_instead_of_selecting_an_arbitrary_pane() {
        let root = temporary_root("split");
        let config = config(&root);
        let fake = FakeHerdr::default();
        resolve_target(&fake, &config, "agent", true).unwrap();
        {
            let mut state = fake.state.lock().unwrap();
            state.panes.push(Pane {
                pane_id: "p-extra".to_owned(),
                tab_id: "t1".to_owned(),
                workspace_id: "w1".to_owned(),
                restore_error: None,
            });
        }
        let error = resolve_target(&fake, &config, "agent", false).unwrap_err();
        assert!(error.to_string().contains("needs an unsplit tab"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_cache_writers_preserve_both_entries() {
        let root = temporary_root("writers");
        let config = config(&root);
        let path = cache_path(&config);
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for index in 0..2 {
            let barrier = barrier.clone();
            let path = path.clone();
            workers.push(thread::spawn(move || {
                let target = Target {
                    workspace_id: format!("w{index}"),
                    tab_id: format!("t{index}"),
                    pane_id: format!("p{index}"),
                    workspace_label: "workspace".to_owned(),
                    tab_label: format!("agent-{index}"),
                    created: Vec::new(),
                    from_cache: false,
                    reservation: None,
                };
                barrier.wait();
                store_cache(&path, &format!("key-{index}"), &target).unwrap();
            }));
        }
        barrier.wait();
        for worker in workers {
            worker.join().unwrap();
        }
        let document: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(document.len(), 2);
        assert!(document.contains_key("key-0"));
        assert!(document.contains_key("key-1"));
        fs::remove_dir_all(root).unwrap();
    }

    // Dead restored panes are replaced, never reused (#2583). Mirrors the Python suite.

    #[test]
    fn restore_failed_pane_is_replaced_on_the_cache_path() {
        let root = temporary_root("dead-cache");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583cache-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);

        let second = resolve_target(&fake, &config, "agent", true).unwrap();

        assert!(!second.from_cache);
        assert_ne!(second.pane_id, first.pane_id);
        assert_ne!(second.tab_id, first.tab_id);
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
        // The cache is republished with the new ids, and a third run reuses the new pane.
        let cached = fs::read_to_string(cache_path(&config)).unwrap();
        assert!(cached.contains(&second.pane_id), "{cached}");
        assert!(cached.contains(&second.tab_id), "{cached}");
        let third = resolve_target(&fake, &config, "agent", true).unwrap();
        assert!(third.from_cache);
        assert_eq!(third.pane_id, second.pane_id);
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_failed_pane_is_replaced_without_cache() {
        let root = temporary_root("dead-nocache");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583nocache-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_ne!(second.pane_id, first.pane_id);
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_not_found_pane_is_replaced_on_both_paths() {
        for use_cache in [true, false] {
            let root = temporary_root("dead-notfound");
            let config = config(&root);
            let fake = FakeHerdr::with_nonce("2583notfound-");
            let first = resolve_target(&fake, &config, "agent", true).unwrap();
            fake.kill(&first.pane_id, false);

            let second = resolve_target(&fake, &config, "agent", use_cache).unwrap();

            assert_ne!(second.pane_id, first.pane_id);
            assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn live_pane_is_never_replaced() {
        let root = temporary_root("dead-live");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583live-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambiguous_process_info_failure_closes_nothing() {
        let root = temporary_root("dead-ambiguous");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583ambig-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.state.lock().expect("state").fail_process_info = true;

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pane_revived_before_the_close_is_not_closed() {
        let root = temporary_root("dead-revived");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583revive-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, false);
        fake.state
            .lock()
            .expect("state")
            .revive_dead_after
            .insert(first.pane_id.clone(), 2);

        let second = resolve_target(&fake, &config, "agent", true).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dead_pane_in_another_workspace_is_never_replaced() {
        let root = temporary_root("dead-otherws");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583other-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.state.lock().expect("state").panes.push(Pane {
            pane_id: "p-other".to_owned(),
            tab_id: "t-other".to_owned(),
            workspace_id: "w-other".to_owned(),
            restore_error: None,
        });
        fake.kill("p-other", true);

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        assert!(fake
            .state
            .lock()
            .expect("state")
            .panes
            .iter()
            .any(|pane| pane.pane_id == "p-other"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_refuses_while_another_run_holds_the_pane_lock() {
        let root = temporary_root("dead-locked");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583lock-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        let lock_path = pane_lock_path(&first.pane_id).unwrap();
        let held = open_lock_file(&lock_path).unwrap();
        FileExt::lock_exclusive(&held).unwrap();

        let error = resolve_target(&fake, &config, "agent", false).expect_err("lock must refuse");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(fake.closed_tabs().is_empty());
        drop(held);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tab_split_between_listings_is_not_closed() {
        let root = temporary_root("dead-split");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583split-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state.lock().expect("state").split_on_next_list = Some(first.tab_id.clone());

        let error = resolve_target(&fake, &config, "agent", false).expect_err("split must refuse");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_error_with_a_live_process_is_not_replaced() {
        let root = temporary_root("dead-restarted");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583restart-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state
            .lock()
            .expect("state")
            .restarted
            .insert(first.pane_id.clone());

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn error_body_merely_mentioning_pane_not_found_is_not_dead() {
        let root = temporary_root("dead-lookalike");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583look-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.state
            .lock()
            .expect("state")
            .lookalike
            .insert(first.pane_id.clone());

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn just_started_server_replaces_only_confirmed_restore_errors() {
        let root = temporary_root("dead-freshserver");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583fresh-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, false);
        fake.state.lock().expect("state").start_server = true;

        let second = resolve_target(&fake, &config, "agent", true).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());

        fake.kill(&first.pane_id, true);
        fake.state.lock().expect("state").start_server = true;
        let third = resolve_target(&fake, &config, "agent", true).unwrap();
        assert_ne!(third.pane_id, first.pane_id);
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_recreate_reports_and_the_next_run_recovers() {
        let root = temporary_root("dead-recreatefail");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583recreate-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state.lock().expect("state").fail_create_tab = true;

        let error =
            resolve_target(&fake, &config, "agent", false).expect_err("re-create must fail");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(
            error.to_string().contains("next run will re-create it"),
            "{error}"
        );
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);

        fake.state.lock().expect("state").fail_create_tab = false;
        let recovered = resolve_target(&fake, &config, "agent", false).unwrap();
        assert_ne!(recovered.pane_id, first.pane_id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_error_plus_unenveloped_process_info_failure_refuses() {
        let root = temporary_root("dead-timeout");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583timeout-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state.lock().expect("state").fail_process_info = true;

        let error =
            resolve_target(&fake, &config, "agent", false).expect_err("timeout must refuse");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(
            error.to_string().contains("without a Herdr error envelope"),
            "{error}"
        );
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_error_cleared_before_the_close_refuses() {
        let root = temporary_root("dead-stale");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583stale-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state
            .lock()
            .expect("state")
            .dead
            .insert(first.pane_id.clone());
        fake.state.lock().expect("state").clear_restore_on_next_list = Some(first.pane_id.clone());

        let error = resolve_target(&fake, &config, "agent", false).expect_err("stale must refuse");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(
            error
                .to_string()
                .contains("no longer carries its restore error"),
            "{error}"
        );
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_error_plus_other_envelope_code_is_not_dead() {
        let root = temporary_root("dead-othercode");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583othercode-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state
            .lock()
            .expect("state")
            .lookalike
            .insert(first.pane_id.clone());

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_eq!(second.pane_id, first.pane_id);
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_json_preview_is_never_a_death_verdict() {
        let preview = "{\"error\":{\"code\":\"pane_not_found\"}} trailing words";
        let text = format!(
            "pane process-info w1:p1: herdr returned non-JSON output: {}",
            crate::textfmt::quote(preview)
        );
        assert_eq!(error_code(&text), None);
    }

    #[test]
    fn quoted_envelope_drives_a_full_replacement() {
        let root = temporary_root("dead-quoted");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583quoted-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, false);
        fake.state.lock().expect("state").quote_dead_errors = true;

        let second = resolve_target(&fake, &config, "agent", false).unwrap();

        assert_ne!(second.pane_id, first.pane_id);
        assert_eq!(fake.closed_tabs(), vec![first.tab_id.clone()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unquoted_escaped_envelope_is_never_decoded() {
        let text = "pane process-info w1:p1: request failed: \"{\\\"error\\\":{\\\"code\\\":\\\"pane_not_found\\\"}}\"";
        assert_eq!(error_code(text), None);
    }

    #[test]
    fn just_started_server_with_stale_restore_error_refuses() {
        let root = temporary_root("dead-freshstale");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583freshstale-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state
            .lock()
            .expect("state")
            .dead
            .insert(first.pane_id.clone());
        fake.state.lock().expect("state").clear_restore_on_next_list = Some(first.pane_id.clone());
        fake.state.lock().expect("state").start_server = true;

        let error = resolve_target(&fake, &config, "agent", true).expect_err("stale must refuse");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(
            error
                .to_string()
                .contains("no longer carries its restore error"),
            "{error}"
        );
        assert!(fake.closed_tabs().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_close_reports_plainly_and_leaves_state_as_is() {
        let root = temporary_root("dead-closefail");
        let config = config(&root);
        let fake = FakeHerdr::with_nonce("2583closefail-");
        let first = resolve_target(&fake, &config, "agent", true).unwrap();
        fake.kill(&first.pane_id, true);
        fake.state
            .lock()
            .expect("state")
            .failing_close
            .insert(first.tab_id.clone());

        let error = resolve_target(&fake, &config, "agent", false).expect_err("close must fail");

        assert_eq!(error.exit_code(), 69, "{error}");
        assert!(fake
            .state
            .lock()
            .expect("state")
            .panes
            .iter()
            .any(|pane| pane.tab_id == first.tab_id));
        fs::remove_dir_all(root).unwrap();
    }
}
