//! `local-ci-hub` front door (Rust edition).
//!
//! The surface is the read side: `receipt show` / `receipt verify`
//! judge one exact commit by tailing the git least-common-denominator
//! store through the disposable index, and `ledger rows` /
//! `ledger digest-rows` / `ledger verdicts` expose the folded history.
//! Every answer names the read authority and cursor it folded. Exit
//! codes: 0 qualified, 1 not-qualified or refused, 2 no-result or
//! cannot-tell, 75 could-not-run — reused by `history first-bad`
//! to mean indeterminate or flaky evidence: rerun to localize; it
//! is neither a pass nor a failure verdict. History and read-only
//! run listing are S5 step 1; synchronous `run start --wait` is
//! S5 step 2; `run sweep` (orphan reconciliation and checkout
//! retirement, with lock-ownership liveness in list/status) is
//! S5 step 3a; detached start (admission here, supervision in
//! a detached supervisor process) is step 3c; `run stop`
//! (journaled stop request, supervisor-owned kill, verified
//! escalation) is step 3d.

use crate::deployment::{
    DeploymentConfig, DEFAULT_BINDING_TREE_FIELD, DEFAULT_EVIDENCE_HEAD_FIELD, DEFAULT_GIT_REF,
    DEFAULT_REPO,
};
use crate::digest::receipt_digest_with;
use crate::event::{check_events, is_fixture_event, union, Refusal};
use crate::expand::{expand_line_with, ExpandConfig, FileEvidence, NoEvidence};
use crate::fold::terminal_row;
use crate::history;
use crate::index::{Cursor, Index};
use crate::project_config::ProjectConfig;
use crate::pyjson::{dumps_sorted, PyValue};
use crate::run_handle::RunHandle;
use crate::store::{GitStore, ReadLimits, Role, Store};
use crate::verdict::{assess, is_qualified_measurement, qualified_sort_key, Policy, Verdict};
use clap::{Parser, Subcommand};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command as ProcCommand;

#[derive(Parser)]
#[command(
    name = "local-ci-hub",
    version = build_stamp::version_text(env!("CARGO_PKG_VERSION"), option_env!("LOCAL_CI_HUB_BUILD_COMMIT"), option_env!("LOCAL_CI_HUB_BUILD_DIRTY")),
    about = "Local CI hub (Rust edition, read side): ledger history and receipt verdicts.",
    after_help = "EXAMPLES:\n  local-ci-hub quickstart\n  local-ci-hub --config local-ci-hub.toml receipt verify HEAD\n  local-ci-hub --config deployment.json ledger digest-rows\n  local-ci-hub --repo . --git-ref HEAD ledger rows --terminals\nSee rs/local-ci-hub/README.md for configuration and every deployment flag."
)]
struct Cli {
    /// Config file: a `.toml` project config (`local-ci-hub.toml`;
    /// see local-ci-hub.example.toml) or a `.json` deployment config
    /// (see deployment.example.json). Without `--config`, a project
    /// config is discovered as `./local-ci-hub.toml`, then
    /// `./ci/local-ci-hub.toml`. Precedence: explicit flag, then
    /// deployment config, then project config, then built-in default.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Git repository holding the ledger shards (default: `.`;
    /// config key `repo`).
    #[arg(long, global = true)]
    repo: Option<PathBuf>,
    /// Ref (or commit) whose git objects are the read authority
    /// (default: `HEAD`; config key `git_ref`).
    #[arg(long, global = true)]
    git_ref: Option<String>,
    /// Evidence archive root holding `run-evidence/` objects
    /// (default: unset, no evidence source; config key
    /// `evidence_root`).
    #[arg(long, global = true)]
    evidence_root: Option<PathBuf>,
    /// `cell_results` field naming the validated tree for derived
    /// evidence bindings (default: `tree`; config key
    /// `binding_tree_field`).
    #[arg(long, global = true)]
    binding_tree_field: Option<String>,
    /// Extra base-evidence field names the predicate requires from
    /// schema 5 on (repeatable; config key `base_fields` replaces
    /// the whole list when no flag is given).
    #[arg(long, global = true)]
    base_field: Vec<String>,
    /// Producer tool names whose events are admission fixtures and are
    /// excluded after the union (repeatable; config key
    /// `fixture_producers` replaces the whole list when no flag is
    /// given).
    #[arg(long, global = true)]
    fixture_producer: Vec<String>,
    /// `cell_results` field naming the validated head for typed
    /// evidence canonicalization (default: `validated_head_sha`;
    /// config key `evidence_head_field`).
    #[arg(long, global = true)]
    evidence_head_field: Option<String>,
    /// Index file path (default: ephemeral in-memory index; config
    /// key `index`, `null` keeps the default).
    #[arg(long, global = true)]
    index: Option<PathBuf>,
    /// Print JSON instead of the human summary.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the five-step quick-start.
    Quickstart,
    /// Time-green metrics over a window (reported measurements,
    /// never gate inputs).
    Metrics {
        #[command(subcommand)]
        action: MetricsAction,
    },
    /// Receipt verdicts for exact commits.
    Receipt {
        #[command(subcommand)]
        action: ReceiptAction,
    },
    /// Folded ledger history.
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
    /// Branch-history questions (read-only).
    History {
        #[command(subcommand)]
        action: HistoryAction,
    },
    /// Run lifecycle: synchronous start, handle list/status, and
    /// admission-floor re-proof.
    Run {
        #[command(subcommand)]
        action: RunAction,
    },
}

#[derive(Subcommand)]
enum MetricsAction {
    /// Main green hours (form A): the main tip's classified state
    /// integrated over the window, per configured line.
    GreenHours {
        /// Window start, ISO 8601.
        #[arg(long = "from")]
        from: String,
        /// Window end, ISO 8601.
        #[arg(long = "to")]
        to: String,
        /// Headline rule: `commit-state` (default) or `tip-at-finish`.
        #[arg(long)]
        rule: Option<String>,
        /// Run-records directory (overrides `[metrics] runs_dir`).
        #[arg(long)]
        runs_dir: Option<PathBuf>,
        /// Run artifacts root (overrides `[metrics] artifacts_dir`).
        #[arg(long)]
        artifacts_dir: Option<PathBuf>,
        /// Push-records file (JSON array or JSONL).
        #[arg(long)]
        push_records: Option<PathBuf>,
        /// Extra classifications JSONL (bisect rows).
        #[arg(long)]
        classifications: Option<PathBuf>,
    },
    /// Green-time integral (form B): percent of conclusive
    /// authoritative-run wall-clock green; no-result and gap are
    /// excluded from the denominator and always printed beside it.
    GreenTime {
        /// Repository identity as rows spell it.
        #[arg(long)]
        repo: Option<String>,
        /// Keep runs created at or after this date/timestamp text.
        #[arg(long)]
        since: Option<String>,
        /// Authoritative workflow name (repeatable).
        #[arg(long = "workflow")]
        workflow: Vec<String>,
        /// Per-bucket trend instead of the snapshot: day or week.
        #[arg(long)]
        trend: Option<String>,
        /// Append this snapshot as JSONL (default: the store dir's
        /// log; a value names another path).
        #[arg(long, num_args = 0..=1, require_equals = true)]
        append_log: Option<Option<PathBuf>>,
    },
}

#[derive(Subcommand)]
enum ReceiptAction {
    /// Show the verdict for COMMIT (exact id, or HEAD).
    Show {
        /// Exact commit id to judge.
        commit: String,
    },
    /// Verify COMMIT qualifies: one terse line, exit 0 qualified,
    /// 1 not-qualified, 2 no-result.
    Verify {
        /// Exact commit id to judge.
        commit: String,
    },
}

