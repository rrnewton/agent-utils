//! Command-line interface for rebuilding and reading the observer index.

use std::path::PathBuf;

use clap::{CommandFactory, Parser, Subcommand};
use serde::Serialize;

use crate::index::{read_decision, read_pressure_plan, rebuild_policy_index};
use crate::{read_index, rebuild_index, ReplaySummary};

#[derive(Parser)]
#[command(
    name = "wrkslotsd",
    version = build_stamp::version_text(env!("CARGO_PKG_VERSION"), option_env!("WRKSLOTS_BUILD_COMMIT"), option_env!("WRKSLOTS_BUILD_DIRTY")),
    about = "Validate slot event history and maintain a disposable read-only observer index",
    long_about = "Validate a hash-linked EVENTS.<machine> directory and materialize a disposable SQLite observer index. Replay covers path-independent record semantics; the shadow-policy JSON is not the originating .wrkslots.yml registry, and configuration-coupled paths, layout defaults, landed refs, Git registrations, and nested-repository discovery remain with Python. Optional typed configuration and caller-supplied captured evidence produce fail-closed, digest-bound diagnostic decisions. This slice does not independently recheck /proc, boot ID, the systemd invocation link, cgroup existence, or TaskGraph claim ownership, so it cannot emit actionable eligibility. Explain and plan reconstruct and self-consistency-check decisions and reject evidence that has aged out; the disposable database is not authenticated against a coordinated same-UID rewrite, live EVENTS, or repositories absent from its inputs. Initial publication requires a filesystem that supports renameat2(RENAME_NOREPLACE). This migration slice has no daemon, socket, lease, cleanup, rescue, deletion, apply, or repository mutation capability.",
    after_help = "Examples:\n  wrkslotsd rebuild --events-dir /srv/control/EVENTS.node-a --index /var/tmp/slot-observer.sqlite\n  wrkslotsd rebuild --events-dir /srv/control/EVENTS.node-a --index /var/tmp/slot-observer.sqlite --config policy.json --evidence evidence.json\n  wrkslotsd explain --index /var/tmp/slot-observer.sqlite --slot worker-a\n  wrkslotsd plan --index /var/tmp/slot-observer.sqlite --target-bytes 107374182400"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Split into flattened groups (#1003): as one 57-variant enum, clap's
// derived `augment_subcommands` allocated a single ~2.9 MiB stack frame
// in the debug profile and overflowed the default 2 MiB test-thread
// stack. Each group's builder is its own smaller function; the
// flattened surface (names, order, arguments) is unchanged.
#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Command {
    #[command(flatten)]
    Writers(Writers),
    #[command(flatten)]
    Readers(Readers),
    #[command(flatten)]
    Recovery(Recovery),
    #[command(flatten)]
    Lifecycle(Lifecycle),
}

#[derive(Subcommand)]
pub(crate) enum Writers {
    /// Choose the representation for slots created from now on (Python `image set-default`; writer, fixture registries only until cutover)
    ImageSetDefault {
        /// Representation new slots will use
        #[arg(value_name = "REPRESENTATION", value_parser = ["worktree", "image"])]
        representation: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Return blocks freed inside a slot image to the host now (Python `image trim`)
    ImageTrim {
        /// Registered slot name
        slot: String,
        /// Slot type (default: agent)
        #[arg(long, value_name = "TYPE", default_value = "agent", value_parser = ["agent", "validate"])]
        slot_type: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Mount every image-backed slot that is not mounted (Python `image mount`; writer, fixture registries only until cutover)
    ImageMount {
        /// Mount a discarding image from the image file only (coordinator decision)
        #[arg(long)]
        coordinator_authorized: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Unmount one slot's images while nothing uses the slot (Python `image unmount`; writer, fixture registries only until cutover)
    ImageUnmount {
        /// Registered slot name
        slot: String,
        /// Slot type (default: agent)
        #[arg(long, value_name = "TYPE", default_value = "agent", value_parser = ["agent", "validate"])]
        slot_type: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Raise a slot image's ceiling (Python `image grow`; writer, fixture registries only until cutover)
    ImageGrow {
        /// Registered slot name
        slot: String,
        /// Slot type (default: agent)
        #[arg(long, value_name = "TYPE", default_value = "agent", value_parser = ["agent", "validate"])]
        slot_type: String,
        /// New apparent size in GiB
        #[arg(long, value_name = "GIB", required = true)]
        ceiling_gib: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Create the worktrees image file (Python `worktrees-image create`; writer, fixture registries only until cutover)
    WorktreesImageCreate {
        /// Project-relative backing file path; must be given with --size-bytes
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Image size in bytes; must be given with --path
        #[arg(long, value_name = "BYTES")]
        size_bytes: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Mount the worktrees image and re-establish binds (Python `worktrees-image mount`; writer, fixture registries only until cutover)
    WorktreesImageMount {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Unmount the worktrees image (Python `worktrees-image unmount`; writer, fixture registries only until cutover)
    WorktreesImageUnmount {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Grow the worktrees image online (Python `worktrees-image grow`; writer, fixture registries only until cutover)
    WorktreesImageGrow {
        /// New apparent size in bytes
        #[arg(long, value_name = "BYTES", required = true)]
        to_size_bytes: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Return freed guest blocks to the host (Python `worktrees-image trim`; writer, fixture registries only until cutover)
    WorktreesImageTrim {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Migrate one slot into the worktrees image (Python `worktrees-image migrate`; writer, fixture registries only until cutover)
    WorktreesImageMigrate {
        /// Registered slot name
        slot: String,
        /// Slot type (default: agent)
        #[arg(long, value_name = "TYPE", default_value = "agent", value_parser = ["agent", "validate"])]
        slot_type: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Convert one slot between worktree and image storage (Python `image convert`; writer, fixture registries only until cutover)
    ImageConvert {
        /// Registered slot name
        slot: String,
        /// Slot type (default: agent)
        #[arg(long, value_name = "TYPE", default_value = "agent", value_parser = ["agent", "validate"])]
        slot_type: String,
        /// Target representation
        #[arg(long = "to", value_name = "TARGET", required = true, value_parser = ["image", "worktree"])]
        target: String,
        /// Keep the pre-conversion copy
        #[arg(long)]
        keep_original: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Declare a nested linked worktree into a slot record (Python edition only for now)
    AdoptCheckout {
        /// Active agent slot name
        slot: String,
        /// Checkout name and path inside the slot, as NAME=PATH
        #[arg(long, value_name = "NAME=PATH")]
        repo: String,
        /// Live coordinator PID authorizing the declaration
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// List why remove would refuse one slot, changing nothing (#2945 lane-retire-slot-coupling)
    SlotBlockers {
        /// Active slot to judge
        slot: String,
        /// Print {slot, generation, removable, blockers} as JSON
        #[arg(long)]
        json: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Remove and archive one slot, refusing a slot that declared outputs nobody collected or whose collected outputs changed since collection, while a collected ignored output needs no ignored flag (writer; fixture registries only until cutover)
    Remove {
        /// Active slot to remove
        slot: String,
        /// Live coordinator PID authorizing the removal
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// The slot's assigned owner PID, when the owner itself invokes the removal: the owner must be in the invoking process ancestry and be the recorded owner, and the coordinator is then recorded by identity without an ancestry requirement (mirrors create's self-binding rule)
        #[arg(long, value_name = "PID")]
        owner_pid: Option<i64>,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Archive gitignored files outside the caches before removal
        #[arg(long, conflicts_with = "discard_ignored")]
        archive_ignored: bool,
        /// Delete gitignored files outside the caches, listing them in the receipt
        #[arg(long)]
        discard_ignored: bool,
        /// Proceed past a private-history tip whose object no local store holds, naming it in the receipt
        #[arg(long)]
        archive_unresolvable_private_history: bool,
        /// Allow the age rule to drop rescue/salvage-named commits (this edition keeps every tip it finds, so it is accepted for parity)
        #[arg(long)]
        discard_rescue_ref_history: bool,
        /// Schema-2 remote proof file whose fresh ls-remote listing replaces this removal's own remote listings (repeatable, one per remote URL)
        #[arg(long = "remote-proof", value_name = "FILE")]
        remote_proof: Vec<PathBuf>,
    },
    /// Strictly replay an event log and atomically replace the derived index
    Rebuild {
        /// Real EVENTS.<machine> directory to validate; it is never modified
        #[arg(long, value_name = "DIR")]
        events_dir: PathBuf,
        /// Disposable SQLite index path outside the event directory
        #[arg(long, value_name = "FILE")]
        index: PathBuf,
        /// Shadow-policy JSON (not .wrkslots.yml); requires --evidence
        #[arg(long, value_name = "FILE", requires = "evidence")]
        config: Option<PathBuf>,
        /// Caller-supplied captured census JSON; requires --config
        #[arg(long, value_name = "FILE", requires = "config")]
        evidence: Option<PathBuf>,
    },
    /// Read and cross-check summary counters from an existing derived index
    Status {
        /// Existing disposable SQLite index
        #[arg(long, value_name = "FILE")]
        index: PathBuf,
    },
    /// Explain one reconstructed shadow decision; never changes source or index state
    Explain {
        /// Existing disposable SQLite index
        #[arg(long, value_name = "FILE")]
        index: PathBuf,
        /// Active or pending-operation slot name
        #[arg(long)]
        slot: String,
    },
    /// Validate a project's .wrkslots.yml and print the normalized configuration
    ValidateConfig {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Validate one ACTIVE.<machine>.json shard and print the normalized state
    ParseState {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Validate one ARCHIVED.<machine>.json shard and print it with records as stored
    ParseArchive {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Validate one slot's generation-bound handoff sidecar and print it (or null)
    ParseHandoff {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Active slot whose current-generation sidecar should be read
        #[arg(long, value_name = "NAME")]
        slot: String,
    },
    /// Validate one slot's hold record and print it as stored (or null)
    ParseHold {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Slot whose hold record should be read
        #[arg(long, value_name = "NAME")]
        slot: String,
    },
    /// Shape-validate one recovery journal in the control directory and print it as stored
    ParseJournal {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Journal file name inside the control directory
        #[arg(long, value_name = "NAME")]
        name: String,
    },
    /// Validate the ACTIVE and ARCHIVED shards as a pair and print both
    ParseStates {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Validate every machine's ACTIVE and ARCHIVED shards as one registry and print each pair
    ParseGlobal {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// Load every active record's hold across all machines and print one entry per record
    ParseHolds {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// List the outstanding recovery-journal file names for the registry
    ParseJournals {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// Print the Python `status` command's envelope (JSON) or human form
    StatusText {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Read every ACTIVE machine shard instead of only the selected machine
        #[arg(long)]
        all_machines: bool,
        /// Limit output to this slot name
        #[arg(long, value_name = "SLOT")]
        slot: Option<String>,
        /// Output format: json or human
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum Readers {
    /// Print the Python `doctor` command's envelope (JSON) or human form
    DoctorText {
        /// Snapshot-only fast mode for periodic gates (#1706)
        #[arg(long)]
        quick: bool,
        /// Read-only: list Git worktrees wrkslots does not manage (#1930); deletes nothing
        #[arg(long = "stray-worktrees")]
        stray_worktrees: bool,
        /// Extra source repository for --stray-worktrees (repeatable)
        #[arg(long, value_name = "PATH")]
        repository: Vec<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Read every ACTIVE machine shard instead of only the selected machine
        #[arg(long)]
        all_machines: bool,
        /// Output format: json or human
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
    },
    /// Show the machine-wide guard on everything this user runs (Python `limits show`)
    LimitsShow {
        /// Fraction of physical RAM for MemoryMax (default: 0.8)
        #[arg(long, value_name = "FRACTION", default_value_t = 0.8)]
        memory_fraction: f64,
        /// Fraction of all CPUs for CPUQuota (default: 0.9)
        #[arg(long, value_name = "FRACTION", default_value_t = 0.9)]
        cpu_fraction: f64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Print the effective sandbox configuration as JSON (Python `sandbox show-config`)
    SandboxShowConfig {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Show each slot image, its mount, and how much host space it costs (Python `image status`)
    ImageStatus {
        /// Output format: human prints one block per slot; json prints the status payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Print the worktrees-image status report (Python `worktrees-image status`)
    WorktreesImageStatus {
        /// Output format: json or human
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Print the Python `audit` command's payload (JSON) or human form
    AuditText {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Resumable cache-accounting state path (default: a project-keyed file below XDG_CACHE_HOME or ~/.cache)
        #[arg(long, value_name = "PATH")]
        cache_census_state: Option<String>,
        /// Maximum cache traversal work units for this invocation
        #[arg(long, value_name = "ENTRIES", default_value_t = 100_000)]
        cache_work_limit: i64,
        /// Cache traversal wall budget in seconds for this invocation
        #[arg(long, value_name = "SECONDS", default_value_t = 5.0)]
        cache_wall_seconds: f64,
        /// Total cache-glob planning time in seconds across every subject (audit plans outside the state lock after a short-lock snapshot)
        #[arg(long, value_name = "SECONDS", default_value_t = 30.0)]
        cache_plan_total_seconds: f64,
        /// Registered rows the Python CLI judges at once; accepted with the same validation (at least 1) so the same command line runs here, where rows are judged one at a time
        #[arg(long, value_name = "N")]
        jobs: Option<i64>,
        /// Exit non-zero on attention (1) or unknown (2) slots
        #[arg(long)]
        gate: bool,
        /// Audit every machine's ACTIVE shard instead of only the local machine's
        #[arg(long)]
        all_machines: bool,
        /// Output format: json or human
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
    },
    /// Print an exec-only shell command line that enters a slot's box (Python `shell-command`)
    #[allow(clippy::enum_variant_names)]
    ShellCommand {
        /// Registered slot name (omitted with --box)
        slot: Option<String>,
        /// Slot type; slot names are unique, so the record supplies it when omitted, and a type the record doesn't hold refuses (default: the record's)
        #[arg(long, value_name = "TYPE", value_parser = ["agent", "validate"])]
        slot_type: Option<String>,
        /// Enter a coordinator box instead of a slot's box; no SLOT
        #[arg(long = "box")]
        box_mode: bool,
        /// With --box: the box name (default: coordinator)
        #[arg(long, value_name = "NAME", default_value = "coordinator")]
        name: String,
        /// With --box: worktrees or project (default: configuration sandbox scope)
        #[arg(long, value_name = "SCOPE", value_parser = ["worktrees", "project"])]
        writable: Option<String>,
        /// With --box: the box's working directory (default: the project root)
        #[arg(long, value_name = "PATH")]
        cwd: Option<PathBuf>,
        /// Passed to run (default: configuration sandbox isolation, else userns)
        #[arg(long, value_name = "MODE", value_parser = ["userns", "cgroup", "root"])]
        isolation: Option<String>,
        /// Interactive shell (default: $SHELL, else /bin/bash)
        #[arg(long, value_name = "PATH")]
        shell: Option<String>,
        /// Passed to run: also bind an Eden slot's checkout at this absolute path inside the box
        #[arg(long, value_name = "PATH")]
        checkout_alias: Option<String>,
        /// Passed to run: refuse by name when the spawned process can't be placed in its scope in place, instead of falling back to `systemd-run --scope` and changing the process ID (see `wrkslots run --help`). A slot's box only, not --box
        #[arg(long)]
        require_in_place: bool,
        /// Passed to run (or box): extra absolute or ~/ path left writable, skipped if missing; $USER and $HOME are expanded (repeatable; added to configuration.sandbox.read_write)
        #[arg(long, value_name = "PATH")]
        read_write: Vec<String>,
        /// Output format: text prints the command line; json for a slot prints {command, argv, slot_path, slot_type, isolation, cwd}, plus checkout and checkout_alias for an Eden slot (its cwd is the mount, or the alias); with --box it prints {command, argv, slot_path, isolation, box} with no cwd or slot_type, where slot_path is the box's working directory. argv is the command line as words, without the shell's leading exec, so a caller can spawn it directly and append more words after the COMMAND it ends with
        #[arg(long, value_name = "FORMAT", default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Program to run boxed instead of the interactive shell, after a literal --
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "COMMAND"
        )]
        command: Vec<String>,
    },
    /// Diagnose every active record (owner process, heartbeat, hold) and print one status object per record
    ParseStatus {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// Audit every registered and on-disk slot (verdicts, caches, disk, gate summary)
    ParseAudit {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Resumable cache-accounting state path (default: a project-keyed file below XDG_CACHE_HOME or ~/.cache)
        #[arg(long, value_name = "PATH")]
        cache_census_state: Option<String>,
        /// Maximum cache traversal work units for this invocation
        #[arg(long, value_name = "ENTRIES", default_value_t = 100_000)]
        cache_work_limit: i64,
        /// Cache traversal wall budget in seconds for this invocation
        #[arg(long, value_name = "SECONDS", default_value_t = 5.0)]
        cache_wall_seconds: f64,
        /// Total cache-glob planning time in seconds across every subject (audit plans outside the state lock after a short-lock snapshot)
        #[arg(long, value_name = "SECONDS", default_value_t = 30.0)]
        cache_plan_total_seconds: f64,
        /// Audit every machine's ACTIVE shard instead of only the local machine's
        #[arg(long)]
        all_machines: bool,
    },
    /// Diagnose unpublished or stale-after-rebase HEADs for every checkout on the selected machine
    Unpushed {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Only diagnose this slot
        #[arg(long, value_name = "SLOT")]
        slot: Option<String>,
    },
    /// Diagnose unpublished or stale-after-rebase HEADs, printing the Python `unpushed` output
    UnpushedText {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Only diagnose this slot
        #[arg(long, value_name = "SLOT")]
        slot: Option<String>,
        /// Output format: human prints one row per checkout; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
    },
    /// Diagnose the registry (tolerant status records plus operational findings)
    ParseDoctor {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Override the machine shard (else WRKSLOTS_MACHINE, else the configured machine, where an absent key or the value auto means the short host name)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
        /// Diagnose every machine instead of only the selected machine
        #[arg(long)]
        all_machines: bool,
    },
    /// Diagnose filesystem drift between active rows and managed slot directories
    ParseStorage {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// Diagnose Git drift between active rows and worktree registrations
    ParseStorageGit {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },
    /// Protect one active slot from cleanup and removal (writer; fixture registries only until cutover)
    Hold {
        /// Active slot name
        slot: String,
        /// Why the slot is protected
        #[arg(long, value_name = "TEXT")]
        reason: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Release a slot hold (writer; fixture registries only until cutover)
    Unhold {
        /// Active slot name
        slot: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Refresh one slot's heartbeat for its exact owner (writer; fixture registries only until cutover)
    Heartbeat {
        /// Active slot name
        slot: String,
        /// Recorded agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Recorded live owner PID
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Publish one generation-bound handoff sidecar; a slot finished without a handoff can publish its handoff once, afterwards, and the finish record never changes. The sidecar is immutable once a handoff-read with retirement_enqueued has been recorded for its generation or an owner-release is in effect for it: before either, its owner may supersede its own completed checkpoint with --supersede-own-checkpoint --reason TEXT, which advances the generation and leaves the superseded sidecar on disk (writer; fixture registries only until cutover)
    WriteHandoff {
        /// Active agent slot name
        slot: String,
        /// Recorded agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Recorded live owner PID
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// External handoff file (outside every Git working tree)
        #[arg(long, value_name = "FILE")]
        from_file: PathBuf,
        /// Supersede this generation's own completed write-handoff checkpoint with no retirement-enqueued handoff-read for this generation and no owner-release in effect, and publish at the next generation in the same invocation; requires --reason; the superseded sidecar stays on disk
        #[arg(long)]
        supersede_own_checkpoint: bool,
        /// Why the owner supersedes its own checkpoint; recorded in the event log (required with --supersede-own-checkpoint)
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Give one slot generation back while its owner runs (writer; fixture registries only until cutover)
    Release {
        /// Active agent slot name
        slot: String,
        /// Recorded agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Exact live owner PID
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum Recovery {
    /// Record one coordinator read of a slot's handoff (writer; fixture registries only until cutover)
    ReadHandoff {
        /// Active agent slot name
        slot: String,
        /// Live current coordinator PID recorded with the read event
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Record coordinator authorization as optional read provenance
        #[arg(long)]
        coordinator_authorized: bool,
        /// Deprecated compatibility flag that always refuses
        #[arg(long)]
        adopt_legacy_change: bool,
        /// Exact current generation; accepted only with the deprecated adoption flag
        #[arg(long, value_name = "N")]
        expected_generation: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Bind an unowned slot to its live owner (writer; fixture registries only until cutover)
    Adopt {
        /// Active slot awaiting an owner
        slot: String,
        /// Agent name already recorded on the slot
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Live owner PID to bind
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Transient systemd scope containing --owner-pid (both scope options together)
        #[arg(long, value_name = "UNIT.scope")]
        task_scope_unit: Option<String>,
        /// Lowercase 32-hex systemd InvocationID for --task-scope-unit
        #[arg(long, value_name = "HEX32")]
        task_scope_invocation_id: Option<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Set aside one stranded create journal that recover itself refuses (writer; fixture registries only until cutover)
    QuarantineJournal {
        /// Slot whose create journal is stranded
        slot: String,
        /// Live coordinator PID recorded as the quarantine actor
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// The coordinator authorized setting this journal aside
        #[arg(long)]
        coordinator_authorized: bool,
        /// Why this journal must be set aside instead of recovered
        #[arg(long, value_name = "TEXT")]
        reason: String,
        /// Append the tombstone event and move the journal; without it nothing is changed
        #[arg(long)]
        yes: bool,
        /// Required with --yes: the exact journal path the dry run printed
        #[arg(long, value_name = "PATH")]
        journal: Option<String>,
        /// Required with --yes: the journal digest the dry run printed
        #[arg(long, value_name = "SHA256")]
        journal_sha256: Option<String>,
        /// Output format: human prints the plan lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Hand a slot with a provably dead owner to its live successor (writer; fixture registries only until cutover)
    TransferOwner {
        /// Active slot whose owner died
        slot: String,
        /// Agent name already recorded on the slot (with --reopen and no --to-agent: live agent to record)
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// New agent name to record instead of --agent (starts a new generation, requires a clean tree except that gitignored files transfer with the slot and are reported)
        #[arg(long, value_name = "NAME")]
        to_agent: Option<String>,
        /// Live successor PID to bind
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Coordinator-authorized rebind of a released, unremoved generation; starts a new generation
        #[arg(long)]
        reopen: bool,
        /// Live coordinator PID recorded with a --reopen rebind
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Record that the coordinator authorized this --reopen rebind (required with --reopen)
        #[arg(long)]
        coordinator_authorized: bool,
        /// Why the coordinator rebinds a released generation; recorded in the event log (required with --reopen)
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Record coordinator recovery evidence for a slot with no recorded owner (writer; fixture registries only until cutover)
    RecoverUnboundOwner {
        /// Active slot with no usable owner lease
        slot: String,
        /// Recorded live coordinator PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Current slot generation
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Why owner evidence cannot be recovered
        #[arg(long, value_name = "TEXT")]
        recovery_note: String,
        /// Validation evidence (repeatable)
        #[arg(long, value_name = "TEXT", required = true)]
        validation: Vec<String>,
        /// Known limitation to retain (repeatable)
        #[arg(long, value_name = "TEXT")]
        limitation: Vec<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover one exact absent agent row (writer; fixture registries only until cutover)
    RecoverAbsentAgentRow {
        /// Slot from SLOT=GENERATION=SHA256
        slot: String,
        /// Current slot generation
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Exact source ACTIVE record SHA-256
        #[arg(long, value_name = "SHA256")]
        record_sha256: String,
        /// Apply instead of planning the plan
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover an explicit bounded batch of absent agent rows (writer; fixture registries only until cutover)
    RecoverAbsentAgentRows {
        /// One SLOT=GENERATION=SHA256 row (repeatable)
        #[arg(long, value_name = "ROW")]
        row: Vec<String>,
        /// UTF-8 file with one row per line
        #[arg(long, value_name = "FILE")]
        input: Option<PathBuf>,
        /// Apply instead of planning each plan
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover absent validation rows named by a JSON input file (writer; fixture registries only until cutover)
    RecoverAbsentValidateRows {
        /// JSON input file with the exact rows to recover
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Apply instead of planning
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Output format: text or json
        #[arg(long, value_name = "FORMAT", default_value = "text")]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Salvage and remove one exact unregistered agent worktree (writer; fixture registries only until cutover)
    RecoverOwnerlessAgentWorktree {
        /// Direct child of the managed agent directory
        path: String,
        /// Source repository that registered the worktree
        #[arg(long, value_name = "PATH", required = true)]
        repository: String,
        /// Exact worktree HEAD
        #[arg(long, value_name = "SHA", required = true)]
        head: String,
        /// Branch the worktree has checked out
        #[arg(long, value_name = "BRANCH", conflicts_with = "detached")]
        branch: Option<String>,
        /// The worktree has a detached HEAD contained in a remote branch
        #[arg(long)]
        detached: bool,
        /// Remote name recorded for the worktree
        #[arg(long, value_name = "REMOTE", required = true)]
        remote: String,
        /// SHA-256 of the remote's single fetch URL
        #[arg(long, value_name = "SHA256", required = true)]
        remote_url_sha256: String,
        /// Exact HANDOFF.md digest after the coordinator has read it
        #[arg(long, value_name = "SHA256")]
        handoff_sha256: Option<String>,
        /// Apply instead of planning
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Retire one exact unregistered standalone clone (writer; fixture registries only until cutover)
    RecoverOwnerlessAgentClone {
        /// Direct child of the managed agent directory
        path: String,
        /// Remote for one Git directory inside the clone, as KEY=URL (repeatable)
        #[arg(long = "remote-url", value_name = "KEY=URL")]
        remote_urls: Vec<String>,
        /// Exact HANDOFF digest after the coordinator has read it (repeatable)
        #[arg(long = "handoff-sha256", value_name = "SHA256")]
        handoff_sha256s: Vec<String>,
        /// Delete the gitignored files the plan lists
        #[arg(long)]
        discard_ignored: bool,
        /// Apply instead of planning
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Relocate the exact ownerless agent cache tree (writer; fixture registries only until cutover)
    RecoverOwnerlessAgentCache {
        /// Apply instead of planning
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover one bounded batch of private ownerless validation checkouts (writer; fixture registries only until cutover)
    RecoverOwnerlessValidateBatch {
        /// Project-relative private ownerless validation checkout (repeatable)
        #[arg(long = "checkout", value_name = "PATH")]
        checkouts: Vec<String>,
        /// Absolute frozen validation checkout (repeatable)
        #[arg(long = "frozen-validate-checkout", value_name = "PATH")]
        frozen_validate_checkouts: Vec<String>,
        /// Aligned terminal validation record (repeatable)
        #[arg(long = "completed-record", value_name = "PATH")]
        completed_records: Vec<String>,
        /// Aligned source repository (repeatable)
        #[arg(long = "repository", value_name = "PATH")]
        repositories: Vec<String>,
        /// Proof manifest aligned with each checkout (repeatable)
        #[arg(long = "validation-proof-manifest", value_name = "PATH")]
        validation_proof_manifests: Vec<String>,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Classify retained validation checkouts without removing them (writer; fixture registries only until cutover)
    ClassifyOwnerlessValidateBatch {
        /// Project-relative private ownerless validation checkout (repeatable)
        #[arg(long = "checkout", value_name = "PATH")]
        checkouts: Vec<String>,
        /// Absolute frozen validation checkout (repeatable)
        #[arg(long = "frozen-validate-checkout", value_name = "PATH")]
        frozen_validate_checkouts: Vec<String>,
        /// Aligned terminal validation record (repeatable)
        #[arg(long = "completed-record", value_name = "PATH")]
        completed_records: Vec<String>,
        /// Aligned source repository (repeatable)
        #[arg(long = "repository", value_name = "PATH")]
        repositories: Vec<String>,
        /// Proof manifest aligned with each checkout (repeatable)
        #[arg(long = "validation-proof-manifest", value_name = "PATH")]
        validation_proof_manifests: Vec<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover an explicit bounded batch of absent agent rows, printing the Python output (writer; fixture registries only until cutover)
    RecoverAbsentAgentRowsText {
        /// One SLOT=GENERATION=SHA256 row (repeatable)
        #[arg(long, value_name = "ROW")]
        row: Vec<String>,
        /// UTF-8 file with one row per line
        #[arg(long, value_name = "FILE")]
        input: Option<PathBuf>,
        /// Apply instead of planning each plan
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Output format: human prints the outcome lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover absent validation rows named by a JSON input file, printing the Python output (writer; fixture registries only until cutover)
    RecoverAbsentValidateRowsText {
        /// JSON input file with the exact rows to recover
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Apply instead of planning
        #[arg(long = "apply")]
        apply_mode: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID (required with --apply)
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Output format: human prints the ROW lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Recover one bounded batch of private ownerless validation checkouts, printing the Python output (writer; fixture registries only until cutover)
    RecoverOwnerlessValidateBatchText {
        /// Project-relative private ownerless validation checkout (repeatable)
        #[arg(long = "checkout", value_name = "PATH")]
        checkouts: Vec<String>,
        /// Absolute frozen validation checkout (repeatable)
        #[arg(long = "frozen-validate-checkout", value_name = "PATH")]
        frozen_validate_checkouts: Vec<String>,
        /// Aligned terminal validation record (repeatable)
        #[arg(long = "completed-record", value_name = "PATH")]
        completed_records: Vec<String>,
        /// Aligned source repository (repeatable)
        #[arg(long = "repository", value_name = "PATH")]
        repositories: Vec<String>,
        /// Proof manifest aligned with each checkout (repeatable)
        #[arg(long = "validation-proof-manifest", value_name = "PATH")]
        validation_proof_manifests: Vec<String>,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Output format: human prints the retained lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum Lifecycle {
    /// Classify retained validation checkouts without removing them, printing the Python output (writer; fixture registries only until cutover)
    ClassifyOwnerlessValidateBatchText {
        /// Project-relative private ownerless validation checkout (repeatable)
        #[arg(long = "checkout", value_name = "PATH")]
        checkouts: Vec<String>,
        /// Absolute frozen validation checkout (repeatable)
        #[arg(long = "frozen-validate-checkout", value_name = "PATH")]
        frozen_validate_checkouts: Vec<String>,
        /// Aligned terminal validation record (repeatable)
        #[arg(long = "completed-record", value_name = "PATH")]
        completed_records: Vec<String>,
        /// Aligned source repository (repeatable)
        #[arg(long = "repository", value_name = "PATH")]
        repositories: Vec<String>,
        /// Proof manifest aligned with each checkout (repeatable)
        #[arg(long = "validation-proof-manifest", value_name = "PATH")]
        validation_proof_manifests: Vec<String>,
        /// Output format: human prints the state lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Release one incomplete retained frozen validation checkout on an operator's word, printing the Python output (writer; fixture registries only until cutover)
    ReleaseFrozenIncompleteText {
        /// Absolute standalone frozen validation checkout
        #[arg(
            long = "frozen-validate-checkout",
            value_name = "PATH",
            required = true
        )]
        frozen_validate_checkout: String,
        /// The checkout's terminal run-record, project-relative
        #[arg(long = "completed-record", value_name = "PATH", required = true)]
        completed_record: String,
        /// The run's source repository, project-relative
        #[arg(long = "repository", value_name = "PATH", required = true)]
        repository: String,
        /// Why the checkout holds nothing anyone needs
        #[arg(long, value_name = "TEXT", required = true)]
        reason: String,
        /// Salvage and remove; without it the command is a dry run
        #[arg(long)]
        yes: bool,
        /// The caller asserts it is the recorded coordinator
        #[arg(long)]
        coordinator_authorized: bool,
        /// Stable coordinator process PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// Output format: human prints the plan lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Set, clear, or show the per-host retire freeze (#780)
    Freeze {
        /// Action: set, clear, or status
        #[arg(value_parser = ["set", "clear", "status"])]
        action: String,
        /// Freeze reason words (required for set)
        reason: Vec<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Classify outstanding create journals without locks or writes, printing the Python output
    ClassifyCreateJournals {
        /// Requested slot name the journals must be unrelated to (not needed with --all-kinds)
        slot: Option<String>,
        /// Requested agent name the journals must be unrelated to (not needed with --all-kinds)
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
        /// Report every lifecycle journal (kind, slot, agent, owner PID/state, age, blocks) instead of classifying creates (#1098)
        #[arg(long)]
        all_kinds: bool,
        /// Slot type: agent or validate
        #[arg(long, value_name = "TYPE", default_value = "agent")]
        slot_type: String,
        /// Output format: human prints the journal lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Classify every machine's journals instead of only the local machine's
        #[arg(long)]
        all_machines: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Report or reap stray Git worktree registrations (#775)
    ReapStrayWorktrees {
        /// Additional source repository to census (repeatable)
        #[arg(long, value_name = "PATH")]
        repository: Vec<String>,
        /// Preserve a rescue ref and remove each reapable registration
        #[arg(long = "apply")]
        apply_mode: bool,
        /// Output format: human prints the stray lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Report or reclaim slot-state homes whose slot is already archived (#796)
    ReclaimOrphanState {
        /// Reclaim each reapable orphan home (default: report only)
        #[arg(long = "apply")]
        apply_mode: bool,
        /// Output format: human prints the orphan lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Resume a journal or start bounded ownerless validation cleanup (writer; fixture registries only until cutover)
    Recover {
        /// Live current coordinator PID recorded with recovery
        #[arg(long, value_name = "PID")]
        coordinator_pid: Option<i64>,
        /// With --coordinator-pid and --slot: resume that slot's finish journal as its assigned owner (owner in the invoking ancestry and equal to the recorded owner; the coordinator is recorded by identity, mirroring create's self-binding rule)
        #[arg(long, value_name = "PID")]
        owner_pid: Option<i64>,
        /// Select one exact interrupted create, finish or recycle when multiple scoped journals exist; other recovery kinds remain selected by their singleton journal
        #[arg(long, value_name = "SLOT")]
        slot: Option<String>,
        /// Required when starting ownerless validation cleanup
        #[arg(long)]
        coordinator_authorized: bool,
        /// Discard an incomplete temp write only when its prior durable file is valid
        #[arg(long)]
        discard_partial: bool,
        /// Discard a stale image copy of an interrupted image-backed removal
        #[arg(long)]
        discard_stale_image_copy: bool,
        /// After inspection, rerun a create or recycle hook whose journal status is ambiguously 'running'
        #[arg(long, conflicts_with_all = ["abort_create", "abort_import"])]
        retry_running_hook: bool,
        /// After inspection, remove an incomplete create's unchanged worktrees and branches
        #[arg(long, conflicts_with = "abort_import")]
        abort_create: bool,
        /// Discard an interrupted import-existing journal whose ACTIVE row was never published; no files are changed
        #[arg(long)]
        abort_import: bool,
        /// Compatibility spelling for an ownerless validate-fresh worktree
        #[arg(long, value_name = "PATH")]
        legacy_validate_checkout: Option<String>,
        /// Project-relative unregistered validation Git worktree
        #[arg(long, value_name = "PATH")]
        ownerless_validate_checkout: Option<String>,
        /// Project-relative unregistered validate-cargo directory
        #[arg(long, value_name = "PATH")]
        ownerless_validate_cargo_home: Option<String>,
        /// Absolute frozen validation checkout
        #[arg(long, value_name = "PATH")]
        frozen_validate_checkout: Option<String>,
        /// Project-relative terminal validation record
        #[arg(long, value_name = "PATH")]
        completed_record: Option<String>,
        /// Project-relative source repository
        #[arg(long, value_name = "PATH")]
        repository: Option<String>,
        /// Why no retained run record exists
        #[arg(long, value_name = "TEXT")]
        recovery_note: Option<String>,
        /// Canonical validation proof manifest
        #[arg(long, value_name = "PATH")]
        validation_proof_manifest: Option<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Create linked worktrees and register a slot (writer; fixture registries only until cutover)
    Create {
        /// New slot name
        slot: String,
        /// Slot type: agent or validate
        #[arg(long, value_name = "TYPE")]
        slot_type: String,
        /// Confirm the coordinator assigned this slot
        #[arg(long)]
        coordinator_authorized: bool,
        /// Registered agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Task or work-item identifier
        #[arg(long, value_name = "TASK")]
        task: String,
        /// Short human-readable reason for the slot
        #[arg(long, value_name = "TEXT")]
        purpose: String,
        /// Live owner PID to bind (omit only when the owner will adopt)
        #[arg(long, value_name = "PID")]
        owner_pid: Option<i64>,
        /// Live assigned coordinator PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Source repository as NAME=PATH (repeat once per checkout)
        #[arg(long, value_name = "NAME=PATH")]
        repo: Vec<String>,
        /// Configured Git remote as NAME=REMOTE
        #[arg(long, value_name = "NAME=REMOTE")]
        remote: Vec<String>,
        /// Expected fetch URL as NAME=URL
        #[arg(long, value_name = "NAME=URL")]
        remote_url: Vec<String>,
        /// New local branch as NAME=BRANCH (once per repo)
        #[arg(long, value_name = "NAME=BRANCH")]
        branch: Vec<String>,
        /// Start ref as NAME=REF
        #[arg(long, value_name = "NAME=REF")]
        start: Vec<String>,
        /// Allow attaching an existing pushed local branch not checked out elsewhere
        #[arg(long)]
        attach_branch: bool,
        /// Allow create below the provisioning floor, never below emergency
        #[arg(long)]
        override_disk_floor: bool,
        /// Transient systemd scope containing --owner-pid (both scope options together)
        #[arg(long, value_name = "UNIT.scope")]
        task_scope_unit: Option<String>,
        /// Lowercase 32-hex systemd InvocationID for --task-scope-unit
        #[arg(long, value_name = "HEX32")]
        task_scope_invocation_id: Option<String>,
        /// Include the declared harness repo in this slot (heavy; needs --harness-checkout-reason)
        #[arg(long = "include-harness-checkout-i-know-this-is-heavy")]
        include_harness_checkout: bool,
        /// Why a harness checkout is needed; recorded on the slot
        #[arg(long, value_name = "TEXT")]
        harness_checkout_reason: Option<String>,
        /// Declare this slot offline/provenance-only: skip the create-time remote fetch and run no post-provision hooks (the journal records an empty hook list, so recovery won't run them either and the slot isn't fully provisioned). TEXT is recorded in the slot-created event evidence
        #[arg(long = "offline-reason", value_name = "TEXT")]
        offline_reason: Option<String>,
        /// Storage representation: config, worktree, or image
        #[arg(long, value_name = "KIND", default_value = "config")]
        representation: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Create linked worktrees and register a slot, printing the Python `create` output (writer; fixture registries only until cutover)
    CreateText {
        /// New slot name
        slot: String,
        /// Slot type: agent or validate
        #[arg(long, value_name = "TYPE")]
        slot_type: String,
        /// Confirm the coordinator assigned this slot
        #[arg(long)]
        coordinator_authorized: bool,
        /// Registered agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Task or work-item identifier
        #[arg(long, value_name = "TASK")]
        task: String,
        /// Short human-readable reason for the slot
        #[arg(long, value_name = "TEXT")]
        purpose: String,
        /// Live owner PID to bind (omit only when the owner will adopt)
        #[arg(long, value_name = "PID")]
        owner_pid: Option<i64>,
        /// Live assigned coordinator PID
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Source repository as NAME=PATH (repeat once per checkout)
        #[arg(long, value_name = "NAME=PATH")]
        repo: Vec<String>,
        /// Configured Git remote as NAME=REMOTE
        #[arg(long, value_name = "NAME=REMOTE")]
        remote: Vec<String>,
        /// Expected fetch URL as NAME=URL
        #[arg(long, value_name = "NAME=URL")]
        remote_url: Vec<String>,
        /// New local branch as NAME=BRANCH (once per repo)
        #[arg(long, value_name = "NAME=BRANCH")]
        branch: Vec<String>,
        /// Start ref as NAME=REF
        #[arg(long, value_name = "NAME=REF")]
        start: Vec<String>,
        /// Allow attaching an existing pushed local branch not checked out elsewhere
        #[arg(long)]
        attach_branch: bool,
        /// Allow create below the provisioning floor, never below emergency
        #[arg(long)]
        override_disk_floor: bool,
        /// Transient systemd scope containing --owner-pid (both scope options together)
        #[arg(long, value_name = "UNIT.scope")]
        task_scope_unit: Option<String>,
        /// Lowercase 32-hex systemd InvocationID for --task-scope-unit
        #[arg(long, value_name = "HEX32")]
        task_scope_invocation_id: Option<String>,
        /// Include the declared harness repo in this slot (heavy; needs --harness-checkout-reason)
        #[arg(long = "include-harness-checkout-i-know-this-is-heavy")]
        include_harness_checkout: bool,
        /// Why a harness checkout is needed; recorded on the slot
        #[arg(long, value_name = "TEXT")]
        harness_checkout_reason: Option<String>,
        /// Declare this slot offline/provenance-only: skip the create-time remote fetch and run no post-provision hooks (the journal records an empty hook list, so recovery won't run them either and the slot isn't fully provisioned). TEXT is recorded in the slot-created event evidence
        #[arg(long = "offline-reason", value_name = "TEXT")]
        offline_reason: Option<String>,
        /// Storage representation: config, worktree, or image
        #[arg(long, value_name = "KIND", default_value = "config")]
        representation: String,
        /// Output format: human prints the created lines; json prints the payload
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Record a slot's finish handoff in its active record, refusing a slot that declared outputs nobody collected or whose collected outputs changed since, even under --archive-ignored, because finish verifies the receipt rather than collecting (writer; fixture registries only until cutover)
    Finish {
        /// Active slot whose work is finished
        slot: String,
        /// Recorded agent name
        #[arg(long, value_name = "NAME")]
        agent: String,
        /// Recorded live owner PID
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Command and result evidence (repeatable, at least one)
        #[arg(long, value_name = "TEXT", required = true)]
        validation: Vec<String>,
        /// Known limitation to retain (repeatable)
        #[arg(long, value_name = "TEXT")]
        limitation: Vec<String>,
        /// Finish despite unaccounted commits: bundle and record them (#1364)
        #[arg(long)]
        discard_unaccounted: bool,
        /// Archive gitignored files outside the caches and record them (#1686)
        #[arg(long, conflicts_with = "discard_ignored")]
        archive_ignored: bool,
        /// Record gitignored files outside the caches as discarded (#1686)
        #[arg(long)]
        discard_ignored: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Hand a dead agent's slot to a new agent, keeping its caches (writer; fixture registries only until cutover)
    Recycle {
        /// Active agent slot whose owner died
        slot: String,
        /// Agent name already recorded on the slot
        #[arg(long, value_name = "AGENT")]
        agent: String,
        /// Agent the new generation belongs to; it must own no other active agent slot
        #[arg(long, value_name = "AGENT")]
        to_agent: String,
        /// Task of the new generation
        #[arg(long, value_name = "TASK")]
        task: String,
        /// What the new generation is for
        #[arg(long, value_name = "TEXT")]
        purpose: String,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Record that the coordinator authorized this recycle (required)
        #[arg(long)]
        coordinator_authorized: bool,
        /// Live invoking coordinator PID, recorded in the journal and the event; the slot's original coordinator lease stays
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Start ref for one checkout, resolved from the local refs as they stand (repeatable; default: the checkout's recorded landed ref; recycle fetches nothing, so fetch the remote and its submodules first if it should move)
        #[arg(long, value_name = "CHECKOUT=REF")]
        base: Vec<String>,
        /// Fresh local branch for one checkout, which must not exist (repeatable; default: <to-agent>/<slot>-g<new generation>, with the checkout name appended when a slot holds several)
        #[arg(long, value_name = "CHECKOUT=BRANCH")]
        branch: Vec<String>,
        /// Prove the whole plan and print its manifest, the exact base commit and its local ref's last move and age included; write no archive, journal, branch or row, and fetch nothing
        #[arg(long)]
        dry_run: bool,
        /// Judge everything except owner death and slot use, so a coordinator hears the refusals while the old lane still runs; write no archive, journal, branch or row, and fetch nothing
        #[arg(long)]
        preflight: bool,
        /// The pane shell that may sit in the slot: its process id (the five --allow-shell-* flags name one shell and go together)
        #[arg(long, value_name = "PID", allow_negative_numbers = true)]
        allow_shell_pid: Option<i64>,
        /// The allowed pane shell's start time in clock ticks after boot
        #[arg(long, value_name = "N", allow_negative_numbers = true)]
        allow_shell_start_ticks: Option<i64>,
        /// The boot the allowed pane shell started in
        #[arg(long, value_name = "UUID")]
        allow_shell_boot_id: Option<String>,
        /// The filesystem device of the allowed pane shell's running executable image
        #[arg(long, value_name = "N", allow_negative_numbers = true)]
        allow_shell_executable_device: Option<i64>,
        /// The inode of the allowed pane shell's running executable image
        #[arg(long, value_name = "N", allow_negative_numbers = true)]
        allow_shell_executable_inode: Option<i64>,
        /// Print the plan or the result as JSON on stdout, refusals included
        #[arg(long)]
        json: bool,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Bootstrap the selected machine's shard pair and event log (writer; fixture registries only until cutover)
    EnsureStates {
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Parse a .wrkslots.yml document (the strict subset or JSON) and print it as canonical JSON
    ParseConfig {
        /// Configuration document to parse; it is never modified
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
    },
    /// Print the normal end-to-end workflow (Python `quickstart`)
    Quickstart,
    /// Inspect handoff-read slots awaiting safe retirement (Python `retirement-queue`)
    RetirementQueue {
        /// Output format: human or json
        #[arg(long, value_name = "FORMAT", default_value = "human", value_parser = ["human", "json"])]
        format: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Register already-created live worktrees (writer; fixture registries only until cutover)
    Register {
        /// Existing managed slot name
        slot: String,
        /// Type recorded at registration: agent or validate
        #[arg(long, value_name = "TYPE")]
        slot_type: Option<String>,
        /// Confirm that the coordinator authorized this registration
        #[arg(long)]
        coordinator_authorized: bool,
        /// Registered agent name
        #[arg(long, value_name = "AGENT")]
        agent: String,
        /// Task or work-item identifier
        #[arg(long, value_name = "TASK")]
        task: String,
        /// Short human-readable reason for the slot
        #[arg(long, value_name = "TEXT")]
        purpose: String,
        /// Live owner PID to bind
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Live coordinator PID to bind
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Confirm that the named worktrees are currently owned and in use
        #[arg(long)]
        verified_live: bool,
        /// Source repository as NAME=PATH (repeat once per checkout)
        #[arg(long, value_name = "NAME=PATH")]
        repo: Vec<String>,
        /// Configured Git remote as NAME=REMOTE
        #[arg(long, value_name = "NAME=REMOTE")]
        remote: Vec<String>,
        /// Expected fetch URL as NAME=URL
        #[arg(long, value_name = "NAME=URL")]
        remote_url: Vec<String>,
        /// Transient systemd scope containing --owner-pid (both scope options together)
        #[arg(long, value_name = "UNIT.scope")]
        task_scope_unit: Option<String>,
        /// Lowercase 32-hex systemd InvocationID for --task-scope-unit
        #[arg(long, value_name = "HEX32")]
        task_scope_invocation_id: Option<String>,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Void a handoff-read retirement entry and rebind the slot to its live agent (writer; fixture registries only until cutover)
    SupersedeHandoff {
        /// Active slot whose handoff-read entry is superseded
        slot: String,
        /// Live agent name to record on the slot
        #[arg(long, value_name = "AGENT")]
        agent: String,
        /// Live new-owner PID to bind
        #[arg(long, value_name = "PID")]
        owner_pid: i64,
        /// Current slot generation; refuses stale callers
        #[arg(long, value_name = "N")]
        expected_generation: i64,
        /// Live coordinator PID recorded with the supersession
        #[arg(long, value_name = "PID")]
        coordinator_pid: i64,
        /// Record that the coordinator authorized this supersession (required)
        #[arg(long)]
        coordinator_authorized: bool,
        /// Why the lane supersedes the handoff; recorded in the event log
        #[arg(long, value_name = "TEXT")]
        reason: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
    /// Convert or regenerate .wrkslots.yml (writer; fixture registries only until cutover)
    Config {
        #[command(subcommand)]
        action: Option<ConfigCommand>,
    },
    /// Partition reconstructed decisions into a bounded, non-executing pressure report
    Plan {
        /// Existing disposable SQLite index
        #[arg(long, value_name = "FILE")]
        index: PathBuf,
        /// Future eligibility target; currently zero rows can pass the rollout gates
        #[arg(long, default_value_t = 0)]
        target_bytes: u64,
        /// Optional stricter future-candidate count; indexed configuration remains the ceiling
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ConfigCommand {
    /// Rewrite the configuration as literate YAML or as JSON
    Convert {
        /// Format to write: yaml or json
        #[arg(long = "to", value_name = "FORMAT", value_parser = ["yaml", "json"])]
        target: String,
        /// Project root containing .wrkslots.yml; discovered from the cwd when omitted
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
        /// Machine shard override (else WRKSLOTS_MACHINE, else the configured machine)
        #[arg(long, value_name = "NAME")]
        machine: Option<String>,
    },
}

#[derive(Serialize)]
struct CliSummary<'a> {
    machine: &'a str,
    replay_count: u64,
    tip_sha256: &'a str,
    // Revisions legitimately span all of u64. JSON strings prevent consumers
    // backed by binary64 numbers from silently rounding them.
    active_revision: String,
    active_count: u64,
    archive_revision: String,
    archive_count: u64,
}

impl<'a> From<&'a ReplaySummary> for CliSummary<'a> {
    fn from(summary: &'a ReplaySummary) -> Self {
        Self {
            machine: &summary.machine,
            replay_count: summary.replay_count,
            tip_sha256: &summary.tip_sha256,
            active_revision: summary.active_revision.to_string(),
            active_count: summary.active_count,
            archive_revision: summary.archive_revision.to_string(),
            archive_count: summary.archive_count,
        }
    }
}

const QUICKSTART: &str = r##"wrkslots manages durable agent and validation worktree slots.

1. Initialize the project once. The running command is project-owned and is called with the agent
   name. It must return 0 for dead, 1 for alive, or 2 when it cannot determine the answer. init
   writes .wrkslots.yml as literate YAML with a comment above every key (older JSON projects
   still load; `wrkslots config convert --to yaml` converts them).

     wrkslots init . --worktrees-dir worktrees/slots --liveness-command tools/agent-liveness.py

2. Create a new linked worktree and branch from an existing source repository. The repository's
   configured origin is used by default; add --remote product=upstream to choose another remote,
   and add --remote-url product=URL when the caller must verify its fetch URL.

     wrkslots create slot01 \
       --slot-type agent --coordinator-authorized \
       --agent codex-1 --task task-123 --purpose "fix parser" \
       --coordinator-pid "$COORDINATOR_PID" --owner-pid "$OWNER_PID" \
       --repo product=product --branch product=codex/fix-parser

3. The exact recorded owner refreshes its heartbeat while working.

     wrkslots heartbeat slot01 \
       --agent codex-1 --owner-pid "$OWNER_PID" --expected-generation 1

4. Before exiting, the owner may record a clean handoff. Finish accounts for every branch commit (landed, open, or unaccounted) and refuses while any is unaccounted. This retains the slot.

     wrkslots write-handoff slot01 \
       --agent codex-1 --owner-pid "$OWNER_PID" --expected-generation 1 \
       --from-file /path/to/HANDOFF.md

     wrkslots finish slot01 \
       --agent codex-1 --owner-pid "$OWNER_PID" --expected-generation 1 \
       --validation "make test: pass"

   An owner that is done with the slot but keeps running gives it back after writing the
   handoff. The release is bound to that owner process, the generation, the current heartbeat,
   and the handoff digest. It stops this generation's heartbeat, and removal then no longer waits
   for the owner to exit or for the time-to-live. Leave the slot first: removal still refuses
   while any process, the owner included, uses it.

     wrkslots release slot01 \
       --agent codex-1 --owner-pid "$OWNER_PID" --expected-generation 1

5. Reading a handoff prints its exact contents and enqueues that generation without removing it.

     wrkslots read-handoff slot01 \
       --coordinator-pid "$CURRENT_COORDINATOR_PID"

6. After the registered running command and exact process identity prove the owner dead, and the
   recorded time-to-live expires without renewal, any later coordinator may remove the slot. A
   slot its owner released needs only the handoff read from step 5.
   Agent slots preserve dirty and unpushed work first; validate slots skip salvage. Salvage never
   stages a HANDOFF* file, and it pushes only to remotes listed in salvage_push_remotes. Work on
   any other remote is kept in a self-contained Git bundle under <control>/wrkslots-salvage/ (or
   under --salvage-archive-root), and removal begins only after the bundle and receipt pass
   readback checks. If a push to an allowed remote refuses and an operator explicitly approves
   durable local custody, pass an existing absolute directory outside the project.

     wrkslots remove slot01 \
       --coordinator-pid "$CURRENT_COORDINATOR_PID" --expected-generation 1

   Add `--salvage-archive-root "$HOME/temp/agent_checkouts"` to that remove command to enable
   this fallback for a refused push. A proxy or connection failure doesn't need the flag in
   the Python edition: once the outage repeats without redirects, each checkout is bundled
   under the control directory and deletion re-verifies that exact bundle.

If a create or removal is interrupted, preserve all paths and run:

     wrkslots recover --coordinator-pid "$CURRENT_COORDINATOR_PID"

Box a command or agent to a slot (plain or image-backed alike): per-slot limits, a fresh /tmp,
the real $HOME read-only under a per-slot private layer, and only the slot, its Git directories,
the project's outputs (ai_docs, experiments), and shared harness state writable. `init` writes
every default into the configuration's sandbox section; inspect it with `sandbox show-config`.

     wrkslots run slot01 -- make test
     wrkslots run slot01 --isolation root -- HARNESS ...   # root-built view, no setuid gain (no_new_privs)
     wrkslots shell-command slot01 --format json            # for agent launchers: line + argv
     wrkslots sandbox write-defaults                        # older projects: add missing keys

Box a (sub)coordinator that creates slots and launches subagents into them: the same view,
but every slot, the registry, and the slots' Git directories writable (--writable project: the
whole project root), with no slot. Image slots it creates are mounted on the host.

     wrkslots box --isolation root --cwd worktrees -- HARNESS ...
     wrkslots shell-command --box --cwd worktrees --format json   # for agent launchers

Use `wrkslots COMMAND --help` for the exact effects and inputs of one command.
"##;

/// Words after the first literal `--` in the process arguments, for
/// handlers that must know which side of `--` a word was on (the
/// Python CLI keeps the same raw arguments for this).
fn after_separator() -> Vec<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().position(|arg| arg == "--") {
        Some(index) => args[index + 1..].to_vec(),
        None => Vec::new(),
    }
}

/// Python command spellings whose wrkslotsd command has another name.
const PY_RENAMED: &[(&str, &str)] = &[
    ("status", "status-text"),
    ("doctor", "doctor-text"),
    ("audit", "audit-text"),
    ("unpushed", "unpushed-text"),
    ("create", "create-text"),
    (
        "recover-absent-agent-rows",
        "recover-absent-agent-rows-text",
    ),
    (
        "recover-absent-validate-rows",
        "recover-absent-validate-rows-text",
    ),
    (
        "recover-ownerless-validate-batch",
        "recover-ownerless-validate-batch-text",
    ),
    (
        "classify-ownerless-validate-batch",
        "classify-ownerless-validate-batch-text",
    ),
    (
        "release-frozen-incomplete",
        "release-frozen-incomplete-text",
    ),
];

/// Python spellings the Rust edition already serves under the same name.
const PY_IDENTITY: &[&str] = &[
    "adopt",
    "classify-create-journals",
    "config",
    "finish",
    "freeze",
    "heartbeat",
    "hold",
    "quarantine-journal",
    "quickstart",
    "read-handoff",
    "reap-stray-worktrees",
    "reclaim-orphan-state",
    "recover",
    "recover-absent-agent-row",
    "recover-ownerless-agent-cache",
    "recover-ownerless-agent-clone",
    "recover-ownerless-agent-worktree",
    "recover-unbound-owner",
    "recycle",
    "register",
    "release",
    "remove",
    "retirement-queue",
    "shell-command",
    "slot-blockers",
    "supersede-handoff",
    "transfer-owner",
    "unhold",
    "write-handoff",
];

/// Python commands with no Rust port yet; compat mode refuses them by name.
const PY_ONLY: &[&str] = &[
    "box",
    "capture-remote-proof",
    "clean-caches",
    "host-alias",
    "image",
    "import-existing",
    "init",
    "limits",
    "migrate",
    // Declared outputs stay Python: this edition only verifies the
    // receipt collect left, at finish, remove, recycle, and blockers.
    "outputs",
    "recover-tail-event",
    "relocate-repository",
    "reservation-image",
    "remove-agent-batch",
    "remove-validate-batch",
    "retire-pending",
    "run",
    "sandbox",
    "strict-provision",
    "ttl-teardown",
    // Warm requests and reports stay Python; this edition only reads
    // the deadline in its retirement queue.
    "warm",
    "worktrees-image",
];

type PyCompatTranslation = Option<(Vec<String>, Option<String>)>;

fn py_flag_present(head: &[String], flag: &str) -> bool {
    head.iter()
        .any(|arg| arg == flag || arg.starts_with(&format!("{flag}=")))
}

/// Whether this invocation speaks the Python CLI: routed as the
/// wrkslots Rust edition, leading Python globals, or a spelling no
/// working native call can mean.
fn py_compat_triggered(rest: &[String], leading_globals: bool, routed: bool) -> bool {
    if routed || leading_globals {
        return true;
    }
    let Some(cmd) = rest.first().map(String::as_str) else {
        return false;
    };
    match cmd {
        "doctor"
        | "audit"
        | "image"
        | "sandbox"
        | "limits"
        | "worktrees-image"
        | "reservation-image"
        | "release-frozen-incomplete" => true,
        "status" => !py_flag_present(rest, "--index"),
        "create"
        | "unpushed"
        | "recover-absent-agent-rows"
        | "recover-absent-validate-rows"
        | "recover-ownerless-validate-batch"
        | "classify-ownerless-validate-batch" => py_flag_present(rest, "--format"),
        _ => false,
    }
}

/// One command's arguments split at the first literal `--`: the
/// head this command parses, and the tail from the separator on,
/// which is the caller's own command and rides through verbatim.
fn split_separator(tail: &[String]) -> (&[String], &[String]) {
    let split = tail
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(tail.len());
    tail.split_at(split)
}

/// A translated argv with the project globals on the end of the head,
/// never past the separator. Every branch goes through here, the
/// families included: appending `--root` to the whole list handed it
/// to a boxed harness and left the reader to discover the project
/// from the cwd, and a family action with a tail had the same hole.
/// With no separator the argv is exactly the one the branches built
/// before, globals last.
fn translated_argv(
    program: &str,
    command: String,
    tail: &[String],
    project_root: Option<String>,
    machine: Option<String>,
) -> Vec<String> {
    let (head, separator_tail) = split_separator(tail);
    let mut out: Vec<String> = vec![program.to_string(), command];
    out.extend(head.iter().cloned());
    if let Some(root) = project_root {
        out.push("--root".to_string());
        out.push(root);
    }
    if let Some(machine) = machine {
        out.push("--machine".to_string());
        out.push(machine);
    }
    out.extend(separator_tail.iter().cloned());
    out
}

/// Translate exact Python-CLI argv to wrkslotsd argv (#562 P10).
/// `Ok(None)` keeps the native wrkslotsd surface unchanged; a covered
/// Python spelling returns the translated argv plus any `--wait-lock`
/// value for `WRKSLOTS_WAIT_LOCK`; unported spellings refuse by name.
fn translate_python_argv(args: Vec<String>) -> Result<PyCompatTranslation, String> {
    let routed = std::env::var_os("WRKSLOTS_PYCOMPAT").is_some();
    translate_python_argv_routed(args, routed)
}

fn translate_python_argv_routed(
    args: Vec<String>,
    routed: bool,
) -> Result<PyCompatTranslation, String> {
    let mut project_root: Option<String> = None;
    let mut machine: Option<String> = None;
    let mut wait_lock: Option<String> = None;
    let mut allow_existing = false;
    let mut userguide = false;
    let mut i = 1usize;
    while i < args.len() {
        let token = args[i].clone();
        let (slot, inline): (&str, Option<String>) =
            if let Some(v) = token.strip_prefix("--project-root=") {
                ("root", Some(v.to_string()))
            } else if token == "--project-root" {
                ("root", None)
            } else if let Some(v) = token.strip_prefix("--machine=") {
                ("machine", Some(v.to_string()))
            } else if token == "--machine" {
                ("machine", None)
            } else if let Some(v) = token.strip_prefix("--wait-lock=") {
                ("wait", Some(v.to_string()))
            } else if token == "--wait-lock" {
                ("wait", None)
            } else if token == "--allow-existing-unregistered-worktrees" {
                allow_existing = true;
                i += 1;
                continue;
            } else if token == "--userguide" {
                userguide = true;
                i += 1;
                continue;
            } else {
                break;
            };
        let value = match inline {
            Some(value) => {
                i += 1;
                value
            }
            None => {
                if i + 1 >= args.len() {
                    return Ok(None);
                }
                let value = args[i + 1].clone();
                i += 2;
                value
            }
        };
        match slot {
            "root" => project_root = Some(value),
            "machine" => machine = Some(value),
            _ => wait_lock = Some(value),
        }
    }
    let rest: Vec<String> = args[i..].to_vec();
    if !py_compat_triggered(&rest, i > 1, routed) {
        return Ok(None);
    }
    if userguide {
        return Err("--userguide stays with the Python edition in this slice".to_string());
    }
    if allow_existing {
        return Err(
            "--allow-existing-unregistered-worktrees stays with the Python edition in this slice"
                .to_string(),
        );
    }
    let Some(cmd) = rest.first().cloned() else {
        return Ok(None);
    };
    // The image family is wired one action at a time (#1095/#1116):
    // `image status` runs here; the other actions refuse by name.
    if cmd == "image" {
        return match rest.get(1).map(String::as_str) {
            Some(action @ ("set-default" | "trim" | "grow" | "mount" | "unmount" | "convert")) => {
                let out = translated_argv(
                    &args[0],
                    format!("image-{action}"),
                    &rest[2..],
                    project_root,
                    machine,
                );
                Ok(Some((out, wait_lock)))
            }
            Some("status") => {
                let out = translated_argv(
                    &args[0],
                    "image-status".to_string(),
                    &rest[2..],
                    project_root,
                    machine,
                );
                Ok(Some((out, wait_lock)))
            }
            _ => Err("'image' stays with the Python edition in this slice".to_string()),
        };
    }
    // Likewise one `sandbox` action at a time (#1101):
    // `sandbox show-config` runs here; write actions refuse by name.
    if cmd == "sandbox" {
        return match rest.get(1).map(String::as_str) {
            Some("show-config") => {
                let out = translated_argv(
                    &args[0],
                    "sandbox-show-config".to_string(),
                    &rest[2..],
                    project_root,
                    machine,
                );
                Ok(Some((out, wait_lock)))
            }
            _ => Err("'sandbox' stays with the Python edition in this slice".to_string()),
        };
    }
    // `limits show` is a reader and runs here (#1112); `apply` and
    // `clear` are writers and refuse by name until the writers phase.
    if cmd == "limits" {
        return match rest.get(1).map(String::as_str) {
            Some("show") => {
                let out = translated_argv(
                    &args[0],
                    "limits-show".to_string(),
                    &rest[2..],
                    project_root,
                    machine,
                );
                Ok(Some((out, wait_lock)))
            }
            _ => Err("'limits' stays with the Python edition in this slice".to_string()),
        };
    }
    // The worktrees-image family is wired (#1141/#1291);
    // migrate-layout and unbind stay Python for now.
    if cmd == "worktrees-image" {
        return match rest.get(1).map(String::as_str) {
            Some(
                action @ ("status" | "create" | "mount" | "unmount" | "grow" | "trim" | "migrate"),
            ) => {
                let out = translated_argv(
                    &args[0],
                    format!("worktrees-image-{action}"),
                    &rest[2..],
                    project_root,
                    machine,
                );
                Ok(Some((out, wait_lock)))
            }
            _ => Err("'worktrees-image' stays with the Python edition in this slice".to_string()),
        };
    }
    if cmd == "remove"
        && split_separator(&rest[1..])
            .0
            .iter()
            .any(|arg| arg == "--validate-complete" || arg == "--retire-absent-row")
    {
        // Validation removal and absent-row retirement stay with
        // the Python edition; refuse by name instead of clap's
        // unknown-argument error.
        return Err(
            "remove --validate-complete and --retire-absent-row stay with the Python edition"
                .to_string(),
        );
    }
    if PY_ONLY.contains(&cmd.as_str()) {
        return Err(format!(
            "'{cmd}' stays with the Python edition in this slice"
        ));
    }
    let renamed = PY_RENAMED
        .iter()
        .find(|(py, _)| *py == cmd)
        .map(|(_, rust)| (*rust).to_string());
    if renamed.is_none() && !PY_IDENTITY.contains(&cmd.as_str()) {
        return Ok(None);
    }
    let tail: Vec<String> = rest[1..].to_vec();
    let (head, _separator_tail) = split_separator(&tail);
    if cmd == "status" && py_flag_present(head, "--verbose") {
        return Err("status --verbose stays with the Python edition in this slice".to_string());
    }
    if cmd == "recover-ownerless-agent-worktree" {
        for flag in ["--abandon-prepared", "--journal-sha256", "--reason"] {
            if py_flag_present(head, flag) {
                return Err(format!(
                    "recover-ownerless-agent-worktree {flag} stays with the Python edition in this slice"
                ));
            }
        }
    }
    for flag in ["--image-ceiling-gib", "--image-state-ceiling-gib"] {
        if cmd == "create" && py_flag_present(head, flag) {
            return Err(format!(
                "create {flag} stays with the Python edition in this slice"
            ));
        }
    }
    // quickstart ignores the project globals in Python too.
    let (project_root, machine) = if cmd == "quickstart" {
        (None, None)
    } else {
        (project_root, machine)
    };
    let out = translated_argv(
        &args[0],
        renamed.unwrap_or(cmd.clone()),
        &tail,
        project_root,
        machine,
    );
    Ok(Some((out, wait_lock)))
}

/// Parse process arguments, print one JSON summary, and return a process code.
pub fn run() -> u8 {
    if std::env::var_os("WRKSLOTS_RELAY_HOST").is_some() {
        std::env::remove_var("WRKSLOTS_RELAY_HOST");
        return crate::relay::host_entry();
    }
    crate::ensure_states::take_reader_reentry_claim();
    let argv: Vec<String> = std::env::args().collect();
    let raw_arguments: Vec<String> = argv.iter().skip(1).cloned().collect();
    let command = match translate_python_argv(argv) {
        Ok(Some((translated, wait_lock))) => {
            if let Some(wait) = wait_lock {
                std::env::set_var("WRKSLOTS_WAIT_LOCK", wait);
            }
            match Cli::try_parse_from(translated) {
                Ok(cli) => cli.command,
                Err(error) => error.exit(),
            }
        }
        Ok(None) => Cli::parse().command,
        Err(error) => {
            eprintln!("wrkslotsd: {error}");
            return 1;
        }
    };
    if let Some(verb) = relay_command_verb(&command) {
        if crate::image_dispatch::current_box_kind() == crate::image_ops::BoxKind::Slot {
            let from_file = match &command {
                Command::Readers(Readers::WriteHandoff { from_file, .. }) => {
                    Some(from_file.clone())
                }
                _ => None,
            };
            return crate::relay::shim(verb, &raw_arguments, from_file.as_deref());
        }
    }
    dispatch(command)
}

pub(crate) fn relay_command_verb(command: &Command) -> Option<&'static str> {
    match command {
        Command::Readers(Readers::Heartbeat { .. }) => Some("heartbeat"),
        Command::Readers(Readers::WriteHandoff { .. }) => Some("write-handoff"),
        Command::Readers(Readers::Release { .. }) => Some("release"),
        Command::Recovery(Recovery::Adopt { .. }) => Some("adopt"),
        Command::Recovery(Recovery::TransferOwner { .. }) => Some("transfer-owner"),
        _ => None,
    }
}

pub(crate) fn relay_command_slot_owner(command: &Command) -> Option<(String, i64)> {
    match command {
        Command::Readers(Readers::Heartbeat {
            slot, owner_pid, ..
        })
        | Command::Readers(Readers::WriteHandoff {
            slot, owner_pid, ..
        })
        | Command::Readers(Readers::Release {
            slot, owner_pid, ..
        }) => Some((slot.clone(), *owner_pid)),
        Command::Recovery(Recovery::Adopt {
            slot, owner_pid, ..
        })
        | Command::Recovery(Recovery::TransferOwner {
            slot, owner_pid, ..
        }) => Some((slot.clone(), *owner_pid)),
        _ => None,
    }
}

pub(crate) fn relay_command_root_machine(command: &Command) -> (Option<PathBuf>, Option<String>) {
    match command {
        Command::Readers(Readers::Heartbeat { root, machine, .. })
        | Command::Readers(Readers::WriteHandoff { root, machine, .. })
        | Command::Readers(Readers::Release { root, machine, .. }) => {
            (root.clone(), machine.clone())
        }
        Command::Recovery(Recovery::Adopt { root, machine, .. })
        | Command::Recovery(Recovery::TransferOwner { root, machine, .. }) => {
            (root.clone(), machine.clone())
        }
        _ => (None, None),
    }
}

pub(crate) fn parse_relay_command(raw_arguments: &[String]) -> Result<Command, String> {
    let mut argv = vec!["wrkslotsd".to_string()];
    argv.extend(raw_arguments.iter().cloned());
    let translated = match translate_python_argv(argv)? {
        Some((translated, wait_lock)) => {
            if let Some(wait) = wait_lock {
                std::env::set_var("WRKSLOTS_WAIT_LOCK", wait);
            }
            translated
        }
        None => {
            let mut native = vec!["wrkslotsd".to_string()];
            native.extend(raw_arguments.iter().cloned());
            native
        }
    };
    Cli::try_parse_from(translated)
        .map(|cli| cli.command)
        .map_err(|error| error.to_string())
}

/// The reservation writer gate's verb for one command, or None for a
/// reader (#2814 S1). Exhaustive on purpose: a new variant does not
/// compile until it is classified here, so no mutating, run, shell,
/// image, or removal verb can slip past the gate by addition.
/// `run`, `box`, `init`, and the other Python-only spellings never
/// reach dispatch (`PY_ONLY` refuses them by name in translation);
/// `adopt-checkout` likewise refuses unconditionally in dispatch.
/// `rebuild` writes only the disposable observer index named on its
/// command line, from an explicit events directory, and loads no
/// project configuration. Report-only forms (`freeze status`,
/// reap/reclaim without `--apply`, `recycle --dry-run`/`--preflight`) stay readers:
/// a dry run fetches under the mutation locks, as `unpushed` does, but
/// it writes no registry state.
pub(crate) fn reservation_writer_verb(command: &Command) -> Option<&'static str> {
    match command {
        Command::Writers(Writers::ImageSetDefault { .. }) => Some("image-set-default"),
        Command::Writers(Writers::ImageTrim { .. }) => Some("image-trim"),
        Command::Writers(Writers::ImageMount { .. }) => Some("image-mount"),
        Command::Writers(Writers::ImageUnmount { .. }) => Some("image-unmount"),
        Command::Writers(Writers::ImageGrow { .. }) => Some("image-grow"),
        Command::Writers(Writers::WorktreesImageCreate { .. }) => Some("worktrees-image-create"),
        Command::Writers(Writers::WorktreesImageMount { .. }) => Some("worktrees-image-mount"),
        Command::Writers(Writers::WorktreesImageUnmount { .. }) => Some("worktrees-image-unmount"),
        Command::Writers(Writers::WorktreesImageGrow { .. }) => Some("worktrees-image-grow"),
        Command::Writers(Writers::WorktreesImageTrim { .. }) => Some("worktrees-image-trim"),
        Command::Writers(Writers::WorktreesImageMigrate { .. }) => Some("worktrees-image-migrate"),
        Command::Writers(Writers::ImageConvert { .. }) => Some("image-convert"),
        Command::Writers(Writers::AdoptCheckout { .. }) => Some("adopt-checkout"),
        Command::Writers(Writers::Remove { .. }) => Some("remove"),
        Command::Writers(Writers::SlotBlockers { .. }) => None,
        Command::Writers(Writers::Rebuild { .. }) => None,
        Command::Writers(Writers::Status { .. }) => None,
        Command::Writers(Writers::Explain { .. }) => None,
        Command::Writers(Writers::ValidateConfig { .. }) => None,
        Command::Writers(Writers::ParseState { .. }) => None,
        Command::Writers(Writers::ParseArchive { .. }) => None,
        Command::Writers(Writers::ParseHandoff { .. }) => None,
        Command::Writers(Writers::ParseHold { .. }) => None,
        Command::Writers(Writers::ParseJournal { .. }) => None,
        Command::Writers(Writers::ParseStates { .. }) => None,
        Command::Writers(Writers::ParseGlobal { .. }) => None,
        Command::Writers(Writers::ParseHolds { .. }) => None,
        Command::Writers(Writers::ParseJournals { .. }) => None,
        Command::Writers(Writers::StatusText { .. }) => None,
        Command::Readers(Readers::ShellCommand { .. }) => Some("shell-command"),
        Command::Readers(Readers::Hold { .. }) => Some("hold"),
        Command::Readers(Readers::Unhold { .. }) => Some("unhold"),
        Command::Readers(Readers::Heartbeat { .. }) => Some("heartbeat"),
        Command::Readers(Readers::WriteHandoff { .. }) => Some("write-handoff"),
        Command::Readers(Readers::Release { .. }) => Some("release"),
        Command::Readers(Readers::DoctorText { .. }) => None,
        Command::Readers(Readers::LimitsShow { .. }) => None,
        Command::Readers(Readers::SandboxShowConfig { .. }) => None,
        Command::Readers(Readers::ImageStatus { .. }) => None,
        Command::Readers(Readers::WorktreesImageStatus { .. }) => None,
        Command::Readers(Readers::AuditText { .. }) => None,
        Command::Readers(Readers::ParseStatus { .. }) => None,
        Command::Readers(Readers::ParseAudit { .. }) => None,
        Command::Readers(Readers::Unpushed { .. }) => None,
        Command::Readers(Readers::UnpushedText { .. }) => None,
        Command::Readers(Readers::ParseDoctor { .. }) => None,
        Command::Readers(Readers::ParseStorage { .. }) => None,
        Command::Readers(Readers::ParseStorageGit { .. }) => None,
        Command::Recovery(Recovery::ReadHandoff { .. }) => Some("read-handoff"),
        Command::Recovery(Recovery::Adopt { .. }) => Some("adopt"),
        Command::Recovery(Recovery::QuarantineJournal { .. }) => Some("quarantine-journal"),
        Command::Recovery(Recovery::TransferOwner { .. }) => Some("transfer-owner"),
        Command::Recovery(Recovery::RecoverUnboundOwner { .. }) => Some("recover-unbound-owner"),
        Command::Recovery(Recovery::RecoverAbsentAgentRow { .. }) => {
            Some("recover-absent-agent-row")
        }
        Command::Recovery(Recovery::RecoverAbsentAgentRows { .. }) => {
            Some("recover-absent-agent-rows")
        }
        Command::Recovery(Recovery::RecoverAbsentValidateRows { .. }) => {
            Some("recover-absent-validate-rows")
        }
        Command::Recovery(Recovery::RecoverOwnerlessAgentWorktree { .. }) => {
            Some("recover-ownerless-agent-worktree")
        }
        Command::Recovery(Recovery::RecoverOwnerlessAgentClone { .. }) => {
            Some("recover-ownerless-agent-clone")
        }
        Command::Recovery(Recovery::RecoverOwnerlessAgentCache { .. }) => {
            Some("recover-ownerless-agent-cache")
        }
        Command::Recovery(Recovery::RecoverOwnerlessValidateBatch { .. }) => {
            Some("recover-ownerless-validate-batch")
        }
        Command::Recovery(Recovery::ClassifyOwnerlessValidateBatch { .. }) => {
            Some("classify-ownerless-validate-batch")
        }
        Command::Recovery(Recovery::RecoverAbsentAgentRowsText { .. }) => {
            Some("recover-absent-agent-rows-text")
        }
        Command::Recovery(Recovery::RecoverAbsentValidateRowsText { .. }) => {
            Some("recover-absent-validate-rows-text")
        }
        Command::Recovery(Recovery::RecoverOwnerlessValidateBatchText { .. }) => {
            Some("recover-ownerless-validate-batch-text")
        }
        Command::Lifecycle(Lifecycle::ClassifyOwnerlessValidateBatchText { .. }) => {
            Some("classify-ownerless-validate-batch-text")
        }
        Command::Lifecycle(Lifecycle::ReleaseFrozenIncompleteText { .. }) => {
            Some("release-frozen-incomplete-text")
        }
        Command::Lifecycle(Lifecycle::Recover { .. }) => Some("recover"),
        Command::Lifecycle(Lifecycle::Create { .. }) => Some("create"),
        Command::Lifecycle(Lifecycle::CreateText { .. }) => Some("create-text"),
        Command::Lifecycle(Lifecycle::Finish { .. }) => Some("finish"),
        Command::Lifecycle(Lifecycle::Recycle {
            dry_run, preflight, ..
        }) => (!*dry_run && !*preflight).then_some("recycle"),
        Command::Lifecycle(Lifecycle::EnsureStates { .. }) => Some("ensure-states"),
        Command::Lifecycle(Lifecycle::Register { .. }) => Some("register"),
        Command::Lifecycle(Lifecycle::SupersedeHandoff { .. }) => Some("supersede-handoff"),
        Command::Lifecycle(Lifecycle::Freeze { action, .. }) => {
            (action.as_str() != "status").then_some("freeze")
        }
        Command::Lifecycle(Lifecycle::ReapStrayWorktrees { apply_mode, .. }) => {
            (*apply_mode).then_some("reap-stray-worktrees")
        }
        Command::Lifecycle(Lifecycle::ReclaimOrphanState { apply_mode, .. }) => {
            (*apply_mode).then_some("reclaim-orphan-state")
        }
        Command::Lifecycle(Lifecycle::Config { action }) => {
            action.as_ref().map(|_| "config-convert")
        }
        Command::Lifecycle(Lifecycle::ClassifyCreateJournals { .. }) => None,
        Command::Lifecycle(Lifecycle::ParseConfig { .. }) => None,
        Command::Lifecycle(Lifecycle::RetirementQueue { .. }) => None,
        Command::Lifecycle(Lifecycle::Plan { .. }) => None,
        Command::Lifecycle(Lifecycle::Quickstart) => None,
    }
}

pub(crate) fn dispatch(command: Command) -> u8 {
    crate::config_validate::arm_reservation_writer_gate(reservation_writer_verb(&command));
    let result: Result<serde_json::Value, crate::ObserverError> = match command {
        Command::Writers(inner) => match inner {
            Writers::Rebuild {
                events_dir,
                index,
                config,
                evidence,
            } => match (config, evidence) {
                (Some(config), Some(evidence)) => {
                    rebuild_policy_index(&events_dir, &index, &config, &evidence)
                }
                (None, None) => rebuild_index(&events_dir, &index),
                _ => unreachable!("clap enforces paired policy inputs"),
            }
            .and_then(|summary| encode_value(&CliSummary::from(&summary))),
            Writers::Status { index } => {
                read_index(&index).and_then(|summary| encode_value(&CliSummary::from(&summary)))
            }
            Writers::Explain { index, slot } => {
                read_decision(&index, &slot).and_then(|decision| encode_value(&decision))
            }
            Writers::ValidateConfig { root, machine } => {
                match crate::config_validate::load_config(root.as_deref(), machine.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseState { root, machine } => {
                match crate::active_state::parse_state(root.as_deref(), machine.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseArchive { root, machine } => {
                match crate::archive_state::parse_archive(root.as_deref(), machine.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseHandoff {
                root,
                machine,
                slot,
            } => {
                match crate::handoff_state::parse_handoff(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseHold {
                root,
                machine,
                slot,
            } => match crate::hold_state::parse_hold(root.as_deref(), machine.as_deref(), &slot) {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ParseJournal {
                root,
                machine,
                name,
            } => {
                match crate::journal_state::parse_journal(
                    root.as_deref(),
                    machine.as_deref(),
                    &name,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseStates { root, machine } => {
                match crate::pair_state::parse_states(root.as_deref(), machine.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseGlobal { root } => {
                match crate::global_state::parse_global(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseHolds { root } => {
                match crate::record_holds::parse_holds(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ParseJournals { root } => {
                match crate::journals_state::parse_journals(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::StatusText {
                root,
                machine,
                all_machines,
                slot,
                format,
            } => match crate::status_state::status_cli(
                root.as_deref(),
                machine.as_deref(),
                all_machines,
                slot.as_deref(),
                format == "human",
            ) {
                Ok((text, exit)) => {
                    print!("{text}");
                    return u8::try_from(exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ImageSetDefault {
                representation,
                root,
                machine,
            } => match crate::image_dispatch::image_set_default_cli(
                root.as_deref(),
                machine.as_deref(),
                &representation,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::WorktreesImageMigrate {
                slot,
                slot_type,
                root,
                machine,
            } => match crate::image_dispatch::wt_migrate_cli(
                root.as_deref(),
                machine.as_deref(),
                &slot_type,
                &slot,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::WorktreesImageCreate {
                path,
                size_bytes,
                root,
                machine,
            } => match crate::image_dispatch::wt_create_cli(
                root.as_deref(),
                machine.as_deref(),
                path.as_deref(),
                size_bytes,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::WorktreesImageMount { root, machine } => {
                match crate::image_dispatch::wt_mount_cli(root.as_deref(), machine.as_deref()) {
                    Ok(outcome) => {
                        print!("{}", outcome.stdout);
                        eprint!("{}", outcome.stderr);
                        return u8::try_from(outcome.exit).unwrap_or(1);
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::WorktreesImageUnmount { root, machine } => {
                match crate::image_dispatch::wt_unmount_cli(root.as_deref(), machine.as_deref()) {
                    Ok(outcome) => {
                        print!("{}", outcome.stdout);
                        eprint!("{}", outcome.stderr);
                        return u8::try_from(outcome.exit).unwrap_or(1);
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::WorktreesImageGrow {
                to_size_bytes,
                root,
                machine,
            } => match crate::image_dispatch::wt_grow_cli(
                root.as_deref(),
                machine.as_deref(),
                to_size_bytes,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::WorktreesImageTrim { root, machine } => {
                match crate::image_dispatch::wt_trim_cli(root.as_deref(), machine.as_deref()) {
                    Ok(outcome) => {
                        print!("{}", outcome.stdout);
                        eprint!("{}", outcome.stderr);
                        return u8::try_from(outcome.exit).unwrap_or(1);
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Writers::ImageMount {
                coordinator_authorized,
                root,
                machine,
            } => match crate::image_dispatch::image_mount_cli(
                root.as_deref(),
                machine.as_deref(),
                coordinator_authorized,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ImageUnmount {
                slot,
                slot_type,
                root,
                machine,
            } => match crate::image_dispatch::image_unmount_cli(
                root.as_deref(),
                machine.as_deref(),
                &slot_type,
                &slot,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ImageGrow {
                slot,
                slot_type,
                ceiling_gib,
                root,
                machine,
            } => match crate::image_dispatch::image_grow_cli(
                root.as_deref(),
                machine.as_deref(),
                &slot_type,
                &slot,
                ceiling_gib,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ImageConvert {
                slot,
                slot_type,
                target,
                root,
                machine,
                ..
            } => match crate::image_dispatch::image_convert_cli(
                root.as_deref(),
                machine.as_deref(),
                &slot_type,
                &slot,
                &target,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::ImageTrim {
                slot,
                slot_type,
                root,
                machine,
            } => match crate::image_dispatch::image_trim_cli(
                root.as_deref(),
                machine.as_deref(),
                &slot_type,
                &slot,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Writers::AdoptCheckout { .. } => {
                eprintln!("wrkslotsd: adopt-checkout stays with the Python edition for now");
                return 1;
            }
            Writers::SlotBlockers {
                slot,
                json,
                root,
                machine,
            } => {
                match crate::remove_write::slot_blockers(root.as_deref(), machine.as_deref(), &slot)
                {
                    Ok(document) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&document).unwrap_or_default()
                            );
                        } else {
                            let blockers = document
                                .get("blockers")
                                .and_then(serde_json::Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if blockers.is_empty() {
                                println!("slot {slot}: no blockers; wrkslots remove would proceed");
                            } else {
                                println!("slot {slot}: {} blocker(s) to removal:", blockers.len());
                                for blocker in &blockers {
                                    let kind = blocker
                                        .get("kind")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or("blocker");
                                    let detail = blocker
                                        .get("detail")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or_default();
                                    match blocker
                                        .get("checkout")
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        Some(checkout) => {
                                            println!("- {kind} [{checkout}]: {detail}")
                                        }
                                        None => println!("- {kind}: {detail}"),
                                    }
                                }
                            }
                        }
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 3;
                    }
                }
            }
            Writers::Remove {
                slot,
                coordinator_pid,
                owner_pid,
                expected_generation,
                root,
                machine,
                archive_ignored,
                discard_ignored,
                archive_unresolvable_private_history,
                discard_rescue_ref_history: _,
                remote_proof,
            } => {
                let ignored_mode = if archive_ignored {
                    crate::remove_write::IgnoredMode::Archive
                } else if discard_ignored {
                    crate::remove_write::IgnoredMode::Discard
                } else {
                    crate::remove_write::IgnoredMode::Refuse
                };
                match crate::remove_write::remove_slot(crate::remove_write::RemoveSlotRequest {
                    root: root.as_deref(),
                    machine_override: machine.as_deref(),
                    slot: &slot,
                    coordinator_pid,
                    owner_pid,
                    expected_generation,
                    ignored_mode,
                    allow_unresolvable: archive_unresolvable_private_history,
                    remote_proof_paths: &remote_proof,
                }) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
        },
        Command::Readers(inner) => match inner {
            Readers::DoctorText {
                quick,
                stray_worktrees,
                repository,
                root,
                machine,
                all_machines,
                format,
            } => match crate::doctor_state::doctor_cli(
                root.as_deref(),
                machine.as_deref(),
                all_machines,
                format == "human",
                quick,
                stray_worktrees,
                &repository,
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::LimitsShow {
                memory_fraction,
                cpu_fraction,
                ..
            } => {
                let (exit, stdout, stderr) =
                    crate::image_dispatch::limits_show_cli(memory_fraction, cpu_fraction);
                print!("{stdout}");
                eprint!("{stderr}");
                return u8::try_from(exit).unwrap_or(1);
            }
            Readers::SandboxShowConfig { root, machine } => {
                match crate::image_dispatch::sandbox_show_config_cli(
                    root.as_deref(),
                    machine.as_deref(),
                ) {
                    Ok((exit, stdout, stderr)) => {
                        print!("{stdout}");
                        eprint!("{stderr}");
                        return u8::try_from(exit).unwrap_or(1);
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::WorktreesImageStatus {
                format,
                root,
                machine,
            } => match crate::image_dispatch::wt_status_cli(
                root.as_deref(),
                machine.as_deref(),
                &format,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::ImageStatus {
                format,
                root,
                machine,
            } => match crate::image_dispatch::image_status_cli(
                root.as_deref(),
                machine.as_deref(),
                &format,
            ) {
                Ok(outcome) => {
                    print!("{}", outcome.stdout);
                    eprint!("{}", outcome.stderr);
                    return u8::try_from(outcome.exit).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::AuditText {
                root,
                machine,
                cache_census_state,
                cache_work_limit,
                cache_wall_seconds,
                cache_plan_total_seconds,
                jobs,
                gate,
                all_machines,
                format,
            } => match if jobs.is_some_and(|count| count < 1) {
                Err("--jobs must be at least 1".to_string())
            } else {
                crate::audit_state::audit_cli(
                    root.as_deref(),
                    machine.as_deref(),
                    crate::audit_state::CensusRequest {
                        state: cache_census_state,
                        work_limit: cache_work_limit,
                        wall_seconds: cache_wall_seconds,
                        plan_total_seconds: cache_plan_total_seconds,
                    },
                    gate,
                    format == "human",
                    all_machines,
                    jobs,
                )
            } {
                Ok((text, code)) => {
                    print!("{text}");
                    return u8::try_from(code).unwrap_or(1);
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::ShellCommand {
                slot,
                slot_type,
                box_mode,
                name,
                writable,
                cwd,
                isolation,
                shell,
                checkout_alias,
                require_in_place,
                read_write,
                format,
                root,
                machine,
                command,
            } => match crate::shell_command_state::shell_command_cli(
                root.as_deref(),
                machine.as_deref(),
                slot.as_deref(),
                slot_type.as_deref(),
                box_mode,
                &name,
                writable.as_deref(),
                cwd.as_deref(),
                isolation.as_deref(),
                shell.as_deref(),
                checkout_alias.as_deref(),
                require_in_place,
                &read_write,
                format == "json",
                &command,
                &after_separator(),
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::ParseStatus { root } => {
                match crate::status_state::parse_status(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::ParseAudit {
                root,
                machine,
                cache_census_state,
                cache_work_limit,
                cache_wall_seconds,
                cache_plan_total_seconds,
                all_machines,
            } => {
                match crate::audit_state::parse_audit(
                    root.as_deref(),
                    machine.as_deref(),
                    crate::audit_state::CensusRequest {
                        state: cache_census_state,
                        work_limit: cache_work_limit,
                        wall_seconds: cache_wall_seconds,
                        plan_total_seconds: cache_plan_total_seconds,
                    },
                    all_machines,
                    None,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::Unpushed {
                root,
                machine,
                slot,
            } => match crate::unpushed_state::unpushed(
                root.as_deref(),
                machine.as_deref(),
                slot.as_deref(),
            ) {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::UnpushedText {
                root,
                machine,
                slot,
                format,
            } => match crate::unpushed_state::unpushed_text(
                root.as_deref(),
                machine.as_deref(),
                slot.as_deref(),
                format == "json",
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::ParseDoctor {
                root,
                machine,
                all_machines,
            } => match crate::doctor_state::parse_doctor(
                root.as_deref(),
                machine.as_deref(),
                all_machines,
            ) {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::ParseStorage { root } => {
                match crate::storage_state::parse_storage(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::ParseStorageGit { root } => {
                match crate::git_storage_state::parse_storage_git(root.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::Hold {
                slot,
                reason,
                root,
                machine,
            } => {
                match crate::hold_write::hold_slot(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &reason,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::Unhold {
                slot,
                root,
                machine,
            } => match crate::hold_write::unhold_slot(root.as_deref(), machine.as_deref(), &slot) {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Readers::Heartbeat {
                slot,
                agent,
                owner_pid,
                expected_generation,
                root,
                machine,
            } => {
                match crate::heartbeat_write::heartbeat(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    owner_pid,
                    expected_generation,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::WriteHandoff {
                slot,
                agent,
                owner_pid,
                expected_generation,
                from_file,
                supersede_own_checkpoint,
                reason,
                root,
                machine,
            } => {
                match crate::handoff_write::write_handoff(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    owner_pid,
                    expected_generation,
                    &from_file,
                    supersede_own_checkpoint,
                    reason.as_deref(),
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Readers::Release {
                slot,
                agent,
                owner_pid,
                expected_generation,
                root,
                machine,
            } => {
                match crate::release_write::release_slot(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    owner_pid,
                    expected_generation,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
        },
        Command::Recovery(inner) => match inner {
            Recovery::ReadHandoff {
                slot,
                coordinator_pid,
                coordinator_authorized,
                adopt_legacy_change,
                expected_generation,
                root,
                machine,
            } => {
                match crate::read_handoff_write::read_handoff(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    coordinator_pid,
                    coordinator_authorized,
                    adopt_legacy_change,
                    expected_generation,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::Adopt {
                slot,
                agent,
                owner_pid,
                expected_generation,
                task_scope_unit,
                task_scope_invocation_id,
                root,
                machine,
            } => {
                match crate::adopt_write::adopt_slot(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    owner_pid,
                    expected_generation,
                    task_scope_unit.as_deref(),
                    task_scope_invocation_id.as_deref(),
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::QuarantineJournal {
                slot,
                coordinator_pid,
                coordinator_authorized,
                reason,
                yes,
                journal,
                journal_sha256,
                format,
                root,
                machine,
            } => {
                match crate::quarantine_write::quarantine_journal(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    coordinator_pid,
                    coordinator_authorized,
                    &reason,
                    yes,
                    journal.as_deref(),
                    journal_sha256.as_deref(),
                    format == "json",
                ) {
                    Ok(text) => {
                        print!("{text}");
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::TransferOwner {
                slot,
                agent,
                to_agent,
                owner_pid,
                expected_generation,
                reopen,
                coordinator_pid,
                coordinator_authorized,
                reason,
                root,
                machine,
            } => {
                match crate::transfer_write::transfer_owner(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    to_agent.as_deref(),
                    owner_pid,
                    expected_generation,
                    reopen,
                    coordinator_pid,
                    coordinator_authorized,
                    reason.as_deref(),
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverUnboundOwner {
                slot,
                coordinator_pid,
                expected_generation,
                recovery_note,
                validation,
                limitation,
                root,
                machine,
            } => {
                match crate::recover_unbound_write::recover_unbound_owner(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    coordinator_pid,
                    expected_generation,
                    &recovery_note,
                    &validation,
                    &limitation,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverAbsentAgentRow {
                slot,
                expected_generation,
                record_sha256,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                match crate::recover_absent_write::recover_absent_agent_row(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    expected_generation,
                    &record_sha256,
                    apply_mode,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverAbsentAgentRows {
                row,
                input,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                match crate::recover_absent_write::recover_absent_agent_rows(
                    root.as_deref(),
                    machine.as_deref(),
                    &row,
                    input.as_deref(),
                    apply_mode,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        let refused = value
                            .get("counts")
                            .and_then(|counts| counts.get("refused"))
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0);
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return if refused > 0 { 1 } else { 0 };
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverAbsentValidateRows {
                input,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                format,
                root,
                machine,
            } => {
                let (refusal, result) =
                    crate::recover_validate_write::recover_absent_validate_rows_wrapped(
                        root.as_deref(),
                        machine.as_deref(),
                        &input,
                        apply_mode,
                        coordinator_authorized,
                        coordinator_pid,
                    );
                match result {
                    Ok(value) => {
                        if format == "json" {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&value).unwrap_or_default()
                            );
                        } else if let Some(rows) =
                            value.get("rows").and_then(|rows| rows.as_array())
                        {
                            for row in rows {
                                println!(
                                    "ROW machine={} slot={} generation={} outcome={} detail={}",
                                    row.get("machine")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default(),
                                    row.get("slot").and_then(|v| v.as_str()).unwrap_or_default(),
                                    row.get("generation")
                                        .and_then(|v| v.as_i64())
                                        .unwrap_or_default(),
                                    row.get("outcome")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default(),
                                    serde_json::to_string(
                                        &row.get("detail").cloned().unwrap_or_default()
                                    )
                                    .unwrap_or_default(),
                                );
                            }
                        }
                        return 0;
                    }
                    Err(error) => {
                        if let Some(value) = refusal {
                            if format == "json" {
                                println!(
                                    "{}",
                                    serde_json::to_string_pretty(&value).unwrap_or_default()
                                );
                            } else if let Some(rows) =
                                value.get("rows").and_then(|rows| rows.as_array())
                            {
                                for row in rows {
                                    println!(
                                        "ROW machine={} slot={} generation={} outcome={} detail={}",
                                        row.get("machine")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or_default(),
                                        row.get("slot")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or_default(),
                                        row.get("generation")
                                            .and_then(|v| v.as_i64())
                                            .unwrap_or_default(),
                                        row.get("outcome")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or_default(),
                                        serde_json::to_string(
                                            &row.get("detail").cloned().unwrap_or_default()
                                        )
                                        .unwrap_or_default(),
                                    );
                                }
                            }
                        }
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverOwnerlessAgentWorktree {
                path,
                repository,
                head,
                branch,
                detached,
                remote,
                remote_url_sha256,
                handoff_sha256,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                match crate::recover_ownerless_write::recover_ownerless_agent_worktree(
                    root.as_deref(),
                    machine.as_deref(),
                    &path,
                    &repository,
                    &head,
                    branch.as_deref(),
                    detached,
                    &remote,
                    &remote_url_sha256,
                    handoff_sha256.as_deref(),
                    apply_mode,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverOwnerlessAgentClone {
                path,
                remote_urls,
                handoff_sha256s,
                discard_ignored,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                let parsed_urls: Vec<(String, String)> = remote_urls
                    .iter()
                    .map(|raw| {
                        let (key, url) = raw.split_once('=').unwrap_or((raw.as_str(), ""));
                        (key.to_string(), url.to_string())
                    })
                    .collect();
                match crate::recover_clone_write::recover_ownerless_agent_clone(
                    root.as_deref(),
                    machine.as_deref(),
                    &path,
                    &parsed_urls,
                    &handoff_sha256s,
                    discard_ignored,
                    apply_mode,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverOwnerlessAgentCache {
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                match crate::recover_cache_write::recover_ownerless_agent_cache(
                    root.as_deref(),
                    machine.as_deref(),
                    apply_mode,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverOwnerlessValidateBatch {
                checkouts,
                frozen_validate_checkouts,
                completed_records,
                repositories,
                validation_proof_manifests,
                coordinator_authorized,
                coordinator_pid,
                root,
                machine,
            } => {
                match crate::recover_cache_write::recover_ownerless_validate_batch(
                    root.as_deref(),
                    machine.as_deref(),
                    &checkouts,
                    &frozen_validate_checkouts,
                    &completed_records,
                    &repositories,
                    &validation_proof_manifests,
                    coordinator_authorized,
                    coordinator_pid,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::ClassifyOwnerlessValidateBatch {
                checkouts,
                frozen_validate_checkouts,
                completed_records,
                repositories,
                validation_proof_manifests,
                root,
                machine,
            } => {
                match crate::recover_cache_write::classify_ownerless_validate_batch(
                    root.as_deref(),
                    machine.as_deref(),
                    &checkouts,
                    &frozen_validate_checkouts,
                    &completed_records,
                    &repositories,
                    &validation_proof_manifests,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverAbsentAgentRowsText {
                row,
                input,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                format,
                root,
                machine,
            } => match crate::recover_absent_write::recover_absent_agent_rows(
                root.as_deref(),
                machine.as_deref(),
                &row,
                input.as_deref(),
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
            ) {
                Ok(value) => {
                    let (text, refused) = crate::batch_text::agent_rows(&value, format == "json");
                    print!("{text}");
                    return if refused { 1 } else { 0 };
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Recovery::RecoverAbsentValidateRowsText {
                input,
                apply_mode,
                coordinator_authorized,
                coordinator_pid,
                format,
                root,
                machine,
            } => {
                let (refusal, result) =
                    crate::recover_validate_write::recover_absent_validate_rows_wrapped(
                        root.as_deref(),
                        machine.as_deref(),
                        &input,
                        apply_mode,
                        coordinator_authorized,
                        coordinator_pid,
                    );
                match result {
                    Ok(value) => {
                        print!(
                            "{}",
                            crate::batch_text::validate_rows(&value, format == "json")
                        );
                        return 0;
                    }
                    Err(error) => {
                        if let Some(value) = refusal {
                            print!(
                                "{}",
                                crate::batch_text::validate_rows(&value, format == "json")
                            );
                        }
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Recovery::RecoverOwnerlessValidateBatchText {
                checkouts,
                frozen_validate_checkouts,
                completed_records,
                repositories,
                validation_proof_manifests,
                coordinator_authorized,
                coordinator_pid,
                format,
                root,
                machine,
            } => match crate::recover_cache_write::recover_ownerless_validate_batch(
                root.as_deref(),
                machine.as_deref(),
                &checkouts,
                &frozen_validate_checkouts,
                &completed_records,
                &repositories,
                &validation_proof_manifests,
                coordinator_authorized,
                coordinator_pid,
            ) {
                Ok(value) => {
                    print!(
                        "{}",
                        crate::batch_text::ownerless_recover(&value, format == "json")
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
        },
        Command::Lifecycle(inner) => match inner {
            Lifecycle::Quickstart => {
                println!("{QUICKSTART}");
                return 0;
            }
            Lifecycle::RetirementQueue {
                format,
                root,
                machine,
            } => match crate::retirement_queue::retirement_queue(
                root.as_deref(),
                machine.as_deref(),
                format == "json",
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::Register {
                slot,
                slot_type,
                coordinator_authorized,
                agent,
                task,
                purpose,
                owner_pid,
                coordinator_pid,
                verified_live,
                repo,
                remote,
                remote_url,
                task_scope_unit,
                task_scope_invocation_id,
                root,
                machine,
            } => match crate::register_write::register_slot(
                root.as_deref(),
                machine.as_deref(),
                &slot,
                slot_type.as_deref(),
                coordinator_authorized,
                &agent,
                &task,
                &purpose,
                owner_pid,
                coordinator_pid,
                verified_live,
                &repo,
                &remote,
                &remote_url,
                task_scope_unit.as_deref(),
                task_scope_invocation_id.as_deref(),
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::SupersedeHandoff {
                slot,
                agent,
                owner_pid,
                expected_generation,
                coordinator_pid,
                coordinator_authorized,
                reason,
                root,
                machine,
            } => match crate::supersede_write::supersede_handoff(
                root.as_deref(),
                machine.as_deref(),
                &slot,
                &agent,
                owner_pid,
                expected_generation,
                coordinator_pid,
                coordinator_authorized,
                &reason,
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::Config { action } => match action {
                Some(ConfigCommand::Convert {
                    target,
                    root,
                    machine,
                }) => match crate::config_convert::config_convert(
                    root.as_deref(),
                    machine.as_deref(),
                    &target,
                ) {
                    Ok(text) => {
                        print!("{text}");
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                },
                None => {
                    let mut command = Cli::command();
                    if let Some(config) = command
                        .get_subcommands_mut()
                        .find(|sub| sub.get_name() == "config")
                    {
                        let _ = config.write_long_help(&mut std::io::stdout());
                        println!();
                    }
                    return 0;
                }
            },
            Lifecycle::Plan {
                index,
                target_bytes,
                limit,
            } => {
                read_pressure_plan(&index, target_bytes, limit).and_then(|plan| encode_value(&plan))
            }
            Lifecycle::ClassifyOwnerlessValidateBatchText {
                checkouts,
                frozen_validate_checkouts,
                completed_records,
                repositories,
                validation_proof_manifests,
                format,
                root,
                machine,
            } => match crate::recover_cache_write::classify_ownerless_validate_batch(
                root.as_deref(),
                machine.as_deref(),
                &checkouts,
                &frozen_validate_checkouts,
                &completed_records,
                &repositories,
                &validation_proof_manifests,
            ) {
                Ok(value) => {
                    print!(
                        "{}",
                        crate::batch_text::ownerless_classify(&value, format == "json")
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::ReleaseFrozenIncompleteText {
                frozen_validate_checkout,
                completed_record,
                repository,
                reason,
                yes,
                coordinator_authorized,
                coordinator_pid,
                format,
                root,
                machine,
            } => match crate::release_frozen::release_frozen_incomplete(
                root.as_deref(),
                machine.as_deref(),
                &frozen_validate_checkout,
                &completed_record,
                &repository,
                &reason,
                yes,
                coordinator_authorized,
                coordinator_pid,
            ) {
                Ok(value) => {
                    if format == "json" {
                        println!("{}", serde_json::to_string(&value).unwrap_or_default());
                    } else {
                        print!("{}", crate::release_frozen::release_text(&value));
                    }
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::Freeze {
                action,
                reason,
                root,
                machine,
            } => match crate::freeze::freeze_command(
                root.as_deref(),
                machine.as_deref(),
                &action,
                &reason,
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::ClassifyCreateJournals {
                slot,
                agent,
                all_kinds,
                slot_type,
                format,
                all_machines,
                root,
                machine,
            } => match crate::classify_journals::classify_create_journals(
                root.as_deref(),
                machine.as_deref(),
                slot.as_deref(),
                &slot_type,
                agent.as_deref(),
                format == "json",
                all_machines,
                all_kinds,
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(crate::classify_journals::ClassifyError::Blocked {
                    payload, message, ..
                }) => {
                    // Seal refusal (c4c4c64a): structured reasons on stdout
                    // in JSON mode; refusal exit 3 like the Python main.
                    // The text is liveness-aware (#1736).
                    if let Some(payload) = payload {
                        print!("{payload}");
                    }
                    eprintln!("wrkslotsd: {message}");
                    return 3;
                }
                Err(crate::classify_journals::ClassifyError::Busy { kind, pid, journal }) => {
                    // Retryable busy (#992): exit 75 (TEMPFAIL), not a refusal.
                    if format == "json" {
                        println!(
                            "{{\"blocking\":true,\"busy\":{{\"journal\":{},\"kind\":{},\"pid\":{pid}}},\"status\":\"busy\"}}",
                            serde_json::to_string(&journal).unwrap_or_default(),
                            serde_json::to_string(&kind).unwrap_or_default(),
                        );
                    }
                    eprintln!("BUSY: busy: live '{kind}' mutation {journal} by pid {pid}; retry");
                    return 75;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::ReapStrayWorktrees {
                repository,
                apply_mode,
                format,
                root,
                machine,
            } => match crate::reap_strays::reap_stray_worktrees(
                root.as_deref(),
                machine.as_deref(),
                &repository,
                apply_mode,
                format == "json",
            ) {
                Ok((text, retained_any)) => {
                    print!("{text}");
                    return if apply_mode && retained_any { 1 } else { 0 };
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::ReclaimOrphanState {
                apply_mode,
                format,
                root,
                machine,
            } => match crate::reclaim_state::reclaim_orphan_state(
                root.as_deref(),
                machine.as_deref(),
                apply_mode,
                format == "json",
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::Recover {
                coordinator_pid,
                owner_pid,
                slot,
                coordinator_authorized,
                discard_partial,
                discard_stale_image_copy,
                retry_running_hook,
                abort_create,
                abort_import,
                legacy_validate_checkout,
                ownerless_validate_checkout,
                ownerless_validate_cargo_home,
                frozen_validate_checkout,
                completed_record,
                repository,
                recovery_note,
                validation_proof_manifest,
                root,
                machine,
            } => {
                match crate::recover_main_write::recover_main(
                    root.as_deref(),
                    machine.as_deref(),
                    coordinator_pid,
                    owner_pid,
                    slot.as_deref(),
                    coordinator_authorized,
                    discard_partial,
                    discard_stale_image_copy,
                    retry_running_hook,
                    abort_create,
                    abort_import,
                    legacy_validate_checkout.as_deref(),
                    ownerless_validate_checkout.as_deref(),
                    ownerless_validate_cargo_home.as_deref(),
                    frozen_validate_checkout.as_deref(),
                    completed_record.as_deref(),
                    repository.as_deref(),
                    recovery_note.as_deref(),
                    validation_proof_manifest.as_deref(),
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Lifecycle::Create {
                slot,
                slot_type,
                coordinator_authorized,
                agent,
                task,
                purpose,
                owner_pid,
                coordinator_pid,
                repo,
                remote,
                remote_url,
                branch,
                start,
                attach_branch,
                override_disk_floor,
                task_scope_unit,
                task_scope_invocation_id,
                include_harness_checkout,
                harness_checkout_reason,
                offline_reason,
                representation,
                root,
                machine,
            } => {
                match crate::create_write::create_slot(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &slot_type,
                    coordinator_authorized,
                    &agent,
                    &task,
                    &purpose,
                    owner_pid,
                    coordinator_pid,
                    &repo,
                    &remote,
                    &remote_url,
                    &branch,
                    &start,
                    attach_branch,
                    override_disk_floor,
                    &representation,
                    task_scope_unit.as_deref(),
                    task_scope_invocation_id.as_deref(),
                    include_harness_checkout,
                    harness_checkout_reason.as_deref(),
                    offline_reason.as_deref(),
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Lifecycle::CreateText {
                slot,
                slot_type,
                coordinator_authorized,
                agent,
                task,
                purpose,
                owner_pid,
                coordinator_pid,
                repo,
                remote,
                remote_url,
                branch,
                start,
                attach_branch,
                override_disk_floor,
                task_scope_unit,
                task_scope_invocation_id,
                include_harness_checkout,
                harness_checkout_reason,
                offline_reason,
                representation,
                format,
                root,
                machine,
            } => match crate::create_text::create_text(
                root.as_deref(),
                machine.as_deref(),
                &slot,
                &slot_type,
                coordinator_authorized,
                &agent,
                &task,
                &purpose,
                owner_pid,
                coordinator_pid,
                &repo,
                &remote,
                &remote_url,
                &branch,
                &start,
                attach_branch,
                override_disk_floor,
                &representation,
                task_scope_unit.as_deref(),
                task_scope_invocation_id.as_deref(),
                include_harness_checkout,
                harness_checkout_reason.as_deref(),
                offline_reason.as_deref(),
                format == "json",
            ) {
                Ok(text) => {
                    print!("{text}");
                    return 0;
                }
                Err(error) => {
                    eprintln!("wrkslotsd: {error}");
                    return 1;
                }
            },
            Lifecycle::Finish {
                slot,
                agent,
                owner_pid,
                expected_generation,
                validation,
                limitation,
                discard_unaccounted,
                archive_ignored,
                discard_ignored,
                root,
                machine,
            } => {
                match crate::finish_write::finish_slot(
                    root.as_deref(),
                    machine.as_deref(),
                    &slot,
                    &agent,
                    owner_pid,
                    expected_generation,
                    &validation,
                    &limitation,
                    discard_unaccounted,
                    archive_ignored,
                    discard_ignored,
                ) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Lifecycle::Recycle {
                slot,
                agent,
                to_agent,
                task,
                purpose,
                expected_generation,
                coordinator_authorized,
                coordinator_pid,
                base,
                branch,
                dry_run,
                preflight,
                allow_shell_pid,
                allow_shell_start_ticks,
                allow_shell_boot_id,
                allow_shell_executable_device,
                allow_shell_executable_inode,
                json,
                root,
                machine,
            } => {
                // recycle_command renders the whole Python outcome --
                // typed refusals, busy shapes and exit codes (0/3/75)
                // included -- with each stream already newline-ended,
                // so this arm prints both streams exactly, with no
                // `wrkslotsd:` prefix and no added newline. main.rs
                // has restored SIGPIPE, as for create-text.
                let outcome = crate::recycle_write::recycle_command(
                    root.as_deref(),
                    machine.as_deref(),
                    crate::recycle_write::RecycleArgs {
                        slot,
                        agent,
                        to_agent,
                        task,
                        purpose,
                        expected_generation,
                        coordinator_authorized,
                        coordinator_pid,
                        base,
                        branch,
                        dry_run,
                        preflight,
                        allow_shell_pid,
                        allow_shell_start_ticks,
                        allow_shell_boot_id,
                        allow_shell_executable_device,
                        allow_shell_executable_inode,
                    },
                    json,
                );
                print!("{}", outcome.stdout);
                eprint!("{}", outcome.stderr);
                return u8::try_from(outcome.exit).unwrap_or(1);
            }
            Lifecycle::EnsureStates { root, machine } => {
                match crate::ensure_states::ensure_states(root.as_deref(), machine.as_deref()) {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
            Lifecycle::ParseConfig { config } => {
                let parsed = std::fs::read_to_string(&config)
                    .map_err(|error| {
                        crate::ObserverError::invalid(format!(
                            "cannot read config {}: {error}",
                            config.display()
                        ))
                    })
                    .and_then(|text| {
                        crate::yamlconfig::load_document(&text)
                            .map_err(|error| crate::ObserverError::invalid(error.to_string()))
                    });
                match parsed {
                    Ok((value, format)) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &serde_json::json!({"format": format, "value": value})
                            )
                            .unwrap_or_default()
                        );
                        return 0;
                    }
                    Err(error) => {
                        eprintln!("wrkslotsd: {error}");
                        return 1;
                    }
                }
            }
        },
    };
    match result {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(error) => {
            eprintln!("wrkslotsd: {error}");
            1
        }
    }
}

fn encode_value(value: &impl Serialize) -> Result<serde_json::Value, crate::ObserverError> {
    serde_json::to_value(value)
        .map_err(|error| crate::ObserverError::with_source("cannot encode command output", error))
}

#[cfg(test)]
mod py_compat_tests {
    use super::translate_python_argv_routed;

    fn argv(parts: &[&str]) -> Vec<String> {
        std::iter::once("wrkslotsd".to_string())
            .chain(parts.iter().map(|part| part.to_string()))
            .collect()
    }

    fn translated(parts: &[&str], routed: bool) -> Option<Vec<String>> {
        translate_python_argv_routed(argv(parts), routed)
            .unwrap()
            .map(|(out, _wait)| out)
    }

    #[test]
    fn globals_and_renamed_status_translate() {
        let out = translated(
            &[
                "--project-root",
                "/p",
                "--machine=node-a",
                "status",
                "--format",
                "json",
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            out,
            argv(&[
                "status-text",
                "--format",
                "json",
                "--root",
                "/p",
                "--machine",
                "node-a"
            ])
        );
    }

    #[test]
    fn slot_blockers_python_call_translates_exactly() {
        // #3004: agentctl's only spelling. The leading global moves to
        // the native variant's `--root`; slot and `--json` are untouched,
        // and a `--machine` global likewise. The native handler keeps its
        // fixture-only guard, so a live Rust engine refuses by that name
        // rather than answering -- routing is not cutover.
        assert_eq!(
            translated(
                &["--project-root", "/p", "slot-blockers", "slot-a", "--json"],
                false,
            )
            .unwrap(),
            argv(&["slot-blockers", "slot-a", "--json", "--root", "/p"])
        );
        assert_eq!(
            translated(
                &[
                    "--project-root",
                    "/p",
                    "--machine=node-a",
                    "slot-blockers",
                    "slot-a",
                    "--json",
                ],
                true,
            )
            .unwrap(),
            argv(&[
                "slot-blockers",
                "slot-a",
                "--json",
                "--root",
                "/p",
                "--machine",
                "node-a"
            ])
        );
    }

    #[test]
    fn native_status_with_index_and_create_without_format_pass_through() {
        assert!(translated(&["status", "--index", "/tmp/i.db"], false).is_none());
        assert!(translated(&["create", "slot-b"], false).is_none());
        assert!(translated(&["parse-state"], false).is_none());
    }

    #[test]
    fn format_and_routed_create_rename() {
        assert_eq!(
            translated(&["create", "slot-b", "--format", "json"], false).unwrap()[1],
            "create-text"
        );
        assert_eq!(
            translated(&["create", "slot-b"], true).unwrap()[1],
            "create-text"
        );
        assert_eq!(translated(&["doctor"], false).unwrap()[1], "doctor-text");
    }

    #[test]
    fn unported_and_flag_corners_refuse_by_name() {
        let err = translate_python_argv_routed(argv(&["init", "."]), true).unwrap_err();
        assert!(err.contains("'init' stays with the Python edition"));
        let err = translate_python_argv_routed(argv(&["status", "--verbose"]), false).unwrap_err();
        assert!(err.contains("status --verbose"));
        let err = translate_python_argv_routed(
            argv(&[
                "create",
                "s",
                "--format",
                "json",
                "--image-ceiling-gib",
                "2",
            ]),
            false,
        )
        .unwrap_err();
        assert!(err.contains("--image-ceiling-gib"));
    }

    #[test]
    fn separator_tail_is_untouched_and_quickstart_drops_root() {
        let out = translated(
            &[
                "--machine",
                "node-a",
                "shell-command",
                "slot-b",
                "--",
                "echo",
                "--machine",
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            out,
            argv(&[
                "shell-command",
                "slot-b",
                "--machine",
                "node-a",
                "--",
                "echo",
                "--machine"
            ])
        );
        let out = translated(&["--project-root", "/p", "quickstart"], false).unwrap();
        assert_eq!(out, argv(&["quickstart"]));
    }

    #[test]
    fn family_globals_land_before_the_separator_too() {
        // #3328: the families appended the globals to the whole list,
        // the same hole the soak dispatcher had. The tail keeps its
        // own --root, an unknown flag and an empty word, and a call
        // with no separator keeps the argv it always had, globals last.
        for (given, command) in [
            (&["image", "status"][..], "image-status"),
            (&["image", "trim"][..], "image-trim"),
            (&["sandbox", "show-config"][..], "sandbox-show-config"),
            (&["limits", "show"][..], "limits-show"),
            (&["worktrees-image", "status"][..], "worktrees-image-status"),
        ] {
            let mut call = vec!["--project-root", "/p", "--machine", "node-a"];
            call.extend_from_slice(given);
            call.extend_from_slice(&["--format", "json"]);
            assert_eq!(
                translated(&call, false).unwrap(),
                argv(&[
                    command,
                    "--format",
                    "json",
                    "--root",
                    "/p",
                    "--machine",
                    "node-a"
                ]),
                "{command} without a separator"
            );
            call.extend_from_slice(&["--", "--root", "/elsewhere", "--weird", ""]);
            assert_eq!(
                translated(&call, false).unwrap(),
                argv(&[
                    command,
                    "--format",
                    "json",
                    "--root",
                    "/p",
                    "--machine",
                    "node-a",
                    "--",
                    "--root",
                    "/elsewhere",
                    "--weird",
                    ""
                ]),
                "{command} with a tail"
            );
        }
        // remove's Python-only flags count only in the head, as the
        // other named refusals already did.
        let out = translated(
            &[
                "--project-root",
                "/p",
                "remove",
                "slot-b",
                "--",
                "--validate-complete",
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            out,
            argv(&[
                "remove",
                "slot-b",
                "--root",
                "/p",
                "--",
                "--validate-complete"
            ])
        );
    }
}