#[derive(Subcommand)]
enum LedgerAction {
    /// Print folded rows, one sorted-keys JSON object per line. With
    /// `--terminals`, print sorted terminal-field lines instead.
    Rows {
        /// Print sorted terminal-field lines (run_id, commit, result,
        /// host, finished_at) instead of full rows.
        #[arg(long)]
        terminals: bool,
    },
    /// Print one `{"digest": ..., "run_id": ...}` object per folded row.
    DigestRows,
    /// Print one verdict object per distinct row commit, sorted by commit.
    Verdicts,
    /// Print the qualified measurement rows themselves, in event
    /// time order: HARD greens with a positive executed count and
    /// complete gate accounting (the green-timing population).
    QualifiedRows,
    /// Spool event lines from a file (or stdin with `-`) and fan
    /// them out to the configured stores; refused events stay
    /// spooled and exit 1 names them.
    Append {
        /// Event-lines file, or `-` (default) for stdin.
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Publish the spool to git: drain only once ancestry proves it.
    Publish,
    /// Print one scope-aware verdict label per queried commit id
    /// (prefix match either way): PASS, FAIL, NO-VERDICT,
    /// TARGETED-ONLY or SCOPE-UNDECLARED. A targeted run never
    /// reads as PASS. Exit is the worst verdict's code.
    CommitVerdict {
        /// Commit ids (full or unambiguous prefixes) to judge.
        #[arg(required = true)]
        commits: Vec<String>,
    },
}

#[derive(Subcommand)]
enum HistoryAction {
    /// Newest first-parent fully-qualified commit on a branch.
    /// Exit 0 found, 3 recorded but none green, 4 no evidence.
    NewestGreen {
        /// Branch ref to walk (default: the source repo's default branch).
        #[arg(long)]
        branch: Option<String>,
        /// Repository holding the branch history
        /// (default: the project root, else `.`).
        #[arg(long)]
        source_repo: Option<PathBuf>,
        /// First-parent window cap (1..=100000).
        #[arg(long, default_value_t = 500)]
        max_commits: usize,
    },
    /// First bad commit for one named gate or cell, anchored on
    /// the newest recorded outcome. Exit 0 localized, 75
    /// indeterminate window or flaky evidence, 3 failure without
    /// a known good, 4 tip-green or no evidence.
    FirstBad {
        /// Gate name, bare cell test/name, gate:<name>, or a
        /// JSON cell identity such as
        /// cell:["lane","category","test","mode","backend"].
        #[arg(long, required = true)]
        cell: String,
        /// Branch ref to walk (default: the source repo's default branch).
        #[arg(long)]
        branch: Option<String>,
        /// Repository holding the branch history
        /// (default: the project root, else `.`).
        #[arg(long)]
        source_repo: Option<PathBuf>,
        /// First-parent window cap (1..=100000).
        #[arg(long, default_value_t = 500)]
        max_commits: usize,
    },
}

#[derive(Subcommand)]
enum RunAction {
    /// Start one synchronous validation run at an exact commit:
    /// admission under the configured limits, a detached checkout
    /// materialized and verified, the configured validate
    /// command, and the terminal row spooled and fanned out.
    /// Exit 0 pass, 1 fail (or an append refusal; the row stays
    /// spooled), 75 refused or could-not-run (no row), 2 usage.
    Start {
        /// Exact commit id (or a rev the source repo resolves).
        commit: String,
        /// Wait for the run to finish. Without it, admission
        /// still happens synchronously and a detached
        /// supervisor owns the rest.
        #[arg(long)]
        wait: bool,
        /// Run id to mint (default: generated).
        #[arg(long)]
        run_id: Option<String>,
        /// Cell or profile name carried on the handle.
        #[arg(long)]
        cell: Option<String>,
        /// Repository holding the commit and floor branch
        /// (default: the project root, else `.`).
        #[arg(long)]
        source_repo: Option<PathBuf>,
        /// Observe the existing floor ref without fetching.
        #[arg(long)]
        no_fetch: bool,
    },
    /// Internal detached supervisor (spawned by `run start`
    /// without --wait; not a user verb).
    #[command(hide = true)]
    Supervise {
        /// The admitted run to supervise.
        #[arg(long)]
        run_id: String,
        /// Repository holding the commit and floor branch.
        #[arg(long)]
        source_repo: Option<PathBuf>,
    },
    /// Re-prove one row's admission floor evidence against a
    /// repository: shape and bindings, then git ancestry and
    /// tree proofs. The file holds one row object or one
    /// `run.result` event (its `legacy_row` is judged).
    /// Exit 0 proven, 1 refused by name, 2 cannot read.
    VerifyFloor {
        /// JSON file holding the row or event.
        #[arg(long)]
        file: PathBuf,
        /// Repository holding the commits (default: `.`).
        #[arg(long)]
        source_repo: Option<PathBuf>,
    },
    /// Stop one run: journal the request, let its supervisor
    /// kill the validator group and write could-not-run /
    /// `stop-requested` (no row), escalating to verified kills
    /// only after the grace. Exit 0 the run is terminal (or
    /// already was), 75 refused by name with nothing signaled
    /// (`identity-unproven`, `sweep-owns`, `stop-too-early`),
    /// 2 usage or no such run.
    Stop {
        /// Exact run id to stop.
        run_id: String,
        /// Seconds to wait for the supervisor to stop the run
        /// itself before escalating to verified kills
        /// (0 escalates at once).
        #[arg(long, default_value_t = 600)]
        grace_seconds: u64,
        /// Repository checkout retirement proves against
        /// (default: the project root).
        #[arg(long)]
        source_repo: Option<PathBuf>,
    },
    /// List retained run handles (read-only; liveness is not evaluated).
    List {
        /// Run-handles directory (default: `<state_dir>/runs`).
        #[arg(long)]
        runs_dir: Option<PathBuf>,
    },
    /// Show one run handle by exact run id (read-only).
    Status {
        /// Exact run id to show.
        run_id: String,
        /// Run-handles directory (default: `<state_dir>/runs`).
        #[arg(long)]
        runs_dir: Option<PathBuf>,
    },
    /// Report the host-limits file: consulted path, file
    /// checks, effective values with sources, fallbacks,
    /// charged versus parsed-not-enforced keys, the resolved
    /// state root, the read-only gate count, and sweep
    /// deferral. Exit 0 every check passed, 1 a check failed
    /// (a missing host file errors here and only here), 2 usage.
    Doctor,
    /// Sweep retained runs: terminalize orphans nobody owns and
    /// retire their journaled checkouts, oldest debt first.
    /// Idempotent and safe to run concurrently with itself;
    /// never deletes handles, logs, or results. Exit 0 swept,
    /// 2 usage or cannot read state.
    Sweep {
        /// Report what would happen, writing nothing.
        #[arg(long)]
        dry_run: bool,
        /// Repository worktree removal runs from; a journaled
        /// checkout whose derived source differs is kept, never
        /// removed (default: the project root).
        #[arg(long)]
        source_repo: Option<PathBuf>,
        /// Terminally resolve one row-append-unknown run: after
        /// re-checking the spool/ledger for its row, write
        /// could-not-run (operator assertion that no row will
        /// surface). Independent of a full sweep pass.
        #[arg(long)]
        resolve: Option<String>,
        /// With --resolve: also retire the journaled checkout.
        /// Without it, a present checkout refuses the resolve.
        #[arg(long)]
        discard_checkout: bool,
    },
}

struct Loaded {
    index: Index,
    cursor: Cursor,
    authority: String,
}

/// Flag values after `--config` resolution: explicit flag, then
/// deployment config, then project config, then built-in default.
struct Effective {
    repo: PathBuf,
    source_repo: PathBuf,
    git_ref: String,
    evidence_root: Option<PathBuf>,
    binding_tree_field: String,
    base_fields: Vec<String>,
    fixture_producers: Vec<String>,
    evidence_head_field: String,
    index: Option<PathBuf>,
    counted_repos: Option<BTreeSet<String>>,
    json: bool,
}

/// Load whichever config files `--config` and discovery select.
///
/// An explicit `--config` names exactly one file (TOML project config
/// or JSON deployment config, by extension) and suppresses discovery;
/// without it, a project config is discovered under the working
/// directory, as the Python loader does.
fn load_configs(cli: &Cli) -> Result<(DeploymentConfig, Option<ProjectConfig>), String> {
    match &cli.config {
        Some(path) => match path.extension().and_then(|ext| ext.to_str()) {
            Some("toml") => Ok((
                DeploymentConfig::default(),
                Some(ProjectConfig::load(path)?),
            )),
            Some("json") => Ok((DeploymentConfig::load(path)?, None)),
            _ => Err(format!(
                "config {}: expected a .toml project config or a .json deployment config",
                path.display()
            )),
        },
        None => {
            let project = match ProjectConfig::discover(&PathBuf::from(".")) {
                Some(path) => Some(ProjectConfig::load(&path)?),
                None => None,
            };
            Ok((DeploymentConfig::default(), project))
        }
    }
}

fn effective(cli: &Cli) -> Result<Effective, String> {
    let (config, project) = load_configs(cli)?;
    let project_repo = project.as_ref().and_then(|project| {
        if project.ledger_dir_explicit {
            Some(project.ledger_dir.clone())
        } else {
            None
        }
    });
    // A loaded project config brings the Python allow-list with it
    // (possibly empty: no repository-naming row counts); without one,
    // the deployment reader counts every repository, as before.
    let counted_repos = project
        .as_ref()
        .filter(|project| project.loaded)
        .map(|project| project.counted_repo_set());
    let repo = cli
        .repo
        .clone()
        .or_else(|| config.repo.map(PathBuf::from))
        .or(project_repo)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_REPO));
    // Branch history lives in the source repository, which is
    // the project root when a project config was loaded; the
    // ledger location may be a different checkout entirely.
    let source_repo = project
        .as_ref()
        .map(|project| project.root.clone())
        .unwrap_or_else(|| PathBuf::from("."));
    let git_ref = cli
        .git_ref
        .clone()
        .or(config.git_ref)
        .unwrap_or_else(|| DEFAULT_GIT_REF.to_owned());
    let evidence_root = cli
        .evidence_root
        .clone()
        .or_else(|| config.evidence_root.map(PathBuf::from))
        .or_else(|| {
            project
                .as_ref()
                .and_then(|project| project.evidence_root.clone())
        });
    let binding_tree_field = cli
        .binding_tree_field
        .clone()
        .or(config.binding_tree_field)
        .unwrap_or_else(|| DEFAULT_BINDING_TREE_FIELD.to_owned());
    let base_fields = if cli.base_field.is_empty() {
        config.base_fields
    } else {
        cli.base_field.clone()
    };
    let fixture_producers = if cli.fixture_producer.is_empty() {
        config.fixture_producers
    } else {
        cli.fixture_producer.clone()
    };
    let evidence_head_field = cli
        .evidence_head_field
        .clone()
        .or(config.evidence_head_field)
        .unwrap_or_else(|| DEFAULT_EVIDENCE_HEAD_FIELD.to_owned());
    let index = cli
        .index
        .clone()
        .or_else(|| config.index.map(PathBuf::from));
    Ok(Effective {
        repo,
        source_repo,
        git_ref,
        evidence_root,
        binding_tree_field,
        base_fields,
        fixture_producers,
        evidence_head_field,
        index,
        counted_repos,
        json: cli.json,
    })
}

fn run_history(eff: &Effective, loaded: &Loaded, action: &HistoryAction) -> ! {
    let (branch_arg, source_arg, max_commits) = match action {
        HistoryAction::NewestGreen {
            branch,
            source_repo,
            max_commits,
        }
        | HistoryAction::FirstBad {
            branch,
            source_repo,
            max_commits,
            ..
        } => (branch, source_repo, *max_commits),
    };
    let source_repo = source_arg
        .clone()
        .unwrap_or_else(|| eff.source_repo.clone());
    // The branch default is the SOURCE repository's default
    // branch, never the ledger's read ref: a pinned commit or a
    // detached ledger HEAD must not silently change (or break)
    // which branch history answers about.
    let branch = match branch_arg.clone() {
        Some(branch) => branch,
        None => match history::default_branch_ref_with_note(&source_repo) {
            Ok((branch, note)) => {
                if let Some(note) = note {
                    eprintln!("local-ci-hub: note: {note}");
                }
                branch
            }
            Err(error) => {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
        },
    };
    if let HistoryAction::FirstBad { cell, .. } = action {
        if let Err(error) = history::validate_cell_query(cell) {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    }
    let rows = match loaded.index.all_rows() {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    let commits = match history::first_parent_history(&source_repo, &branch, max_commits) {
        Ok(commits) => commits,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    fn dash(value: &Option<String>) -> &str {
        value.as_deref().unwrap_or("-")
    }
    match action {
        HistoryAction::NewestGreen { .. } => {
            let report = history::newest_green(&rows, &commits, &branch, &policy(eff));
            if eff.json {
                println!(
                    "{}",
                    serde_json::to_string(&report).expect("report serializes")
                );
            } else {
                println!(
                    "NEWEST-GREEN {} branch={} tip={} green={} commits-after={} recorded={} full-green={} failed={} not-evaluated: {}",
                    report.verdict,
                    report.branch,
                    dash(&report.branch_tip),
                    dash(&report.green_sha),
                    report.commits_after_green.map_or("-".to_owned(), |n| n.to_string()),
                    report.recorded_commits_in_range,
                    report.full_green_commits_in_range,
                    report.failed_commits_in_range,
                    report.not_evaluated.join(",")
                );
            }
            std::process::exit(report.exit_code());
        }
        HistoryAction::FirstBad { cell, .. } => {
            let report = history::first_bad(&rows, &commits, &branch, cell, &policy(eff));
            if eff.json {
                println!(
                    "{}",
                    serde_json::to_string(&report).expect("report serializes")
                );
            } else {
                println!(
                    "FIRST-BAD {} branch={} cell={} first-bad={} last-good={} between={} mixed={} bisect-probe={} tip-recorded={} unrecorded={} persists-across-gap={} hint={:?} not-evaluated: {}",
                    report.verdict,
                    report.branch,
                    report.query,
                    dash(&report.first_bad_sha),
                    dash(&report.last_good_sha),
                    report.commits_between,
                    report.first_bad_commit_has_mixed_outcomes,
                    dash(&report.bisect_probe),
                    report.branch_tip_recorded,
                    report.unrecorded_commits_in_window,
                    report.blame_assumes_persistence_across_gap,
                    report.hint.unwrap_or("-"),
                    report.not_evaluated.join(",")
                );
                for identity in &report.matched_identities {
                    println!("matched: {identity}");
                }
            }
            std::process::exit(report.exit_code());
        }
    }
}

enum RunEntry {
    Handle {
        file: String,
        handle: Box<RunHandle>,
    },
    Unreadable {
        file: String,
        error: String,
    },
}

fn read_run_entries(dir: &Path) -> Result<Vec<RunEntry>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let read_dir = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read run-handles directory {}: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|e| format!("cannot list run handles: {e}"))?;
        let path = entry.path();
        // Engine sidecars (`*.engine.json`) are private run-engine
        // state, not handles; the listing stays handle-only.
        if path.extension().and_then(|ext| ext.to_str()) == Some("json")
            && !path.to_string_lossy().ends_with(".engine.json")
        {
            paths.push(path);
        }
    }
    paths.sort();
    let mut handles: Vec<RunEntry> = Vec::new();
    let mut unreadable: Vec<RunEntry> = Vec::new();
    // A handle is a few hundred bytes; anything larger, linked,
    // or not a plain file is reported unreadable. The open below
    // is no-follow and nonblocking, so a symlink or FIFO swapped
    // in after listing can neither escape the dir nor hang us.
    const MAX_RUN_HANDLE_BYTES: u64 = 1_048_576;
    for path in paths {
        let file = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let read_capped = || -> Result<String, String> {
            use std::io::Read;
            // Probe with O_PATH first (opens no device and
            // cannot block), judge that descriptor's metadata,
            // then open for reading no-follow/nonblocking and
            // judge the read handle again: a path swapped for a
            // FIFO or symlink at any point can neither hang the
            // listing nor escape the directory.
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                let mut probe_options = std::fs::OpenOptions::new();
                probe_options
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC);
                match probe_options.open(&path) {
                    Ok(probe) => {
                        let is_file = probe
                            .metadata()
                            .map(|metadata| metadata.file_type().is_file())
                            .unwrap_or(false);
                        if !is_file {
                            return Err("not a regular file".to_owned());
                        }
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
            }
            let handle = match options.open(&path) {
                Ok(handle) => handle,
                Err(error) => {
                    let linked = std::fs::symlink_metadata(&path)
                        .map(|metadata| !metadata.file_type().is_file())
                        .unwrap_or(false);
                    return Err(if linked {
                        "not a regular file".to_owned()
                    } else {
                        error.to_string()
                    });
                }
            };
            let metadata = handle.metadata().map_err(|e| e.to_string())?;
            if !metadata.file_type().is_file() {
                return Err("not a regular file".to_owned());
            }
            if metadata.len() > MAX_RUN_HANDLE_BYTES {
                return Err(format!("handle file exceeds {MAX_RUN_HANDLE_BYTES} bytes"));
            }
            let mut bytes = Vec::new();
            handle
                .take(MAX_RUN_HANDLE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() as u64 > MAX_RUN_HANDLE_BYTES {
                return Err(format!("handle file exceeds {MAX_RUN_HANDLE_BYTES} bytes"));
            }
            String::from_utf8(bytes).map_err(|e| e.to_string())
        };
        let parsed = read_capped().and_then(|text| {
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| e.to_string())?;
            if value.get("schema").and_then(serde_json::Value::as_str)
                != Some("local-ci-hub/run/v1")
            {
                return Err("unexpected schema (want local-ci-hub/run/v1)".to_owned());
            }
            serde_json::from_value::<RunHandle>(value).map_err(|e| e.to_string())
        });
        match parsed {
            Ok(handle) => handles.push(RunEntry::Handle {
                file,
                handle: Box::new(handle),
            }),
            Err(error) => unreadable.push(RunEntry::Unreadable { file, error }),
        }
    }
    handles.sort_by(|a, b| {
        let key = |entry: &RunEntry| match entry {
            RunEntry::Handle { handle, .. } => (handle.started_at.clone(), handle.run_id.clone()),
            RunEntry::Unreadable { .. } => (None, String::new()),
        };
        key(b).cmp(&key(a))
    });
    handles.extend(unreadable);
    Ok(handles)
}

fn run_run(cli: &Cli, action: &RunAction, mode: &SupervisorExe) -> ! {
    match action {
        RunAction::Start {
            commit,
            wait,
            run_id,
            cell,
            source_repo,
            no_fetch,
        } => run_start(
            cli,
            commit,
            *wait,
            run_id,
            cell,
            source_repo,
            *no_fetch,
            mode,
        ),
        RunAction::Supervise {
            run_id,
            source_repo,
        } => run_supervise(cli, run_id, source_repo),
        RunAction::VerifyFloor { file, source_repo } => run_verify_floor(file, source_repo),
        RunAction::Stop {
            run_id,
            grace_seconds,
            source_repo,
        } => run_stop(cli, run_id, *grace_seconds, source_repo),
        RunAction::Doctor => run_doctor(cli),
        RunAction::Sweep {
            dry_run,
            source_repo,
            resolve,
            discard_checkout,
        } => run_sweep(cli, *dry_run, source_repo, resolve, *discard_checkout),
        RunAction::List { .. } | RunAction::Status { .. } => {}
    }
    let explicit = match action {
        RunAction::List { runs_dir } | RunAction::Status { runs_dir, .. } => runs_dir.clone(),
        RunAction::Start { .. }
        | RunAction::Supervise { .. }
        | RunAction::VerifyFloor { .. }
        | RunAction::Stop { .. }
        | RunAction::Doctor
        | RunAction::Sweep { .. } => {
            unreachable!()
        }
    };
    let runs_dir = match explicit {
        Some(dir) => dir,
        None => match load_configs(cli) {
            Ok((_deployment, project)) => project
                .unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")))
                .state_dir
                .join("runs"),
            Err(error) => {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
        },
    };
    // Hold the admission lock across the whole listing so a
    // liveness probe cannot land between a start creating a
    // claim/life lock file and locking it.
    let probe = crate::run_engine::lock_liveness_probe(&runs_dir);
    let entries = match read_run_entries(&runs_dir) {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    let entry_json = |entry: &RunEntry| match entry {
        RunEntry::Handle { file, handle } => serde_json::json!({
            "file": file,
            "handle": handle,
            "liveness": if Path::new(file).file_stem().and_then(|n| n.to_str()) == Some(handle.run_id.as_str()) {
                crate::run_engine::liveness(&runs_dir, handle, &probe)
            } else {
                "invalid"
            },
            "needs_operator": Path::new(file).file_stem().and_then(|n| n.to_str()) == Some(handle.run_id.as_str())
                && crate::run_engine::needs_operator(&runs_dir, handle),
        }),
        RunEntry::Unreadable { file, error } => serde_json::json!({
            "file": file,
            "error": error,
        }),
    };
    match action {
        RunAction::List { .. } => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "schema_version": 1,
                        "runs_dir": runs_dir.display().to_string(),
                        "runs": entries.iter().map(entry_json).collect::<Vec<_>>(),
                    })
                );
            } else {
                for entry in &entries {
                    match entry {
                        RunEntry::Handle { file, handle } => println!(
                            "{} state={} commit={} cell={} started={} outcome={} exit={} cleanup={} liveness={} needs-operator={}",
                            handle.run_id,
                            serde_json::to_value(handle.state)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                            handle.commit,
                            if handle.cell.is_empty() { "-" } else { &handle.cell },
                            handle.started_at.as_deref().unwrap_or("-"),
                            handle.outcome.as_deref().unwrap_or("-"),
                            handle.exit_code.map_or("-".to_owned(), |n| n.to_string()),
                            serde_json::to_value(handle.cleanup)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                            if Path::new(file).file_stem().and_then(|n| n.to_str())
                                == Some(handle.run_id.as_str())
                            {
                                crate::run_engine::liveness(&runs_dir, handle, &probe)
                            } else {
                                "invalid"
                            },
                            Path::new(file).file_stem().and_then(|n| n.to_str())
                                == Some(handle.run_id.as_str())
                                && crate::run_engine::needs_operator(&runs_dir, handle),
                        ),
                        RunEntry::Unreadable { file, error } => {
                            println!("UNREADABLE {file}: {error}")
                        }
                    }
                }
            }
            std::process::exit(0);
        }
        RunAction::Start { .. }
        | RunAction::Supervise { .. }
        | RunAction::VerifyFloor { .. }
        | RunAction::Stop { .. }
        | RunAction::Doctor
        | RunAction::Sweep { .. } => {
            unreachable!()
        }
        RunAction::Status { run_id, .. } => {
            let found: Vec<&RunEntry> = entries
                .iter()
                .filter(|entry| {
                    matches!(entry, RunEntry::Handle { handle, .. } if handle.run_id == *run_id)
                })
                .collect();
            if found.len() > 1 {
                let files: Vec<&str> = found
                    .iter()
                    .map(|entry| match entry {
                        RunEntry::Handle { file, .. } => file.as_str(),
                        RunEntry::Unreadable { file, .. } => file.as_str(),
                    })
                    .collect();
                if cli.json {
                    println!(
                        "{}",
                        serde_json::json!({
                        "schema_version": 1,
                        "found": false,
                        "run_id": run_id,
                        "duplicate_files": files,
                        "runs_dir": runs_dir.display().to_string(),
                        })
                    );
                } else {
                    eprintln!(
                        "local-ci-hub: duplicate run handle {run_id} in {} ({})",
                        runs_dir.display(),
                        files.join(", ")
                    );
                }
                std::process::exit(2);
            }
            match found.into_iter().next() {
                Some(entry) => {
                    let unreadable: Vec<serde_json::Value> = entries
                        .iter()
                        .filter(|entry| matches!(entry, RunEntry::Unreadable { .. }))
                        .map(entry_json)
                        .collect();
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::json!({
                            "schema_version": 1,
                            "found": true,
                            "run": entry_json(entry),
                            "unreadable": unreadable,
                                })
                        );
                    } else if let RunEntry::Handle { file, handle } = entry {
                        println!(
                            "{} state={} commit={} cell={} started={} outcome={} exit={} cleanup={} host-limits={} file={} liveness={} needs-operator={}",
                            handle.run_id,
                            serde_json::to_value(handle.state)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                            handle.commit,
                            if handle.cell.is_empty() { "-" } else { &handle.cell },
                            handle.started_at.as_deref().unwrap_or("-"),
                            handle.outcome.as_deref().unwrap_or("-"),
                            handle.exit_code.map_or("-".to_owned(), |n| n.to_string()),
                            serde_json::to_value(handle.cleanup)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                            handle.host_limits_path.as_deref().unwrap_or("-"),
                            file,
                            if Path::new(file).file_stem().and_then(|n| n.to_str())
                                == Some(handle.run_id.as_str())
                            {
                                crate::run_engine::liveness(&runs_dir, handle, &probe)
                            } else {
                                "invalid"
                            },
                            Path::new(file).file_stem().and_then(|n| n.to_str())
                                == Some(handle.run_id.as_str())
                                && crate::run_engine::needs_operator(&runs_dir, handle),
                        );
                        for entry in &entries {
                            if let RunEntry::Unreadable { file, error } = entry {
                                eprintln!("local-ci-hub: UNREADABLE {file}: {error}");
                            }
                        }
                    }
                    std::process::exit(0);
                }
                None => {
                    let unreadable: Vec<serde_json::Value> = entries
                        .iter()
                        .filter(|entry| matches!(entry, RunEntry::Unreadable { .. }))
                        .map(entry_json)
                        .collect();
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::json!({
                            "schema_version": 1,
                            "found": false,
                            "run_id": run_id,
                            "runs_dir": runs_dir.display().to_string(),
                            "unreadable": unreadable,
                                })
                        );
                    } else {
                        eprintln!(
                            "local-ci-hub: no run handle {run_id} in {}",
                            runs_dir.display()
                        );
                        for entry in &entries {
                            if let RunEntry::Unreadable { file, error } = entry {
                                eprintln!("local-ci-hub: UNREADABLE {file}: {error}");
                            }
                        }
                    }
                    std::process::exit(2);
                }
            }
        }
    }
}

fn refusal_exit(refusal: &Refusal) -> ! {
    eprintln!("local-ci-hub: refused: {refusal}");
    std::process::exit(1);
}

fn load(eff: &Effective) -> Result<Loaded, String> {
    load_indexed(eff, false)
}

/// Load with an ephemeral index even when `--index` names a
/// file: history verbs are read-only and must never create,
/// append to, refold into, or delete a persistent index.
fn load_ephemeral(eff: &Effective) -> Result<Loaded, String> {
    load_indexed(eff, true)
}

fn load_indexed(eff: &Effective, ephemeral_index: bool) -> Result<Loaded, String> {
    let authority = "git-lcd".to_owned();
    let mut store = GitStore::new(
        authority.clone(),
        Role::Record,
        eff.repo.clone(),
        &eff.git_ref,
    );
    if let Some(root) = &eff.evidence_root {
        store = store.with_evidence_root(root.clone());
    }
    let workspace_root = eff.repo.display().to_string();
    let mut index = match (&eff.index, ephemeral_index) {
        (Some(path), false) => {
            Index::open(path, &authority, &workspace_root).map_err(|e| format!("{e}"))?
        }
        _ => Index::in_memory(&authority, &workspace_root).map_err(|e| format!("{e}"))?,
    };
    let start = index.cursor().map_err(|e| format!("{e}"))?;
    let config = ExpandConfig {
        binding_tree_field: eff.binding_tree_field.clone(),
    };
    let fixture_producers: BTreeSet<String> = eff.fixture_producers.iter().cloned().collect();
    let mut filtered_fixtures: usize = 0;
    let mut cursor = start;
    // Tail the authority page by page, admitting each page to the index
    // as it arrives (one page in memory at a time), then refold once.
    // Pages are expanded and envelope-checked before admission, so
    // refusals surface before their page is stored.
    loop {
        let page = store
            .read_from(&cursor, ReadLimits::default())
            .map_err(|e| format!("{e}"))?;
        if let Some(reason) = page.cursor_reset {
            eprintln!("local-ci-hub: cursor_reset {}", reason.as_wire());
        }
        let mut expanded = Vec::with_capacity(page.events.len());
        for shard_event in &page.events {
            let event = match &eff.evidence_root {
                Some(root) => {
                    expand_line_with(&shard_event.line, &FileEvidence::new(root.clone()), &config)
                }
                None => expand_line_with(&shard_event.line, &NoEvidence, &config),
            }
            .map_err(|r| format!("{r}"))?;
            expanded.push(event);
        }
        let mut unioned = union(expanded).map_err(|r| format!("{r}"))?;
        if !fixture_producers.is_empty() {
            let before = unioned.len();
            unioned.retain(|event| !is_fixture_event(event, &fixture_producers));
            filtered_fixtures += before - unioned.len();
        }
        if let Err(refusal) = check_events(&unioned) {
            refusal_exit(&refusal);
        }
        let next_cursor = page.next_cursor.clone();
        index
            .append_batch(&unioned, &next_cursor)
            .map_err(|e| format!("{e}"))?;
        cursor = next_cursor;
        if !page.more {
            break;
        }
    }
    if filtered_fixtures > 0 {
        eprintln!("local-ci-hub: filtered {filtered_fixtures} fixture events");
    }
    if index.needs_refold().map_err(|e| format!("{e}"))? {
        index.refold().map_err(|e| format!("{e}"))?;
    }
    Ok(Loaded {
        index,
        cursor,
        authority,
    })
}

/// Load expanded `run.result` envelopes straight from the read
/// authority (no index): commit-verdict labels judge envelopes, not
/// folded rows, exactly as the authority's tool scans ledger lines.
fn load_result_envelopes(eff: &Effective) -> Result<Vec<PyValue>, String> {
    let authority = "git-lcd".to_owned();
    let mut store = GitStore::new(authority, Role::Record, eff.repo.clone(), &eff.git_ref);
    if let Some(root) = &eff.evidence_root {
        store = store.with_evidence_root(root.clone());
    }
    let config = ExpandConfig {
        binding_tree_field: eff.binding_tree_field.clone(),
    };
    let mut cursor = Cursor {
        authority: "git-lcd".to_owned(),
        head: String::new(),
        shards: std::collections::BTreeMap::new(),
    };
    let mut envelopes: Vec<PyValue> = Vec::new();
    loop {
        let page = store
            .read_from(&cursor, ReadLimits::default())
            .map_err(|e| format!("{e}"))?;
        for shard_event in &page.events {
            let event = match &eff.evidence_root {
                Some(root) => {
                    expand_line_with(&shard_event.line, &FileEvidence::new(root.clone()), &config)
                }
                None => expand_line_with(&shard_event.line, &NoEvidence, &config),
            }
            .map_err(|r| format!("{r}"))?;
            if event.get("event_type").and_then(PyValue::as_str) == Some("run.result") {
                envelopes.push(event.value.clone());
            }
        }
        cursor = page.next_cursor.clone();
        if !page.more {
            break;
        }
    }
    Ok(envelopes)
}

/// Print scope-aware verdict labels for the queried commit ids and
/// exit with the worst verdict's code. Runs on raw envelopes, so it
/// never touches the index.
fn run_commit_verdict(eff: &Effective, commits: &[String]) -> ! {
    let envelopes = match load_result_envelopes(eff) {
        Ok(envelopes) => envelopes,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    let mut worst = crate::commit_verdict::CommitVerdict::Pass;
    for id in commits {
        let rows: Vec<PyValue> = envelopes
            .iter()
            .filter(|row| {
                matches!(row.get("commit"), Some(PyValue::Str(stored))
                    if stored.starts_with(id.as_str()) || id.starts_with(stored.as_str()))
            })
            .cloned()
            .collect();
        let verdict = crate::commit_verdict::classify(&rows);
        if verdict.rank() > worst.rank() {
            worst = verdict;
        }
        if rows.is_empty() {
            println!("{:<16} {}", verdict.label(), id);
        } else {
            println!(
                "{:<16} {} {}",
                verdict.label(),
                id,
                crate::commit_verdict::detail(&rows)
            );
        }
    }
    std::process::exit(worst.exit_code());
}

/// Run one metrics verb and exit. Configuration comes from the
/// explicit `--config` TOML file or discovery, exactly as the read
/// side loads it; only the config root's line order is new: primary
/// line first (exit 2 when its inputs are unreadable), then any
/// mirror line (same landing branch measured on the primary repo's
/// `main`), then each further configured line as its own block (a
/// line's missing checkout or unreadable inputs print a no_result
/// line and never fail the run).
fn run_green_time(
    cli: &Cli,
    repo: &Option<String>,
    since: &Option<String>,
    workflow: &[String],
    trend: &Option<String>,
    append_log: &Option<Option<PathBuf>>,
) -> ! {
    use crate::green_hours as gh;
    let project = match load_configs(cli) {
        Ok((_deployment, project)) => {
            project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")))
        }
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    let mut inputs = project.green_time.clone();
    // Deployment keys still steer the ledger corroboration reader.
    if let Some(root) = &cli.evidence_root {
        inputs.evidence_root = Some(root.clone());
    }
    if let Some(repo) = repo {
        inputs.repo = repo.clone();
    }
    let workflows: Option<&[String]> = if workflow.is_empty() {
        None
    } else {
        Some(workflow)
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    if let Some(bucket) = trend {
        if bucket != "day" && bucket != "week" {
            eprintln!("local-ci-hub: unknown --trend {bucket:?} (want day or week)");
            std::process::exit(2);
        }
        match gh::green_time_trend(&inputs, since.as_deref(), workflows, bucket, now) {
            Ok(result) => {
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&result).unwrap_or_default()
                    );
                } else {
                    println!("{}", gh::render_green_time_trend(&result));
                }
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
        }
    }
    let mut result = match gh::green_time(&inputs, since.as_deref(), workflows, now) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    if let Some(path_arg) = append_log {
        if let Ok(path) = gh::append_green_time_log(&inputs, &result, path_arg.as_deref(), now) {
            result.insert(
                "appended_log".into(),
                serde_json::json!(path.display().to_string()),
            );
        }
    }
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
    } else {
        println!("{}", gh::render_green_time(&result));
    }
    std::process::exit(0);
}

fn run_metrics(cli: &Cli, action: &MetricsAction) -> ! {
    use crate::green_hours as gh;
    if let MetricsAction::GreenTime {
        repo,
        since,
        workflow,
        trend,
        append_log,
    } = action
    {
        run_green_time(cli, repo, since, workflow, trend, append_log);
    }
    let MetricsAction::GreenHours {
        from,
        to,
        rule,
        runs_dir,
        artifacts_dir,
        push_records,
        classifications,
    } = action
    else {
        unreachable!("green-time handled by the caller")
    };
    let project = match load_configs(cli) {
        Ok((_deployment, project)) => {
            project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")))
        }
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    let mut config = project.metrics.clone();
    if let Some(value) = runs_dir {
        config.runs_dir = value.clone();
    }
    if let Some(value) = artifacts_dir {
        config.artifacts_dir = value.clone();
    }
    if push_records.is_some() {
        config.push_records = push_records.clone();
    }
    if classifications.is_some() {
        config.classifications = classifications.clone();
    }
    if let Some(rule) = rule {
        config.rule = match rule.as_str() {
            "commit-state" => gh::Rule::CommitState,
            "tip-at-finish" => gh::Rule::TipAtFinish,
            other => {
                eprintln!(
                    "local-ci-hub: unknown --rule {other:?} (want commit-state or tip-at-finish)"
                );
                std::process::exit(2);
            }
        };
    }
    let (Some(start), Some(end)) = (
        gh::parse_time_micros(Some(from)),
        gh::parse_time_micros(Some(to)),
    ) else {
        eprintln!("state=no_result\nsummary=bad window");
        std::process::exit(2);
    };
    if end <= start {
        eprintln!("state=no_result\nsummary=bad window");
        std::process::exit(2);
    }
    let mut results: Vec<gh::MeasureResult> = Vec::new();
    for (index, line) in config.lines.iter().enumerate() {
        if index > 0 && !line.repo.is_dir() {
            println!(
                "main-green-hours kind={}: no_result (checkout {} is absent)",
                line.kind,
                line.repo.display()
            );
            continue;
        }
        match gh::measure(&config, line, &config.remote, start, end) {
            Ok(result) => {
                println!("{}", gh::render(&result, &config, start, end));
                results.push(result);
            }
            Err(error) => {
                if index == 0 {
                    eprintln!("state=no_result\nsummary={error}");
                    std::process::exit(2);
                }
                println!("main-green-hours kind={}: no_result ({error})", line.kind);
            }
        }
    }
    // The typed daily aggregate covers the primary line only;
    // emission failures never fail the measurement.
    if let (Some(spool), Some(primary)) = (&config.daily_spool, results.first()) {
        let _ = gh::append_daily_aggregate(spool, &config.team, primary, end);
    }
    std::process::exit(0);
}

/// Build the configured fan-out (default: one local store at the
/// repo root) plus the spool directory and publish settings.
fn build_writers(
    deployment: &DeploymentConfig,
    project: &ProjectConfig,
    repo_default: &Path,
) -> Result<
    (
        crate::store::FanOut,
        PathBuf,
        Option<crate::publish::PublishConfig>,
    ),
    String,
> {
    use crate::store::{FanOut, GitStore, LocalStore, MemoryStore, Role, Store, WireStore};
    let role_of = |name: &str| match name {
        "publish" => Role::Publish,
        "local" => Role::Local,
        _ => Role::Record,
    };
    let spool_dir = deployment
        .spool_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| project.state_dir.join("spool"));
    let mut stores: Vec<Box<dyn Store>> = Vec::new();
    if deployment.stores.is_empty() {
        stores.push(Box::new(
            LocalStore::open("local", Role::Local, repo_default.to_path_buf())
                .map_err(|e| format!("{e}"))?,
        ));
    } else {
        for config in &deployment.stores {
            let role = role_of(&config.role);
            let evidence = config.evidence_root.clone().map(PathBuf::from);
            let store: Box<dyn Store> = match config.kind.as_str() {
                "memory" => Box::new(MemoryStore::new(config.id.clone(), role)),
                "local" => {
                    let mut store = LocalStore::open(
                        config.id.clone(),
                        role,
                        PathBuf::from(config.root.clone().unwrap_or_default()),
                    )
                    .map_err(|e| format!("{e}"))?;
                    if let Some(root) = evidence {
                        store = store.with_evidence_root(root);
                    }
                    Box::new(store)
                }
                "git" => {
                    let mut store = GitStore::new(
                        config.id.clone(),
                        role,
                        PathBuf::from(config.repo.clone().unwrap_or_default()),
                        "HEAD",
                    );
                    if let Some(root) = evidence {
                        store = store.with_evidence_root(root);
                    }
                    Box::new(store)
                }
                "wire" => Box::new(
                    WireStore::spawn(
                        config.id.clone(),
                        role,
                        config.command.as_deref().unwrap_or(&[]),
                    )
                    .map_err(|e| format!("{e}"))?,
                ),
                other => return Err(format!("unknown store kind {other:?}")),
            };
            stores.push(store);
        }
    }
    let authority = deployment
        .read_authority
        .clone()
        .unwrap_or_else(|| stores[0].connector_id().to_owned());
    let publish = publish_settings(deployment, &spool_dir, repo_default);
    Ok((FanOut::new(stores, authority), spool_dir, publish))
}

/// Publish settings alone (no store construction, no plugin spawn):
/// publishing must never need the plugins.
fn publish_settings(
    deployment: &DeploymentConfig,
    spool_dir: &Path,
    repo_default: &Path,
) -> Option<crate::publish::PublishConfig> {
    deployment.publish.as_ref().map(|p| {
        let mut config = crate::publish::PublishConfig {
            repo: PathBuf::from(&p.checkout),
            spool_dir: spool_dir.to_path_buf(),
            source_root: Some(repo_default.to_path_buf()),
            identity_name: p.identity_name.clone(),
            identity_email: p.identity_email.clone(),
            attribution: p.attribution.clone(),
            ..Default::default()
        };
        if let Some(remote) = &p.remote {
            config.remote = remote.clone();
        }
        if let Some(branch) = &p.branch {
            config.branch = branch.clone();
        }
        if let Some(attempts) = p.attempts {
            config.attempts = attempts as usize;
        }
        if let Some(lock_wait_seconds) = p.lock_wait_seconds {
            config.lock_wait = std::time::Duration::from_secs(lock_wait_seconds);
        }
        if let Some(writer) = &p.writer {
            config.transport = crate::publish::Transport::SerializedWriter(writer.clone());
        }
        config
    })
}

/// Spool dir + publish settings without building any store.
fn build_publish_only(
    deployment: &DeploymentConfig,
    project: &ProjectConfig,
    repo_default: &Path,
) -> Result<(PathBuf, Option<crate::publish::PublishConfig>), String> {
    let spool_dir = deployment
        .spool_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| project.state_dir.join("spool"));
    let publish = publish_settings(deployment, &spool_dir, repo_default);
    Ok((spool_dir, publish))
}

/// `ledger append`: spool first (never lost), then fan out.
fn run_append(cli: &Cli, file: &Option<PathBuf>) -> ! {
    use std::io::Read;
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let text = match file {
        Some(path) if path.as_os_str() != "-" => std::fs::read_to_string(path)
            .unwrap_or_else(|e| fail(format!("cannot read {}: {e}", path.display()))),
        _ => {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .unwrap_or_else(|e| fail(format!("cannot read stdin: {e}")));
            buf
        }
    };
    let mut events: Vec<crate::event::RawEvent> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match crate::event::parse_line(line) {
            Ok(event) => events.push(event),
            Err(error) => fail(format!("{error}")),
        }
    }
    if events.is_empty() {
        fail("refusing to spool an empty batch".to_owned());
    }
    let (deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let repo_default = cli
        .repo
        .clone()
        .or_else(|| deployment.repo.clone().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    match spool_and_fanout(&deployment, &project, &repo_default, &events) {
        Ok(any_refused) => std::process::exit(if any_refused { 1 } else { 0 }),
        Err(error) => fail(error),
    }
}

/// Spool first (never lost), then fan out to the configured
/// writers, printing one ack object per line. Shared by
/// `ledger append` and the run engine's terminal row, so both
/// write through exactly one path. `Ok(true)` means a connector
/// refused something (the batch stays spooled).
fn spool_and_fanout(
    deployment: &DeploymentConfig,
    project: &ProjectConfig,
    repo_default: &Path,
    events: &[crate::event::RawEvent],
) -> Result<bool, String> {
    // Spool BEFORE building any writer: a failing or hung plugin
    // must never cost the batch ("spool first, never lost").
    let spool_dir = deployment
        .spool_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| project.state_dir.join("spool"));
    let spooled_paths =
        crate::publish::spool(&spool_dir, events).map_err(|error| format!("{error}"))?;
    let (mut fanout, _spool, _publish) = build_writers(deployment, project, repo_default)?;
    let batch: Vec<crate::store::BatchLine> = events
        .iter()
        .map(|event| crate::store::BatchLine {
            event_id: event.get_str("event_id").unwrap_or("").to_owned(),
            line: crate::pyjson::dumps_sorted(&event.value),
        })
        .collect();
    let mut any_refused = false;
    for (connector, result) in fanout.append_all(&batch) {
        match result {
            Ok(acks) => {
                for ack in acks {
                    let (status, class, message) = match &ack.status {
                        crate::store::AckStatus::Stored => ("stored", None, None),
                        crate::store::AckStatus::Duplicate => ("duplicate", None, None),
                        crate::store::AckStatus::Refused { class, message } => {
                            any_refused = true;
                            ("refused", Some(class.as_wire()), Some(message.as_str()))
                        }
                    };
                    println!(
                        "{}",
                        serde_json::json!({
                            "connector": connector,
                            "event_id": ack.event_id,
                            "status": status,
                            "class": class,
                            "message": message,
                        })
                    );
                }
            }
            Err(error) => {
                any_refused = true;
                println!(
                    "{}",
                    serde_json::json!({
                        "connector": connector,
                        "status": "refused",
                        "class": error.class.as_wire(),
                        "message": error.message,
                    })
                );
            }
        }
    }
    for path in &spooled_paths {
        eprintln!("spooled: {}", path.display());
    }
    Ok(any_refused)
}

/// Print one run report as JSON and exit with its code. A
/// closed stdout (a capturing caller that already went away)
/// must not panic the exit path: the code still carries the
/// verdict.
fn print_run_report(report: crate::run_engine::RunReport) -> ! {
    use std::io::Write;
    let line = serde_json::json!({
        "run_id": report.run_id,
        "state": report.state,
        "row_written": report.row_written,
        "reason": report.reason,
        "checkout": report.checkout.map(|p| p.display().to_string()),
        "log": report.log.display().to_string(),
        "exit_code": report.exit_code,
    });
    let _ = writeln!(std::io::stdout().lock(), "{line}");
    std::process::exit(report.exit_code);
}

/// `run start`: admission is synchronous in this process;
/// supervision then runs here (`--wait`) or in a detached
/// supervisor process (see `run supervise`) that inherits
/// the life lock.
#[allow(clippy::too_many_arguments)]
fn run_start(
    cli: &Cli,
    commit: &str,
    wait: bool,
    run_id: &Option<String>,
    cell: &Option<String>,
    source_repo: &Option<PathBuf>,
    no_fetch: bool,
    mode: &SupervisorExe,
) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let (deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let repo_default = cli
        .repo
        .clone()
        .or_else(|| deployment.repo.clone().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let request = crate::run_engine::RunRequest {
        source_repo: source_repo.clone().unwrap_or_else(|| project.root.clone()),
        commit: commit.to_owned(),
        run_id: run_id.clone(),
        cell: cell.clone().unwrap_or_default(),
        fetch_floor: if no_fetch { Some(false) } else { None },
    };
    if !wait {
        let admitted = match crate::run_engine::admit(&project, &request) {
            Ok(crate::run_engine::AdmitOutcome::Finished(report)) => print_run_report(report),
            Ok(crate::run_engine::AdmitOutcome::Admitted(admitted)) => *admitted,
            Err(error) => fail(error),
        };
        match spawn_supervisor(cli, &admitted, mode) {
            Ok((mut child, ready_read)) => {
                // Condition-based handshake (ready byte or
                // EOF) with a generous backstop only, so a
                // wedged supervisor cannot hold the admission
                // locks — and this caller — forever.
                match poll_ready_line(&ready_read, std::time::Duration::from_secs(600)) {
                    ReadyPoll::Ready => {
                        let report = admitted.started_report();
                        admitted.release_to_supervisor();
                        print_run_report(report);
                    }
                    ReadyPoll::Eof => {
                        let _ = child.kill();
                        let _ = child.wait();
                        match admitted.fail("supervisor-spawn-failed") {
                            Ok(report) => print_run_report(report),
                            Err(error) => fail(error),
                        }
                    }
                    ReadyPoll::Timeout => {
                        // The supervisor is wedged before ready.
                        // Kill its whole session (it setsid'd, so
                        // its pid is the group), reap, then drain
                        // the pipe: a ready written as the
                        // deadline fired means it believed itself
                        // confirmed and may have materialized, so
                        // cleanup stays pending for sweep's
                        // proofs instead of done.
                        let pid = child.id() as libc::pid_t;
                        // SAFETY: kill on the session group our
                        // own spawn created.
                        unsafe { libc::kill(-pid, libc::SIGKILL) };
                        let _ = child.kill();
                        let _ = child.wait();
                        if poll_ready_line(&ready_read, std::time::Duration::from_secs(5))
                            == ReadyPoll::Ready
                        {
                            match admitted.fail_pending("supervisor-spawn-failed") {
                                Ok(report) => print_run_report(report),
                                Err(error) => fail(error),
                            }
                        }
                        match admitted.fail("supervisor-spawn-failed") {
                            Ok(report) => print_run_report(report),
                            Err(error) => fail(error),
                        }
                    }
                }
            }
            Err(error) => {
                eprintln!("local-ci-hub: detached start: {error}");
                match admitted.fail("supervisor-spawn-failed") {
                    Ok(report) => print_run_report(report),
                    Err(error) => fail(error),
                }
            }
        }
    }
    let mut append = |event: &crate::event::RawEvent| match spool_and_fanout(
        &deployment,
        &project,
        &repo_default,
        std::slice::from_ref(event),
    ) {
        Ok(false) => Ok(()),
        Ok(true) => Err("a connector refused the event (kept in spool)".to_owned()),
        Err(error) => Err(error),
    };
    match crate::run_engine::execute(&project, &request, &mut append) {
        Ok(report) => print_run_report(report),
        Err(error) => fail(error),
    }
}

/// Global CLI flags, forwarded so a detached supervisor loads
/// exactly the same configuration as its parent.
fn forwarded_global_args(cli: &Cli) -> Vec<std::ffi::OsString> {
    fn push(args: &mut Vec<std::ffi::OsString>, flag: &str, value: &Option<PathBuf>) {
        if let Some(value) = value {
            args.push(flag.into());
            args.push(value.into());
        }
    }
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    push(&mut args, "--config", &cli.config);
    push(&mut args, "--repo", &cli.repo);
    if let Some(value) = &cli.git_ref {
        args.push("--git-ref".into());
        args.push(value.into());
    }
    push(&mut args, "--evidence-root", &cli.evidence_root);
    if let Some(value) = &cli.binding_tree_field {
        args.push("--binding-tree-field".into());
        args.push(value.into());
    }
    for value in &cli.base_field {
        args.push("--base-field".into());
        args.push(value.into());
    }
    for value in &cli.fixture_producer {
        args.push("--fixture-producer".into());
        args.push(value.into());
    }
    if let Some(value) = &cli.evidence_head_field {
        args.push("--evidence-head-field".into());
        args.push(value.into());
    }
    push(&mut args, "--index", &cli.index);
    if cli.json {
        args.push("--json".into());
    }
    args
}

/// How a detached start chooses its supervisor binary. The
/// production binary passes `Production` and contains no
/// override seam at all; the test-only seam binary passes
/// `Override` when its environment names a stand-in. This
/// shared code never reads that variable itself.
#[derive(Clone)]
pub enum SupervisorExe {
    /// This executable, resolved at spawn time.
    Production,
    /// A stand-in supervisor binary (test seam binary only).
    #[doc(hidden)]
    Override(PathBuf),
}

fn supervisor_exe(mode: &SupervisorExe) -> Result<PathBuf, String> {
    match mode {
        SupervisorExe::Production => {
            std::env::current_exe().map_err(|e| format!("supervisor spawn: {e}"))
        }
        SupervisorExe::Override(path) => Ok(path.clone()),
    }
}

/// Spawn the detached supervisor for one admitted run. The
/// child starts a new session, ignores SIGHUP, has exactly
/// the life-lock and ready-pipe fds (dup'd onto their fixed
/// numbers, everything else closed), its stdio is its own
/// `<id>.supervisor.log` (the validator's log is truncated
/// and rewritten by supervision, so the supervisor's own
/// output must not share it), and its environment is the
/// caller's minus the git variables `clear_git_env` removes
/// plus the two fd names — a caller capturing this process's
/// output gets EOF when `run start` exits, never a hang on
/// the supervisor. A supervisor-binary override exists only
/// in the separate test seam bin, which passes it through
/// `mode`; this shared code never reads the variable itself.
fn spawn_supervisor(
    cli: &Cli,
    admitted: &crate::run_engine::AdmittedRun,
    mode: &SupervisorExe,
) -> Result<(std::process::Child, std::fs::File), String> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    let mut pipe_fds = [0 as libc::c_int; 2];
    // SAFETY: pipe2 into a two-element array.
    if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err("supervisor ready pipe failed".to_owned());
    }
    // SAFETY: both fds are fresh pipe ends owned by this call.
    let ready_read = unsafe { std::fs::File::from_raw_fd(pipe_fds[0]) };
    let ready_write = unsafe { std::fs::File::from_raw_fd(pipe_fds[1]) };
    let supervisor_log = admitted
        .log_path()
        .with_file_name(format!("{}.supervisor.log", admitted.run_id()));
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&supervisor_log)
        .map_err(|e| format!("supervisor log: {e}"))?;
    let log_err = log_file
        .try_clone()
        .map_err(|e| format!("supervisor log: {e}"))?;
    let exe = supervisor_exe(mode)?;
    let mut command = std::process::Command::new(exe);
    crate::store::clear_git_env(&mut command);
    command.env_remove(crate::run_engine::SUPERVISOR_EXE_ENV);
    command
        .args(forwarded_global_args(cli))
        .args([
            "run",
            "supervise",
            "--run-id",
            admitted.run_id(),
            "--source-repo",
        ])
        .arg(admitted.source_repo())
        .env(
            crate::run_engine::SUPERVISOR_LIFE_FD_ENV,
            crate::run_engine::SUPERVISOR_LIFE_FD.to_string(),
        )
        .env(
            crate::run_engine::SUPERVISOR_READY_FD_ENV,
            crate::run_engine::SUPERVISOR_READY_FD.to_string(),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log_file))
        .stderr(std::process::Stdio::from(log_err));
    let life_orig = admitted.life_fd_raw();
    let ready_orig = ready_write.as_raw_fd();
    // SAFETY: the closure runs in the child between fork and
    // exec and only makes fd/signal syscalls: park the two
    // inherited fds on their fixed numbers, close everything
    // else (the caller's stdout pipe above all), start a new
    // session, and ignore SIGHUP.
    unsafe {
        command.pre_exec(move || {
            let last_err = || std::io::Error::last_os_error();
            let life_tmp = libc::fcntl(life_orig, libc::F_DUPFD_CLOEXEC, 200);
            if life_tmp < 0 {
                return Err(last_err());
            }
            let ready_tmp = libc::fcntl(ready_orig, libc::F_DUPFD_CLOEXEC, 201);
            if ready_tmp < 0 {
                return Err(last_err());
            }
            if libc::dup2(life_tmp, crate::run_engine::SUPERVISOR_LIFE_FD) < 0
                || libc::dup2(ready_tmp, crate::run_engine::SUPERVISOR_READY_FD) < 0
            {
                return Err(last_err());
            }
            if libc::syscall(libc::SYS_close_range, 3u32, 99u32, 0u32) < 0 {
                for fd in 3..100 {
                    libc::close(fd);
                }
            }
            if libc::syscall(libc::SYS_close_range, 102u32, u32::MAX, 0u32) < 0 {
                for fd in 102..1024 {
                    libc::close(fd);
                }
            }
            if libc::setsid() < 0 {
                return Err(last_err());
            }
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|e| format!("supervisor spawn: {e}"))?;
    drop(ready_write);
    Ok((child, ready_read))
}

/// Block for the supervisor's ready line: poll the pipe
/// until a line arrives or it hits EOF (the supervisor died
/// before confirming). The timeout is a generous backstop
/// only — the wake condition is always pipe data or EOF,
/// never the clock — so a wedged supervisor cannot hold the
/// admission locks (and its caller) forever.
/// What a ready-pipe poll concluded.
#[derive(Debug, PartialEq, Eq)]
enum ReadyPoll {
    /// The supervisor confirmed.
    Ready,
    /// The pipe hit EOF: the supervisor died unconfirmed.
    Eof,
    /// The backstop fired with nothing read.
    Timeout,
}

fn poll_ready_line(ready_read: &std::fs::File, timeout: std::time::Duration) -> ReadyPoll {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;
    let fd = ready_read.as_raw_fd();
    // SAFETY: fcntl flag toggle on our own pipe read end.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return ReadyPoll::Eof;
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut received: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        match (&*ready_read).read(&mut chunk) {
            Ok(0) => return ReadyPoll::Eof,
            Ok(n) => {
                received.extend_from_slice(&chunk[..n]);
                if received.windows(6).any(|window| window == b"ready\n") {
                    return ReadyPoll::Ready;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return ReadyPoll::Timeout;
                }
                let remaining_ms = (deadline - now).as_millis().min(100) as libc::c_int;
                let mut pollfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll on our own pipe fd.
                let ready = unsafe { libc::poll(&mut pollfd, 1, remaining_ms) };
                if ready < 0
                    && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    return ReadyPoll::Eof;
                }
            }
            Err(_) => return ReadyPoll::Eof,
        }
    }
}

/// `run supervise` (internal): the detached half of a
/// detached start. Reconstructs the admitted run from its
/// journal, confirms the ready handshake, then supervises.
fn run_supervise(cli: &Cli, run_id: &str, source_repo: &Option<PathBuf>) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let env_fd = |name: &str| -> i32 {
        match std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
        {
            Some(fd) => fd,
            None => fail(format!("supervisor {name} missing or invalid")),
        }
    };
    let life_fd = env_fd(crate::run_engine::SUPERVISOR_LIFE_FD_ENV);
    let ready_fd = env_fd(crate::run_engine::SUPERVISOR_READY_FD_ENV);
    // Strip the fd numbers (and any supervisor-exe override)
    // from this process's environment before anything is
    // spawned from here, so no engine child inherits them.
    // This runs before any thread but the main one exists.
    std::env::remove_var(crate::run_engine::SUPERVISOR_LIFE_FD_ENV);
    std::env::remove_var(crate::run_engine::SUPERVISOR_READY_FD_ENV);
    std::env::remove_var(crate::run_engine::SUPERVISOR_EXE_ENV);
    let (deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let repo_default = cli
        .repo
        .clone()
        .or_else(|| deployment.repo.clone().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let source = source_repo.clone().unwrap_or_else(|| project.root.clone());
    let mut append = |event: &crate::event::RawEvent| match spool_and_fanout(
        &deployment,
        &project,
        &repo_default,
        std::slice::from_ref(event),
    ) {
        Ok(false) => Ok(()),
        Ok(true) => Err("a connector refused the event (kept in spool)".to_owned()),
        Err(error) => Err(error),
    };
    match crate::run_engine::supervise_detached(
        &project,
        run_id,
        &source,
        life_fd,
        ready_fd,
        &mut append,
    ) {
        Ok(report) => print_run_report(report),
        Err(error) => fail(error),
    }
}

/// `run stop`: journal a stop request and wait for the
/// supervisor to terminalize the run, escalating to verified
/// kills after the grace (see [`crate::run_engine::stop_run`]).
fn run_stop(cli: &Cli, run_id: &str, grace_seconds: u64, source_repo: &Option<PathBuf>) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let (_deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let source_repo = source_repo.clone().unwrap_or_else(|| project.root.clone());
    match crate::run_engine::stop_run(&project, &source_repo, run_id, grace_seconds) {
        Ok(report) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "schema_version": 1,
                        "run_id": report.run_id,
                        "state": report.state,
                        "action": report.action,
                        "reason": report.reason,
                        "exit_code": report.exit_code,
                    })
                );
            } else {
                println!(
                    "{} stop={} state={} reason={}",
                    report.run_id, report.action, report.state, report.reason
                );
            }
            std::process::exit(report.exit_code);
        }
        Err(error) => fail(error),
    }
}

/// `run doctor`: the host-limits report (see
/// [`crate::run_engine::doctor`]).
fn run_doctor(cli: &Cli) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let (_deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let (report, ok) = crate::run_engine::doctor(&project);
    if cli.json {
        println!("{report}");
    } else {
        let host = &report["checks"]["host_limits"];
        let limits = &host["limits"];
        println!("doctor ok={ok}");
        println!(
            "host-limits path={} file_present={}",
            limits["path"].as_str().unwrap_or_default(),
            limits["file_present"]
        );
        for key in [
            "admission.max_concurrent_validation_runs",
            "admission.cleanup_pending_max",
            "admission.slot_fs_min_free_bytes",
            "run_scope.cpu_quota_cpus",
            "run_scope.memory_max_bytes",
            "run_scope.pids_max",
            "paths.state_root",
        ] {
            println!(
                "{key}={} source={}",
                limits[key],
                limits["sources"][key].as_str().unwrap_or_default()
            );
        }
        println!(
            "bounds slots={} bound_by={} cleanup_threshold={} disk_floor_bytes={}",
            host["bounds"]["slots"],
            host["bounds"]["slots_bound_by"]
                .as_str()
                .unwrap_or_default(),
            host["bounds"]["cleanup_threshold"],
            host["bounds"]["disk_floor_bytes"]
        );
        println!(
            "free bytes={} floor={} gate g={} g_cap={} sweep_deferred={}",
            host["free"]["bytes"],
            host["free"]["floor"],
            host["gate"]["g"],
            host["gate"]["g_cap"],
            host["sweep_deferral"]["deferred"]
        );
        if let Some(warnings) = limits["warnings"].as_array() {
            for warning in warnings {
                println!("warning: {}", warning.as_str().unwrap_or_default());
            }
        }
        if let Some(errors) = limits["errors"].as_array() {
            for error in errors {
                println!("error: {}", error.as_str().unwrap_or_default());
            }
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// `run sweep`: terminalize orphans and retire journaled
/// checkout debt (see [`crate::run_engine::sweep`]).
fn run_sweep(
    cli: &Cli,
    dry_run: bool,
    source_repo: &Option<PathBuf>,
    resolve: &Option<String>,
    discard_checkout: bool,
) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    if discard_checkout && resolve.is_none() {
        fail("--discard-checkout requires --resolve".to_owned());
    }
    if dry_run && resolve.is_some() {
        fail("--resolve writes a verdict and cannot be combined with --dry-run".to_owned());
    }
    let (deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let spool_dir = deployment
        .spool_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| project.state_dir.join("spool"));
    let source_repo = source_repo.clone().unwrap_or_else(|| project.root.clone());
    if let Some(run_id) = resolve {
        match crate::run_engine::resolve_row_append_unknown(
            &project,
            &spool_dir,
            &source_repo,
            run_id,
            discard_checkout,
        ) {
            Ok(entry) => {
                if cli.json {
                    println!(
                        "{}",
                        serde_json::json!({"schema_version": 1, "resolved": entry})
                    );
                } else {
                    println!(
                        "{} sweep={} reason={}",
                        entry.run_id, entry.action, entry.reason
                    );
                }
                std::process::exit(0);
            }
            Err(error) => fail(error),
        }
    }
    match crate::run_engine::sweep(&project, &spool_dir, &source_repo, dry_run) {
        Ok(report) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "schema_version": 1,
                        "dry_run": report.dry_run,
                        "deferred": report.deferred,
                        "defer_sources": report.defer_sources,
                        "host_limits_path": report.host_limits_path,
                        "scanned": report.scanned,
                        "live": report.live,
                        "terminalized": report.terminalized,
                        "retired": report.retired,
                        "kept_pending": report.kept_pending,
                        "skipped": report.skipped,
                        "entries": report.entries,
                    })
                );
            } else {
                for entry in &report.entries {
                    println!(
                        "{} sweep={} reason={}",
                        entry.run_id, entry.action, entry.reason
                    );
                }
                if report.deferred {
                    for source in &report.defer_sources {
                        println!("sweep deferred source={source}");
                    }
                }
                println!(
                    "sweep dry-run={} deferred={} scanned={} live={} terminalized={} retired={} kept-pending={} skipped={}",
                    report.dry_run,
                    report.deferred,
                    report.scanned,
                    report.live,
                    report.terminalized,
                    report.retired,
                    report.kept_pending,
                    report.skipped,
                );
            }
            std::process::exit(0);
        }
        Err(error) => fail(error),
    }
}

/// `run verify-floor`: re-prove one row's floor evidence with
/// git (shape and bindings, ancestry, both trees).
fn run_verify_floor(file: &Path, source_repo: &Option<PathBuf>) -> ! {
    let fail2 = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    // The row file is user-supplied: cap its size and bracket
    // depth before the recursive parser ever sees it.
    let text = {
        use std::io::Read;
        const MAX_ROW_BYTES: u64 = 16 * 1024 * 1024;
        let raw = std::fs::File::open(file)
            .unwrap_or_else(|e| fail2(format!("cannot read {}: {e}", file.display())));
        let mut text = String::new();
        raw.take(MAX_ROW_BYTES + 1)
            .read_to_string(&mut text)
            .unwrap_or_else(|e| fail2(format!("cannot read {}: {e}", file.display())));
        if text.len() as u64 > MAX_ROW_BYTES || crate::run_engine::json_bracket_depth(&text) > 128 {
            fail2(format!(
                "{} exceeds the row size/depth caps",
                file.display()
            ));
        }
        text
    };
    let value = crate::pyjson::parse(&text)
        .ok()
        .filter(|v| v.is_object())
        .or_else(|| {
            text.lines()
                .find(|line| !line.trim().is_empty())
                .and_then(|line| crate::pyjson::parse(line).ok())
                .filter(|v| v.is_object())
        })
        .unwrap_or_else(|| fail2(format!("{} holds no JSON object", file.display())));
    let row = match value.get("legacy_row").filter(|v| v.is_object()) {
        Some(row) => row.clone(),
        None => value,
    };
    let source = source_repo.clone().unwrap_or_else(|| PathBuf::from("."));
    match crate::run_engine::reprove_floor(&row, &source) {
        Ok(()) => {
            println!(
                "{}",
                serde_json::json!({
                    "floor": "proven",
                    "run_id": row.get("run_id").and_then(PyValue::as_str),
                    "commit": row.get("commit").and_then(PyValue::as_str),
                })
            );
            std::process::exit(0);
        }
        Err(reason) => {
            eprintln!("local-ci-hub: floor refused: {reason}");
            std::process::exit(1);
        }
    }
}

/// `ledger publish`: drain the spool to git, ancestry-proven.
fn run_publish(cli: &Cli) -> ! {
    let fail = |error: String| -> ! {
        eprintln!("local-ci-hub: {error}");
        std::process::exit(2);
    };
    let (deployment, project) = match load_configs(cli) {
        Ok(pair) => pair,
        Err(error) => fail(error),
    };
    let project = project.unwrap_or_else(|| ProjectConfig::defaults(&PathBuf::from(".")));
    let repo_default = cli
        .repo
        .clone()
        .or_else(|| deployment.repo.clone().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    // Publishing needs no store plugins: build only its settings.
    let (_spool, publish) = match build_publish_only(&deployment, &project, &repo_default) {
        Ok(built) => built,
        Err(error) => fail(error),
    };
    let Some(config) = publish else {
        fail("no publish settings configured (deployment publish object)".to_owned());
    };
    match crate::publish::publish(&config) {
        Ok(report) => {
            println!(
                "{}",
                serde_json::json!({
                    "published": report.published,
                    "commit": report.commit,
                    "attempts": report.attempts,
                    "shards": report.shards,
                    "note": report.note,
                    "retained": report.retained,
                    "reaped_retained": report.reaped_retained,
                    "left_spooled": report.left_spooled,
                })
            );
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("local-ci-hub: publish refused: {error}");
            std::process::exit(1);
        }
    }
}

fn resolve_commit(eff: &Effective, commit: &str) -> String {
    if commit != "HEAD" && commit != "@" {
        return commit.to_owned();
    }
    let mut command = ProcCommand::new("git");
    // An inherited GIT_DIR overrides -C discovery; HEAD must come
    // from the configured repository, not the caller's shell.
    crate::store::clear_git_env(&mut command);
    let output = command
        .arg("-C")
        .arg(&eff.repo)
        .args(["rev-parse", "HEAD"])
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        _ => commit.to_owned(),
    }
}

fn policy(eff: &Effective) -> Policy {
    let mut policy = Policy::default();
    for field in &eff.base_fields {
        if !policy.base_fields.contains(field) {
            policy.base_fields.push(field.clone());
        }
    }
    policy.counted_repos.clone_from(&eff.counted_repos);
    policy
}

const QUICKSTART: &str = "\
local-ci-hub (Rust edition) quick-start — read-side loop in five steps:

1. Build through the tracked launcher (first call builds; needs cargo):
     rs/bin/local-ci-hub --help
   Through the suite dispatcher, opt in to the Rust edition with
   LOCAL_CI_HUB_ENGINE=rust (Python stays the default edition).

2. Copy the example project config into your repository and edit the
   ledger location to the checkout that holds your ledger shards:
     cp rs/local-ci-hub/local-ci-hub.example.toml local-ci-hub.toml

3. Confirm the configuration loads (unknown keys and a delegated
   digest_command refuse by name):
     local-ci-hub --config local-ci-hub.toml ledger rows --terminals

4. Judge one exact commit (exit 0 qualified, 1 not-qualified,
   2 no-result; absence is never green):
     local-ci-hub receipt verify HEAD
     local-ci-hub receipt show HEAD        # the same verdict, explained

5. Survey history (one JSON object per line on stdout):
     local-ci-hub ledger verdicts
     local-ci-hub ledger digest-rows

Without --config, ./local-ci-hub.toml (then ./ci/local-ci-hub.toml) is
discovered automatically. Deployment data that is not project policy
(field names, evidence roots, fixture producers) goes in a JSON
deployment config instead; see deployment.example.json and
rs/local-ci-hub/README.md.";

/// CLI entry point shared by the production binary (which
/// passes [`SupervisorExe::Production`]) and the test-only
/// seam binary.
pub fn run(mode: SupervisorExe) {
    let cli = Cli::parse();
    let Some(command) = &cli.command else {
        println!("local-ci-hub {} (see --help)", env!("CARGO_PKG_VERSION"));
        return;
    };
    if matches!(command, Command::Quickstart) {
        println!("{QUICKSTART}");
        return;
    }
    if let Command::Run { action } = command {
        run_run(&cli, action, &mode);
    }
    let eff = match effective(&cli) {
        Ok(eff) => eff,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    if let Command::Ledger {
        action: LedgerAction::CommitVerdict { commits },
    } = command
    {
        run_commit_verdict(&eff, commits);
    }
    if let Command::Metrics { action } = command {
        run_metrics(&cli, action);
    }
    if let Command::Ledger {
        action: LedgerAction::Append { file },
    } = command
    {
        run_append(&cli, file);
    }
    if let Command::Ledger {
        action: LedgerAction::Publish,
    } = command
    {
        run_publish(&cli);
    }
    let loaded = match if matches!(command, Command::History { .. }) {
        load_ephemeral(&eff)
    } else {
        load(&eff)
    } {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("local-ci-hub: {error}");
            std::process::exit(2);
        }
    };
    match command {
        Command::Quickstart => {
            // Handled before any config or ledger load above.
            println!("{QUICKSTART}");
        }
        Command::Metrics { action } => run_metrics(&cli, action),
        Command::Receipt {
            action: action @ (ReceiptAction::Show { .. } | ReceiptAction::Verify { .. }),
        } => {
            let (commit, verify) = match action {
                ReceiptAction::Show { commit } => (commit, false),
                ReceiptAction::Verify { commit } => (commit, true),
            };
            let commit = resolve_commit(&eff, commit);
            let rows = match loaded.index.rows_for_commit(&commit) {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("local-ci-hub: {error}");
                    std::process::exit(2);
                }
            };
            let assessment = assess(&rows, &commit, &policy(&eff));
            let verdict_text = match assessment.verdict {
                Verdict::Qualified => "qualified",
                Verdict::NotQualified => "not-qualified",
                Verdict::NoResult => "no-result",
            };
            if eff.json {
                let object = PyValue::Object(vec![
                    (
                        "schema".to_owned(),
                        PyValue::Str("local-ci-hub/receipt/v1".to_owned()),
                    ),
                    ("commit".to_owned(), PyValue::Str(commit.clone())),
                    ("verdict".to_owned(), PyValue::Str(verdict_text.to_owned())),
                    (
                        "qualified".to_owned(),
                        PyValue::Bool(assessment.qualified()),
                    ),
                    ("reason".to_owned(), PyValue::Str(assessment.reason.clone())),
                    (
                        "authority".to_owned(),
                        PyValue::Str(loaded.authority.clone()),
                    ),
                    ("cursor".to_owned(), loaded.cursor.to_pyvalue()),
                    ("rows".to_owned(), PyValue::Int(rows.len().to_string())),
                ]);
                println!("{}", dumps_sorted(&object));
            } else if verify {
                println!("{verdict_text}: {commit} ({})", assessment.reason);
            } else {
                println!("{commit}: {verdict_text} ({})", assessment.reason);
                println!(
                    "authority {} at head {} ({} row(s))",
                    loaded.authority,
                    loaded.cursor.head,
                    rows.len()
                );
            }
            std::process::exit(match assessment.verdict {
                Verdict::Qualified => 0,
                Verdict::NotQualified => 1,
                Verdict::NoResult => 2,
            });
        }
        Command::Ledger {
            action: LedgerAction::CommitVerdict { commits },
        } => run_commit_verdict(&eff, commits),
        Command::Ledger {
            action: LedgerAction::Rows { terminals },
        } => {
            if *terminals {
                // Terminal lines are the working set; rows stream past.
                let mut lines: Vec<String> = Vec::new();
                if let Err(error) = loaded.index.for_each_row(|row| {
                    lines.push(dumps_sorted(&terminal_row(&row)));
                    Ok(())
                }) {
                    eprintln!("local-ci-hub: {error}");
                    std::process::exit(2);
                }
                lines.sort();
                for line in &lines {
                    println!("{line}");
                }
            } else if let Err(error) = loaded.index.for_each_row_line(|line| {
                println!("{line}");
                Ok(())
            }) {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
        }
        Command::Ledger {
            action: LedgerAction::DigestRows,
        } => {
            let mut evidence_records: usize = 0;
            let mut head_field_seen = false;
            if let Err(error) = loaded.index.for_each_row(|row| {
                if let Some(cell_results) = row.get("cell_results") {
                    if cell_results.is_object() {
                        evidence_records += 1;
                        if cell_results.get(&eff.evidence_head_field).is_some() {
                            head_field_seen = true;
                        }
                    }
                }
                let object = PyValue::Object(vec![
                    (
                        "run_id".to_owned(),
                        row.get("run_id").cloned().unwrap_or(PyValue::Null),
                    ),
                    (
                        "digest".to_owned(),
                        match receipt_digest_with(&row, &eff.evidence_head_field) {
                            Some(digest) => PyValue::Str(digest),
                            None => PyValue::Null,
                        },
                    ),
                ]);
                println!("{}", dumps_sorted(&object));
                Ok(())
            }) {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
            if evidence_records > 0 && !head_field_seen {
                eprintln!(
                    "local-ci-hub: warning: evidence-head field '{}' absent from all \
                     {evidence_records} typed cell_results record(s); digests used the \
                     generic sorted form — check --evidence-head-field against the deployment",
                    eff.evidence_head_field
                );
            }
        }
        Command::Ledger {
            action: LedgerAction::Verdicts,
        } => {
            let active_policy = policy(&eff);
            if let Err(error) = loaded.index.for_each_commit_rows(|commit, commit_rows| {
                let assessment = assess(&commit_rows, &commit, &active_policy);
                let verdict_text = match assessment.verdict {
                    Verdict::Qualified => "qualified",
                    Verdict::NotQualified => "not-qualified",
                    Verdict::NoResult => "no-result",
                };
                let object = PyValue::Object(vec![
                    ("commit".to_owned(), PyValue::Str(commit)),
                    (
                        "qualified".to_owned(),
                        PyValue::Bool(assessment.qualified()),
                    ),
                    ("reason".to_owned(), PyValue::Str(assessment.reason)),
                    ("verdict".to_owned(), PyValue::Str(verdict_text.to_owned())),
                ]);
                println!("{}", dumps_sorted(&object));
                Ok(())
            }) {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
        }
        Command::Ledger {
            action: LedgerAction::QualifiedRows,
        } => {
            let active_policy = policy(&eff);
            let mut selected: Vec<PyValue> = Vec::new();
            if let Err(error) = loaded.index.for_each_row(|row| {
                if is_qualified_measurement(&row, &active_policy) {
                    selected.push(row);
                }
                Ok(())
            }) {
                eprintln!("local-ci-hub: {error}");
                std::process::exit(2);
            }
            selected.sort_by_key(qualified_sort_key);
            for row in &selected {
                println!("{}", dumps_sorted(row));
            }
        }
        Command::Ledger {
            action: LedgerAction::Append { file },
        } => run_append(&cli, file),
        Command::Ledger {
            action: LedgerAction::Publish,
        } => run_publish(&cli),
        Command::History { action } => run_history(&eff, &loaded, action),
        Command::Run { action } => run_run(&cli, action, &mode),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_pipe() -> (std::fs::File, std::fs::File) {
        use std::os::unix::io::FromRawFd;
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        unsafe {
            (
                std::fs::File::from_raw_fd(fds[0]),
                std::fs::File::from_raw_fd(fds[1]),
            )
        }
    }

    #[test]
    fn poll_ready_line_reads_ready_and_eof() {
        use std::io::Write;
        let (read, mut write) = ready_pipe();
        write.write_all(b"ready\n").expect("ready writes");
        assert_eq!(
            poll_ready_line(&read, std::time::Duration::from_secs(5)),
            ReadyPoll::Ready
        );
        let (read, write) = ready_pipe();
        drop(write);
        assert_eq!(
            poll_ready_line(&read, std::time::Duration::from_secs(5)),
            ReadyPoll::Eof,
            "EOF before ready is no confirmation"
        );
    }

    #[test]
    fn poll_ready_line_backstop_fires_without_a_writer() {
        let (read, _write) = ready_pipe();
        assert_eq!(
            poll_ready_line(&read, std::time::Duration::from_millis(50)),
            ReadyPoll::Timeout
        );
    }
}
