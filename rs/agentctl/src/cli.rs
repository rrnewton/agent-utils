//! Discoverable command-line interface for persistent named agents.
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal as _, Read as _, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, CommandFactory, FromArgMatches as _, Parser, Subcommand};
use serde::Serialize;
use serde_json::{json, Value};

use crate::agent::{AgentError, DrainOptions, QueueOutcome};
use crate::client::HerdrClient;
use crate::sender_header;
use crate::subagents::{
    environment_entries, stop_reason, AdoptOptions, CloudLaunch, CloudTools, ManageAction,
    ManagedAgents, PendingChoice, RecoveryAction, SlotLaunch, StartOptions, StopContext,
    StopFailure, StopOptions,
};

const MAX_CHAT_PUBLISH_BYTES: usize = 30_000;

/// Validate a `--term-backend` value at parse time.
fn parse_term_backend(raw: &str) -> std::result::Result<String, String> {
    match raw {
        "herdr" | "tmux" => Ok(raw.to_owned()),
        other => Err(format!(
            "unknown terminal backend {other:?}; expected herdr or tmux"
        )),
    }
}

/// Validate a turnover `--exclude-window` value at parse time (#3075).
fn parse_exclusion_window(
    raw: &str,
) -> std::result::Result<crate::services::turnover::ExclusionWindow, String> {
    crate::services::turnover::ExclusionWindow::parse(raw)
}

#[derive(Parser)]
#[command(
    name = "agentctl",
    version = crate::build_info::version_text(),
    about = "Manage persistent coding agents that you can message and inspect",
    long_about = "Manage named coding-agent sessions with durable prompt delivery and direct human access.\nThe Rust implementation controls interactive Codex, Claude, and Muse sessions through Herdr and can run a durable event-driven chat bridge through installed subscription plugins.",
    after_help = "Examples:\n  agentctl quickstart\n  agentctl start reviewer --cwd .\n  agentctl adopt reviewer --pane w1:p2 --workspace project --cwd /work/project --harness codex\n  agentctl send reviewer 'Review the current changes'\n  agentctl chat status --bridge-state ~/.local/state/agentctl/chat\n  agentctl pause reviewer\n  agentctl attach reviewer\n  agentctl resume reviewer\n  agentctl stop reviewer"
)]
struct Cli {
    /// Change to DIR before doing anything else, as `git -C` does (repeatable; a later DIR is
    /// relative to the one before it)
    ///
    /// The change is a real one, and it happens before the registry is resolved, so discovery,
    /// a relative --registry, --cwd . and a brief file all agree about where the command runs.
    /// A profile's write_sandbox derivation and a relative AGENTCTL_WRKSLOTS_BIN are judged
    /// from there too, so -C into a slot boxes the lane to that slot.
    /// It applies to every command, quickstart included, and the change happens before the
    /// parser runs, so a directory that can't be entered is named instead of --help,
    /// --version or a parse error about some later word, as `git -C /nope --help` has it. A word
    /// the prefix scan can't place ahead of it — an unknown option, a value that's missing, a
    /// `--`, or a combined short like `-hC` — leaves the whole line to the parser instead, so
    /// the parser may answer first there. It stands only before the command: it isn't a global
    /// option, so no subcommand takes it.
    #[arg(short = 'C', long = "chdir", value_name = "DIR", num_args = 1)]
    chdir: Vec<PathBuf>,
    /// Registry directory containing agent records and durable queues. Default: $AGENTCTL_REGISTRY
    /// when set and nonempty, else the nearest .agentctl in the working directory's ancestors,
    /// else .agentctl — so a command run inside a wrkslots slot finds the harness registry above
    /// it without spelling --registry
    #[arg(
        long,
        visible_alias = "state",
        global = true,
        default_value = ".agentctl",
        value_name = "DIR"
    )]
    registry: PathBuf,
    /// Herdr executable name on PATH or an explicit path (interactive adapter only)
    #[arg(long, global = true, default_value = "herdr", value_name = "PATH")]
    herdr_bin: PathBuf,
    /// Terminal multiplexer backend: herdr (default) or tmux. Default:
    /// $AGENTCTL_TERM_BACKEND when set and nonempty, else the profiles.json
    /// `term_backend` key, else herdr when its executable is available, else tmux.
    /// Both backends run the full agent lifecycle and the durable direct-pane
    /// transport; the chat, inbox, restore, and watch services remain Herdr-only
    #[arg(long, global = true, value_parser = parse_term_backend, value_name = "BACKEND")]
    term_backend: Option<String>,
    /// tmux executable name on PATH or an explicit path (tmux backend only)
    #[arg(long, global = true, default_value = "tmux", value_name = "PATH")]
    tmux_bin: PathBuf,
    /// tmux server socket name passed as -L (tmux backend only); default: the default tmux server
    #[arg(long, global = true, value_name = "NAME")]
    tmux_socket: Option<String>,
    /// agentcloudctl executable name on PATH or an explicit path (agentcloud agents only)
    #[arg(
        long,
        global = true,
        default_value = "agentcloudctl",
        value_name = "PATH"
    )]
    agentcloudctl_bin: PathBuf,
    /// agentterm executable run in an agentcloud agent's Herdr tab; name on PATH or explicit path
    #[arg(long, global = true, default_value = "agentterm", value_name = "PATH")]
    agentterm_bin: PathBuf,
    /// Agentcloud orchestrator endpoint recorded for NEW agentcloud agents and passed as --ws-url to both agentcloudctl and agentterm; default: $AGENTCLOUD_ORCHESTRATOR_URL when set and nonempty, else agentcloudctl's documented production endpoint wss://mm.internalmeta.com/ws/chat. Later commands use the endpoint recorded for the agent and refuse a different explicit value; a record from before endpoints were recorded gets this resolved endpoint saved on its first send or stop
    #[arg(long, global = true, value_name = "URL")]
    agentcloud_url: Option<String>,
    /// Agentcloud session this caller runs in; input to another agentcloud agent is then an attributed `agentcloudctl send-message` from it. An empty value selects human attribution (`agentcloudctl send`), which is refused when this process runs inside a different agentcloud session than the recipient's. Default: $AGENTCLOUD_SESSION_ID when set and nonempty
    #[arg(long, global = true, value_name = "ID")]
    from_session: Option<String>,
    /// Print exact record token values instead of their `sha256:<12 hex>` markers (debugging only; tokens are compare-and-swap guards, and whole replies are often saved or shared)
    #[arg(long, global = true)]
    show_tokens: bool,
    /// Print the installed operator reference and exit
    #[arg(long)]
    userguide: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Show installed runtime adapters and optional services as JSON
    #[command(after_help = "Example: agentctl capabilities")]
    Capabilities(CapabilitiesArgs),
    /// Launch an interactive agent, or an agentcloud session viewed through agentterm, in its own Herdr tab
    #[command(
        after_help = "Examples:\n  agentctl start reviewer --cwd . --harness codex --brief 'Review the changes'\n  agentctl start sub-cloud-worker --harness agentcloud --cloud-harness claude-code \\\n    --provision --envspec ENVSPEC --brief 'Run hostname, then reply DONE.'\n  agentctl start sub-cloud-worker --cwd . --profile cloud-worker --brief 'Investigate the failure'\n\nWith --harness agentcloud, agentctl runs `agentcloudctl create` (title = NAME, the brief is its\ndurable --prompt), records the printed session ID, then runs `agentterm -s SESSION_ID` in the\nnew tab. Both receive the same --ws-url: --agentcloud-url, else $AGENTCLOUD_ORCHESTRATOR_URL, else\nagentcloudctl's documented production endpoint; it is recorded for every later command. --model and --reasoning-effort map to create --model and --effort; --harness-arg adds\nliteral long create options written as --option=value. `agentcloudctl create` is bounded at\n300 seconds; --startup-timeout bounds the wait for agentterm to become the tab's foreground\nprocess. --env applies to the tab only, never to agentcloudctl.\n\nDirect reports (#3015): direct_report_cap in REGISTRY/settings.json caps effective direct reports (absent 8, 0 off, an unusable value warns and uses 8; a warning prints at 6 or more). Counted are running or starting records with a resolved in-registry managed_by edge, cycle cuts included; unowned, stale-token and other-registry lanes count for nobody (#3103), though the agent a start creates counts once for its own check; stopped and launch-failed records count nowhere and a corrupt record is named, never guessed. The effective manager is --managed-by, else the ancestry-proved caller when edges are recorded, else the designated coordinator, so --no-edges still counts at the root. A start that would exceed the cap refuses before any pane, record, slot claim, or brief, in interactive, headless, and cloud modes, exit 1, naming the manager and reports and printing the split that fits (#3129): one start that creates a sub-coordinator taking a fitted counted subset (--managed-by MANAGER --file BRIEF_FILE --takes-reports A,B, with SUB, DIR, an existing PROFILE and the brief to choose), the same subset delegated to an existing live sub-coordinator with room, then a stop command; where no single start can fit both managers it says so, the warning at 6 carries the same split, and both name widening an existing matching lane instead (set-effort LANE ultra for Muse or Codex, no Claude Code ultracode switch yet, then one bundled brief for its internal subagents or dynamic workflows). A success also warns when live tree children materially exceed the counted span -- at least three lanes hanging under the manager in the tree without counting, named whole, with the stranded set's audit and repair commands where some name this coordinator and registry with a stale token (#3129) -- because the cap will not refuse for that load. There is no per-start bypass. --takes-reports A,B,C is the exit while full: at least two counted reports of the effective manager, both managers inside the cap after the move, --file required (see --takes-reports). Adopt warns only; restore, revive, rename, stop, and attach-self are exempt."
    )]
    Start(Box<Start>),
    /// List safe metadata for ignored private launch profiles
    #[command(after_help = "Example: agentctl profiles --cwd /work/project")]
    Profiles(Profiles),
    /// Install the bundled agentctl harness skill
    Skill(Skill),
    /// Register an existing agent in a Herdr or tmux pane without taking ownership of its runtime; Muse requires a pinned foreground process
    #[command(
        after_help = "Examples:\n  herdr pane list\n  herdr pane get w1:p2\n  herdr workspace get w1\n  agentctl --registry /work/project/.agentctl adopt reviewer --pane w1:p2 --workspace project --cwd /work/project --harness codex\n  agentctl --registry /work/project/.agentctl status reviewer\n  tmux list-panes -a -F '#{pane_id} #{session_name} #{pane_current_path}'\n  agentctl --registry /work/project/.agentctl --term-backend tmux adopt reviewer --pane %2 --workspace project --cwd /work/project --harness claude\n\nThe first three Herdr commands are read-only discovery for an existing tab. `herdr pane list` lists every pane with its pane_id, tab_id and workspace_id; a tab can hold several panes, so --pane takes the exact agent pane's pane_id, never the tab_id or a tab or pane title. `herdr pane get w1:p2` confirms that pane and reports its workspace_id, tab_id, cwd, and agent (the harness kind) and agent_session when Herdr knows them. `herdr workspace get w1` takes that backend workspace ID and reports its label: adopt --workspace takes the label (project above), not the workspace ID (w1). Assert --cwd as pane get reports it and --harness as its agent when one is reported (the --harness help covers a pane with no recognised agent), and give --session only an ID that exact pane already reports; omit it when pane get reports no native session. For tmux, list-panes reports the exact pane_id, the session_name that is the --workspace label, and the pane path.\n\nNAME (reviewer above) is a new local registry name you choose, not a name the backend already has. Adoption renames nothing in the backend: not the tab, pane, workspace, agent or process, and it restarts nothing. Use the same --registry for adopt and every later command for the agent (status, send, goal, stop), as above, or the later command looks in another registry.\n\nDirect reports (#3015): adopt warns instead of refusing when the adopted agent leaves its manager at 6 or more effective direct reports or over direct_report_cap in REGISTRY/settings.json (absent 8, 0 off), or with at least three live tree children the cap does not count (#3129), because adoption is often recovery of a live pane; the warnings print on standard error and as direct_report_warnings in the JSON."
    )]
    Adopt(Adopt),
    /// Show, set, or clear this registry's designated coordinator, repair reports an earlier replacement stranded, or prune the host coordinator index: the designation is the root of the control tree, the agent watch-agents and restore notify when no nearer manager is recorded
    #[command(
        after_help = "Examples:\n  agentctl coordinator set coordinator\n  agentctl coordinator show\n  agentctl coordinator clear\n  agentctl coordinator prune-index\n  agentctl coordinator repair-reports\n  agentctl coordinator repair-reports --apply\n\nThe designation is REGISTRY/coordinator.json (schema agentctl-coordinator/v1: name, token, set_at,\nset_by). It names one agent generation by its token, so it follows the agent through rename and revive;\nshow reports coordinator-stopped once that agent is stopped, and harness_pid, the pinned harness\nprocess a slot manager can take as the coordinator's process. adopt --as-coordinator and\nattach-self --as-coordinator set it in the same step, and handover and health turnover reach the same set. A set that replaces one generation with another first rewires the reports the old generation's tokens prove -- readable records of this registry, every lifecycle, the new root, the old coordinator itself, unowned lanes, other-registry lanes and a sub-coordinator's own reports excluded -- clearing the new root's own manager edge first where the rewired edges would leave it in a raw cycle, so promoting a nested lane cannot make the split commands refuse, then writes the designation under the same locks, so the counted span survives the replacement; the report names direct_reports.rewired and direct_reports.coordinator_edge_cleared and warns about the new root's span and any tree materially wider than it (#3129). Reports an earlier replacement already stranded are repair-reports' work; see `agentctl coordinator repair-reports --help`. watch-agents and restore use it when no\nexplicit coordinator is given. prune-index is the one host-wide verb: it previews or deletes\nproved entries of this host's coordinator index whose registry no longer exists, ignores\n--registry, and needs no Herdr; see `agentctl coordinator prune-index --help`."
    )]
    Coordinator(Coordinator),
    /// Change which agent controls a registered agent: the calling agent (proved by process ancestry), a named agent, or none
    #[command(
        after_help = "Examples:\n  agentctl manage worker-1\n  agentctl manage worker-1 --by lieutenant\n  agentctl manage worker-1 --clear\n\nmanaged_by decides who controls an agent: whom watch-agents tells about it, and where it sits in\n`agentctl tree`. start records the calling agent as both created_by (provenance, never changed) and\nmanaged_by; adopt records the adopting agent as managed_by. --pin and --unpin only change the\npinned flag, never managed_by. With no --by, --clear, --pin or --unpin, the calling agent\ntakes over: it must be a registered agent of this registry whose pinned harness is an\nancestor of this process. A manager that would make a cycle is refused. An agent with no manager\nanswers to the designated coordinator. Related: `agentctl send --to-manager` sends to the calling\nagent's manager without naming it, and `agentctl send --to-children` sends to every agent it manages.\n\nDirect reports (#3015): a caller or --by move that would put the destination over direct_report_cap in REGISTRY/settings.json (absent 8, 0 off) and increase it refuses, exit 1, before any write; a no-increase or stopped-lane move is allowed, --pin and --unpin are exempt, and a warning prints at 6 or more effective direct reports. Counted are running or starting records with a resolved in-registry edge; unowned lanes count for nobody (#3103), so --clear is never refused by the root, and a success warns when at least three live tree children hang under the destination without counting (#3129). `agentctl delegate` moves a subset with one brief."
    )]
    Manage(Manage),
    /// Delegate a subset of reports to an existing live sub-coordinator with one generated-roster brief
    #[command(
        after_help = "Examples:\n  agentctl delegate --to lieutenant lane-a lane-b --brief-file brief.md\n  agentctl delegate --to lieutenant lane-a lane-b --brief-file brief.md --dry-run\n\nEvery name is validated before any write: the target is a live, sendable agent of this registry; reports not already under it share one effective parent (a free-floating lane's is the designated coordinator), are not the root or the target, make no cycle, and the target does not increase past direct_report_cap in REGISTRY/settings.json (absent 8, 0 off; warning at 6 or more effective direct reports). Stopped lanes may move. One bad name refuses the whole command, exit 1, and moves nothing. Edges are written in name order with proof assigned; created_by never changes. A write failure part way reports who moved and who did not, and repeating the command accepts lanes already under the target. One sender-stamped message is queued to the target only: your brief, a generated roster (name, purpose when recorded, lifecycle, slot or directory), and what the sub-coordinator owns (digests, questions, retirement, a summary to its manager). Its message id derives from target, report names, and raw brief, so a retry briefs nobody twice; moved lanes get no prompt. --dry-run prints the validated move, counts, and roster and writes and sends nothing. Output is one JSON document either way. Exit 1 for a cap or bad-subset refusal, 75 for a write or send failure after validation."
    )]
    Delegate(Delegate),
    /// Move the control tree without losing who reports to whom, or name a team speaker: insert a new root above the current coordinator, move one agent to a new parent, and grant or revoke a lieutenant who may speak for the team
    #[command(
        after_help = "Examples:\n  agentctl org move --root liaison --dry-run\n  agentctl org move --root liaison\n  agentctl org move lane-a --under lieutenant --dry-run\n  agentctl org speaker grant lieutenant\n  agentctl org speaker list\n  agentctl org speaker revoke lieutenant\n\nThe tree hangs every parentless agent under the designated coordinator, so moving the designation alone would drag unmanaged, stale-token, and cycle-cut reports along. `org move` keeps every effective parent it was not asked to change and pins the explicit edges that make it real; run --dry-run first and read the before and after trees. A team speaker is an explicit grant the root or the owner makes. It is never an ancestry trick, and a new root makes it stale. See `agentctl org move --help` and `agentctl org speaker --help`."
    )]
    Org(Org),
    /// Change a registered agent's durable settings: whether it is a standing agent, or which tab views it
    #[command(
        after_help = "Examples:\n  agentctl set reviewer-1 --standing\n  agentctl set reviewer-1 --no-standing\n  agentctl set coordinator --viewer-tab w1:t2\n  agentctl set coordinator --no-viewer-tab\n\nA standing agent rests idle between requests by design, such as a standing reviewer. watch-agents\nsends no idle-without-verdict notice about it; it still reports an approval or permission prompt, a\nguardrail refusal, a dead harness, a stall while working, input queued behind a turn, and owner\nrequests left undelivered. The setting is kept in the agent's record, so it follows the agent through\nrename, restore and revive; list and status show `standing: true`, and a watch-agents pass lists\nstanding agents under \"standing\". Prints the agent, the new setting and the previous one as JSON.\n\n--viewer-tab names the Herdr tab viewing a headless agent (its tail --follow or console tab):\nthe watch tab hygiene ranks that tab with the agent under the owner ordering, so a designated\ncoordinator's or liaison's viewer stays at the front and a worker's viewer ranks as that worker,\nwhere an unnamed viewer tab\nwould sort last as unmanaged. It names a tab only; no pane id is read or changed. tail --follow or\nconsole run inside Herdr records its own tab this way; --no-viewer-tab clears the name."
    )]
    Set(SetArgs),
    /// Show, set, or clear the one-line purpose recorded for an agent: what it is for, displayed by status and !who but never sent to the harness
    #[command(
        after_help = "Examples:\n  agentctl purpose reviewer\n  agentctl purpose reviewer 'Review the parser change'\n  agentctl purpose reviewer --clear\n\nWithout TEXT and without --clear this only reads. Setting or clearing writes the agent's record once and never prompts, queues, or wakes the agent; a harness goal set with `agentctl goal` is a different thing and is untouched. Prints the agent, the purpose now recorded, and the previous one as JSON."
    )]
    Purpose(PurposeArgs),
    /// Print the control tree: the designated coordinator at the root and every agent under the agent that manages it, at any depth
    #[command(
        after_help = "Examples:\n  agentctl tree\n  agentctl tree --json\n\nAn agent hangs under the registered agent its managed_by names; one with no manager, a stale token, a manager in another registry, or a cycle cut hangs under the designated coordinator, while a stopped readable manager keeps its children. The direct-report cap counts only resolved in-registry edges in this tree (#3103; #3015: direct_report_cap in REGISTRY/settings.json, absent 8, 0 off, warning at 6, and a success warns when at least three live tree children hang under a manager without counting; running or starting records only). `coordinator repair-reports` audits reports stranded on an earlier coordinator generation, and --apply rewires them (#3129). created_by is shown\nwhere it differs from managed_by. A current team speaker (#3135, `agentctl org speaker list`) is marked as one, and a stale grant shows as stale with its reason. --json adds token markers (exact values with --show-tokens), edges, each agent's team_speaker row or null, and each agent's pinned harness process."
    )]
    Tree(Tree),
    /// Move a running owned native Herdr agent into an existing configured workspace; adopted, custom-pane, and multi-pane tabs are refused
    #[command(after_help = "Example: agentctl move reviewer")]
    Move(Named),
    /// Rename a running native or adopted agent: registry entry, Herdr agent name, and tab label together. Use it when an agent's warm context is still useful but its purpose changed; prefer a new agent otherwise. An interrupted rename refuses both names until the same command is rerun
    #[command(
        after_help = "Examples:\n  agentctl rename reviewer release-reviewer\n  agentctl rename reviewer release-reviewer --keep-alias 14d\n  agentctl rename reviewer release-reviewer --move-bindings\n  agentctl rename reviewer release-reviewer --end-bindings --bridge-state DIR\n\nWith --keep-alias DURATION the old name stays as an alias (REGISTRY/aliases/OLD.json) until\nit expires: commands addressed to OLD reach the same agent, printing one note on standard\nerror, and no new agent may register as OLD while the alias lives. Without it the old name\nis gone at once, as before. `agentctl alias list` shows live aliases, `agentctl alias rm\nOLD` removes one early; an expired alias is removed the next time it is met.\n\nChat bindings (#2818 agentctl-rename-binding-guard): rename scans the bridges registered\nfor discovery in the registry, plus any --bridge-state DIR (repeatable), for active thread\nbindings for the agent's generation token (current or former), or a legacy empty-token binding naming the old name. With any found it refuses,\nlisting each thread and the two flags, unless one is given: --move-bindings carries each\nbinding to the new name inside the rename journal and posts an [agentctl chat bridge] notice in each\nthread; --end-bindings ends each binding with reason renamed and posts an [agentctl chat bridge]\nnotice saying later messages there go to the coordinator. --keep-alias does not waive the\nrefusal. The result reports the bindings handled and lists any bridge the scan could not\ncheck prominently (also on standard error); bridges not registered for discovery are\nreported as unchecked, never as empty. A bridge whose bindings cannot be read refuses\nthe rename. Exit status: 0 on success; 1 when the binding guard refuses; 69 when Herdr is unavailable; 75 for another rename failure; 2 for a usage error."
    )]
    Rename(Rename),
    /// Show or remove the old names kept by `rename --keep-alias`
    #[command(after_help = "Examples:\n  agentctl alias list\n  agentctl alias rm reviewer")]
    Alias(Alias),
    /// Pin the terminal and foreground harness process of an agent whose record pins no harness process, after checking that its pane runs the intended agent. Input to an agent with no pinned harness process or observed native session is refused. For a Muse pane or root slot relay, whose process is pinned at launch, only record that process's launch spec
    #[command(after_help = "Example: agentctl anchor reviewer")]
    Anchor(Anchor),
    /// Mark a launch_failed record running when its harness is in fact live: Herdr reports the launched harness in the recorded pane, tab, workspace and cwd, the Herdr agent name still points there, and the harness is the pane's only foreground process. Pins that process and terminal; never touches the tab, pane, or process. Use it when a readiness wait timed out on a harness that runs fine
    #[command(after_help = "Example: agentctl promote reviewer")]
    Promote(Promote),
    /// Bring the coordinator team back after the host restarts: remount slot images, wait for Herdr, start the early units, revive the coordinator and then every dead agent from its launch spec, managers before the agents they manage, register the coordinator's new pane in other registries, start the late configured units, and queue one recovery notice. Idempotent; writes a JSON report for the boot
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl restore --dry-run\n  agentctl --registry ~/project/.agentctl restore --boot\n\nConfiguration is REGISTRY/restore.json (schema agentctl-restore/v1): coordinator (default: the\nregistry's designated coordinator; when both are set and disagree, restore.json wins and the report\nsays so under designation_problem), also_registered\n([{registry, name}]), early_units (optional user units reset and started right after the Herdr wait and any herdr_unit start, before any revive, recorded under early_units; name only a unit that tolerates dead lanes), units (user units started after the agents), exclude (names to leave alone), agents (an optional pinned desired-state list: when present, only those agents plus the coordinator are restored; when absent, the desired set is registry-derived — every record that was running at shutdown, stopped records skipped, an undecidable record refused with its evidence; the report names the choice under desired_state_source), resume_brief (an optional template queued once per revived or promoted lane under a per-epoch message ID (the boot's first 8 characters, plus a short hash of the full boot and user manager when known; the coordinator notice, bridge summary and catch-ups share the key), recorded in resume_briefs; variables only {{boot_id}}, {{boot_time}}, {{finished_at}}, {{agent}}, {{coordinator}}, {{slot}}, {{slot_outcome}}, {{report}} — an unknown variable refuses the config; absent or blank means no briefs. Suggested text: \"[agentctl restore] {{agent}}: restore ran for this epoch (boot {{boot_id}}, kernel boot at Unix time {{boot_time}}; restore finished at {{finished_at}}). Slot {{slot}}: {{slot_outcome}}. Check wrkslots status and your slot tip against your notes, restart only the step the restart interrupted, and leave earlier admission tickets to their reaper — never delete them by hand. Coordinator: {{coordinator}}. Report: {{report}}.\"), startup_delay_seconds (default 20), herdr_wait_seconds (default 300),\nreport_dir (default REGISTRY/restore/reports; reports at the old REGISTRY/restore-reports and REGISTRY/agents/restore-reports locations are still read until 2027-02-12, and restore --migrate-reports moves them, previewing unless --apply), duties, herdr_unit, timers, bare_shell_grace_seconds, close_bare_shells, daily_turnover_source_max_age_seconds (watch settings whose home is REGISTRY/watch.json, loaded when the watch starts and by restore at boot, which starts herdr_unit and follows the tab duty, the bare-shell switch and the grace; a key in both files is refused, and restore --migrate-watch-settings moves keys still here, previewing unless --apply), certificate_file, certificate_fetch and certificate_wait_seconds (default herdr_wait_seconds; restore waits for a usable certificate, then revives nothing and names the fetch), and scheduled ([{name, on_calendar, command}], rendered as persistent timer units by install-units --scheduled).\nThe slot manager is AGENTCTL_WRKSLOTS_BIN, then profiles.json \"wrkslots\", then the team folder's bin/wrkslots (PATH is never consulted); restore runs\n`wrkslots image status` once per wrkslots project (the restore project and every distinct project recorded by a slotted agent; each result is in slot_images_by_project, with the restore project's row also in slot_images), before any agent starts, so image-backed slots are mounted.\nA completed restore for this epoch (the kernel boot plus the user manager's identity; a user-manager restart begins a new epoch in the same boot) makes a rerun replay the recorded report (action already-restored, replayed true, naming the replayed report and epoch) and exit by that recorded class, unless --force. Exit 0 when\nthe restore completed with no refusal; 74 when it completed except for refused lanes (named in\nthe report's refused_lanes; not a failure a boot unit should retry); 75 otherwise. Every step\nand refusal is in the report."
    )]
    Restore(Restore),
    /// Restore every team named by a teams file and/or repeated --registry filters, in order, in one deterministic host command: bounded wait for each registry's configured user certificate, then that registry's own `restore`, then one aggregated JSON report and one per-agent table. With no --config and no --registry it is a usage error: there is no host-wide discovery
    #[command(
        after_help = "Examples:\n  agentctl restore-teams --config ~/.config/agentctl/teams.json\n  agentctl restore-teams --registry ~/project/.agentctl\n  agentctl restore-teams --config ~/.config/agentctl/teams.json --registry ~/project/.agentctl --dry-run\n\nThe last example limits the run to one registry: its records, panes and reports only. With\n--config, each --registry only limits the config's list (one the config does not name is an\nerror); without --config, the repeated --registry values are the list, in the order given.\nSpell a registry in the current directory ./.agentctl: a bare .agentctl is the unset\nglobal default and selects nothing.\n\nThe teams file is JSON {\"schema\": \"agentctl-restore-teams/v1\", \"registries\": [ENTRY, ...]}\nwhere ENTRY is an absolute registry path, or {\"registry\": PATH, \"herdr_bin\": PATH} with\nabsolute paths (herdr_bin optional). Nothing about a team, host, certificate or fetch command\nis built in: each registry's restore.json names its own. For each registry in order, a\nconfigured certificate_file is waited for up to --cert-wait-seconds; on timeout that\nregistry launches nothing, is counted 75 with its remedy, and registries without a\ncertificate requirement still run. The terminal server is never started here: each\nregistry's restore waits for Herdr and starts its configured herdr_unit itself, as it does\nstandalone, and nothing beyond that registry's own restore effects (its agents and its\nconfigured units) is touched.\n\nPrints schema agentctl-restore-teams-report/v1 as JSON on stdout (per-registry reports,\nrows, refused_lanes, aggregate complete/refused/exit_code) and the human per-agent table on\nstderr, one `agentctl restore-teams:` line per agent; rows re-read from this boot's recorded\nreport on a rerun end with `(replayed)` and keep their recorded class. Exit 0 when every\nregistry completed with no refusal; 74 when every registry finished but some lanes were\nrefused (named in refused_lanes; a boot unit must not retry it); 75 when any registry is\nincomplete or certificate-gated; a dry run exits 0. `install-units --teams-config PATH`\nwrites the boot unit that runs this command with --config PATH --boot."
    )]
    RestoreTeams(RestoreTeams),
    /// Whole-team recovery for the registry's team: verify a restore really came back, kick the deterministic driver, or run it. The team is the --registry registry, as with restore
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team verify\n  agentctl --registry ~/project/.agentctl team verify --check-only\n\n`team verify` is standalone and read-only apart from dismissing an allowlisted dialog: any human or agent can run it after an outage to learn, with evidence, whether the team is really back (checks desired-live, units-bridges, queued-not-archived, watcher-dead-agents, pane-at-prompt, coordinator-ack). It prints schema agentctl-team-verify/v1 as JSON and exits 0 only when no check failed, 1 otherwise."
    )]
    Team(Team),
    /// Install, smoke-test, and report this registry's recovery configuration: ordered harness/model profiles (REGISTRY/recovery-profiles.toml), the install-time real smoke round trips they must pass, and the trigger that starts recovery
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl recovery install --write-unit --unit-dest ~/.config/systemd/user\n  agentctl --registry ~/project/.agentctl recovery smoke\n  agentctl --registry ~/project/.agentctl recovery status\n\nEvery subcommand prints a versioned JSON report. install validates (and, with --profiles PATH, copies) the ordered profile file, renders the optional start-recovery unit without enabling it, and runs a full smoke; it reports done only when every enabled profile passed. smoke runs one real tiny structured round trip per enabled profile plus one whole-chain run and records install-smoke.json (no prompt, answer, or secret is recorded). status proves the incident claim, state, stamp and alarm and changes nothing: only an absent file is absent, and a damaged, unreadable, linked, piped, oversized or foreign one errors by path instead of a null claim and exit 0 (#3043)."
    )]
    Recovery(Recovery),
    /// Start recovery for this registry NOW: claim the incident and launch deterministic restore and the recovery-agent supervisor together. The one trigger-neutral entry point for a service unit, a startup script, a container foreground process, or a human
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl start-recovery\n  agentctl --registry ~/project/.agentctl start-recovery --foreground\n\nOne incident per registry per restore epoch: a second live call returns already-running (exit 75) and starts nothing; a claim from a previous boot never blocks. Default returns once restore and the supervisor are launched; --foreground waits with the supervisor (manual and supervised runs on the agents host; the host PID namespace is required, so a descendant container namespace is refused). No service manager is assumed. Prints schema agentctl-start-recovery/v1."
    )]
    StartRecovery(StartRecovery),
    /// Write the user units that restore the team at boot: a persistent herdr-server.service, the agent-restore.service boot hook, agent-watch.service, and a drop-in that orders the chat bridge after Herdr and restarts it on failure (start limits stay with the bridge's own policy). With --bridge NAME, write only that bridge's persistent unit (agentctl-bridge-NAME.service) instead of a transient. With --scheduled, write only the persistent timer/service pairs the team spec names. With --daily-turnover --from CHECKOUT, write the daily services-turnover scheduled entry into restore.json and only its timer pair. With --teams-config PATH, write only agent-restore-teams.service, the boot unit that restores every team that teams file names. Never enables, starts, or reloads anything
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl --herdr-bin ~/bin/herdr install-units --dest ~/.config/systemd/user --bridge-unit chat-bridge.service --dry-run\n  agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --bridge coordinator\n  agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --scheduled\n  agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --daily-turnover --from ~/project/source-mirror.git --after source-mirror-feed.service\n  agentctl install-units --dest ~/.config/systemd/user --teams-config ~/.config/agentctl/teams.json\n\nWith --teams-config PATH, only agent-restore-teams.service is written: a oneshot after\nherdr-server.service that runs `restore-teams --config PATH --boot`, treats exit 74 as\nsuccess, and retries only temporary failures, bounded. With --scheduled, every `scheduled` entry in REGISTRY/restore.json ({name, on_calendar,\ncommand}, command an argv whose first element is an absolute path; on_calendar may name a timezone such as *-*-* 05:30:00 America/New_York, and an entry may also declare timeout_start_seconds, environment, after and success_exit_status, rendered into the service) renders as\nagentctl-scheduled-NAME.service plus agentctl-scheduled-NAME.timer under --dest, each with\nConditionHost set to this host and the timer Persistent=true, so the pair replaces a\nsystemd-run transient and survives reboots. A command argument holding plain spaces is double-quoted, so turnover's --notify value renders\nas written; quotes, a backslash, a control character, $, ; and a backtick still refuse. With\n--daily-turnover, --from CHECKOUT is required and names the checkout or bare mirror turnover\nbuilds from, proved to hold --revision (default main) before anything is written; keeping that\nsource current stays the host's step (a mirror feed, ordered with --after UNIT, or a pull), and\nno source is guessed. It writes the scheduled turnover entry (05:30 America/New_York unless\n--on-calendar, a two-hour timeout, HOME, a built PATH, the XDG roots this shell sets and\nAGENTCTL_AGENT=turnover-timer, exits 0 and 74 as success, and services turnover-notify as the\nnotify command) into REGISTRY/restore.json atomically, keeping every other key and entry, then\nwrites only that pair for this host. --exclude-window 'HH:MM-HH:MM TIMEZONE' (#3075, default none) writes that wall-clock window into the turnover command, so the Persistent timer's boot catch-up inside it, such as '07:00-09:00 America/New_York', defers with a named report at exit 74 and the next scheduled run retries. A differing turnover entry or pair is refused unless\n--force, an identical rerun changes no configuration, and --dry-run writes neither. There\n--agentctl defaults to ~/.local/bin/agentctl, the global binary turnover moves, never the\nsnapshot running the install. Paths are rendered absolute: --agentctl\n(default: this executable, the global binary above for --daily-turnover), --herdr-bin (looked up on PATH when it is a bare name), and\n--registry. A file that exists with different contents is refused unless --force, and --force never\noverrides a unit whose one direct ExecStart names another registry, or a file that could\nnot be read. The other-registry refusal names both registries; either refusal applies\non a dry run too and writes none of the set. The\noutput lists the files and the systemctl commands an operator runs next.\n\nA bridge unit pins the resolved Herdr binary as --registry REGISTRY --herdr-bin PATH, because\nthe user manager's PATH need not hold a home or team directory, and it carries\nRestartPreventExitStatus=78, as the --bridge-unit drop-in does: chat run exits 78 when that\nbinary is gone or its configured target has no record, so the unit stays stopped until someone\nfixes the cause and runs reset-failed and start (#3094 bridge-herdr-path). Refresh preserves a\ncommand rather than inventing arguments, so a reinstalled base alone cannot migrate a refreshed\nbridge: when the destination holds a services drop-in that sets ExecStart=, the report warns on\na dry run too and names the one-line drop-in edit, which is where --herdr-bin belongs there. A\ndrop-in that cannot be read is named unchecked. Removing that drop-in is not the remedy, since\nit would drop the services link, the snapshot plugin home and any extra chat flags."
    )]
    InstallUnits(InstallUnits),
    /// Build compiled snapshots of agentctl and move this registry's long-running services (chat bridges, the agent watcher, headless wrappers run as systemd user units) onto them: list, build, refresh, prune, turnover, team-pin
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl services list\n  agentctl services build --from ~/project/agent-utils\n  agentctl --registry ~/project/.agentctl services refresh --dry-run\n  agentctl --registry ~/project/.agentctl services refresh --only chat-bridge\n\nA service is a systemd user unit whose one ExecStart= command runs an agentctl binary, directly\nor as the command of a `sh -c` script, with --registry resolving to this registry and the\nsubcommand chat run, watch-agents, or run-headless NAME. Snapshots and refresh records live under\n--root (default $XDG_STATE_HOME/agentctl/services): ROOT/snapshots/COMMIT12/ and\nROOT/refreshes/STAMP-COMMIT12/. `agentctl services userguide` explains the whole flow."
    )]
    Services(Services),
    /// Check and repair, every interval: the Herdr server (start herdr_unit), each configured unit (reset-failed and start), each configured timer (restart it when its schedule is broken; never start a timer an operator stopped — reported once as stopped by operator — unless its entry sets repair_stopped; start its service when it still never fires; report, never repair, a service that failed on its last run), slot images (wrkslots image status, on the first pass and every tenth), this boot's restore, and the coordinator's harness. A unit or timer that systemctl could not check, even after one retry 5 seconds later, is a warning: never repaired and never alerted on. Writes health.json and tells the coordinator, at most hourly per problem, about anything it could not repair
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl watch --once\n  agentctl --registry ~/project/.agentctl watch --interval 60\n  agentctl --registry ~/project/.agentctl watch --duty unit_repair=off\n\nWatch reads REGISTRY/watch.json (schema agentctl-watch/v1: duties, herdr_unit, timers,\nbare_shell_grace_seconds, close_bare_shells,\ndaily_turnover_source_max_age_seconds) on every run; the same keys in REGISTRY/restore.json\nstill work as fallback with a warning, and a key in both files is refused; agentctl restore\n--migrate-watch-settings moves them into watch.json, previewing unless --apply. restore.json gives\nwatch its coordinator and its early and late units, and restore reads both files at boot, since it\nstarts herdr_unit and follows the tab duty, the bare-shell switch and the grace.\nTimers entries take {unit, max_age_seconds, repair_stopped}; repair_stopped defaults false:\nan operator-stopped timer is reported once and never started unless it is set true.\nUnit repair honours turnover pins, REGISTRY/turnover.pin or\nREGISTRY/turnover-pins/<unit>.pin (per-unit wins; the services global.pin pins only the\nglobal binary), read fresh for each subject after probing: a confirmed problem whose only\nrepair is pinned is an ok held finding (pinned, pin_path, the pin and its bounded reason),\nnoticed on stderr once per pin (pin_notice, persisted as pin_noted in health.json) and never\ncoordinator-alerted. A timer restart can itself trigger its service (a Persistent=true\ntimer catches up a missed run on activation), so Triggers is resolved before any pin read\nand a pinned triggered service holds the whole stale or schedule-broken repair, with no\nrestart and no cooldown. Schedule-broken with Triggers unusable: could-not-check\nunpinned, held by a valid timer pin, failed by an invalid one; a stale timer whose\nTriggers cannot be read is could-not-check before any pin read, so no pin holds it.\nTriggers naming no one checkable unit stays failing, unrepaired. An empty or unreadable\npin fails the row and starts nothing it gates; an active or healthy pin is named,\ncould-not-check stays could-not-check, and --check-only mutates no pin state. Only unit_repair is pin-gated: the herdr\nduty's start and restore's boot unit starts are not.\nA failed service that exited 78 is reported failing with its manual remedy and\nnever reset or started, on a check-only pass too (#3094 bridge-herdr-path).\nResult=exit-code and Result=start-limit-hit both count when ExecMainStatus=78,\nbecause a unit with no RestartPreventExitStatus=78 reaches its start limit\nwithin about a minute and systemd keeps the last status there. Every start a\npass can make honours it: a configured unit, a schedule-broken timer whose\nrestart or direct start would run that service (no cooldown spent), and the\nherdr duty's own unit. A stale timer needs no query, since a failed service is\nreported rather than called stale. A pin still decides first where one applies,\na properties query that cannot answer repairs nothing, and boot restore still\ntries each configured unit once. The daily turnover is guarded report-only under unit_repair (#3072): a scheduled turnover entry\nwhose pair is absent or not loaded, bound by ConditionHost to another host, disabled, inactive,\nwithout a next elapse, failed on its last run, or different on disk from the entry rendered for\nthis host is a failing daily-turnover finding naming the remedy, with the restore.json entry read fresh on every pass so a reinstall\nwhile the watch runs is judged as written and a restore.json that cannot be read is could-not-check, and so is a loaded pair naming\nthis registry with no entry behind it, which is how a successor host's inert copied units\nspeak. Nothing there is repaired, enabled, or started, no entry and no pair of this registry's\nis silent, and a pair systemctl cannot answer for is could-not-check only when an entry names\nit. The source age is judged only under daily_turnover_source_max_age_seconds\n(#3083, positive seconds, default absent: no row and no Git probe, because a frozen\nfeed and a quiet repository look alike): an entry then also gets a\ndaily-turnover-source row from one read-only git log in its --from at its --revision\n(HEAD when none), failing strictly over the bound with the committer time and both\nremedies, could-not-check where the command names no one absolute candidate or Git\ncannot answer. Nothing is fetched or pulled, the bound is startup configuration, and\nno entry gets no source row.\nDuties (each default on) are notify, status_requests, tab_hygiene, unit_repair, herdr,\nslot_images, restore_check, queue_drain; an off duty is skipped-by-config in every pass.\nstatus_requests is owned by the notifier (watch-agents) in this phase. Example:\n--duty unit_repair=off keeps hygiene and notices while never restarting an owner-managed\nbridge unit. health.json goes to --state-dir (default $XDG_STATE_HOME/agentctl/watch) and\nincludes the effective duties and unprocessed_workspaces: tab hygiene runs every pass\nwhether this boot's restore completed, refused its lanes, or never ran, and each part it\ncould not process (tab_order, closes, label_sync, viewers, promotion, or the whole tab_hygiene pass) is named\nthere with its workspace and reason. Tab hygiene also proves every running headless agent's\nrecorded console viewer from a complete own-workspace census and recreates a proven-dead\none, with a headless_viewer finding per affected agent (recreated, dead, or failed, carrying\nthe viewer row); --check-only, a tab_hygiene duty off, and a pin report it report-only and\ntype nothing. A viewer the census budget never probed is could-not-check (ok null): never a\nfailing finding and never alerted. With --once, exit 0 when every check passed and 1 otherwise,\nso an unproven viewer still exits 1. Without it the watch runs until stopped.\nA long-running watch with tab_hygiene on (not --once or --check-only, and not inside\nagent-watch.service) records itself after each pass in REGISTRY/tab-hygiene-foreground.json\n(pid, start ticks, boot id, last pass, interval): on a host without systemd, run it under any\nsupervisor and tabs check proves it as the foreground runner (#3208)."
    )]
    Watch(Watch),
    /// List this registry's Herdr tabs, run one tab-hygiene pass, or turn tab gardening on, off, and check it: `tabs enable` installs and starts the keeper (the watch daemon, or the timer pair with --timer) after a dry run, `tabs disable --reason TEXT` records the opt-out pin, and `tabs check` proves the tab invariants read-only
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl tabs --dry-run\n  agentctl --registry ~/project/.agentctl tabs enable\n  agentctl --registry ~/project/.agentctl tabs enable --timer\n  agentctl --registry ~/project/.agentctl tabs check --json\n  agentctl --registry ~/project/.agentctl tabs disable --reason \"manual tab layout\"\n\nTab gardening keeps canonical tab order (the lead, coordinators by transitive report count, thread-pinned workers, other workers, unmanaged last; #2950 agentctl-tab-ordering-policy), closes proven bare shells and orphan tabs, and syncs labels, inside the registry's own workspace only, and only on positive evidence. `tabs` alone lists every tab with its verdict and changes nothing; every row carries last_turn_end_at, last_turn_end_outcome, idle_seconds and idle_source (#2990: a verified single row-owner inherits its status clock, transcript or headless-events; splits, duplicates, unclaimed and orphan rows do not, and legacy clocks keep source bare-shell or orphan); --dry-run also names what a pass would do (grace-driven closes as previews); --apply runs one pass now under the grace clocks in REGISTRY/tab-hygiene.json and names anything it could not process in unprocessed_workspaces (workspace, part, reason), as the watch health file does. List, --apply, check, and enable all follow the registry coordinator designation when restore.json names none and report designation_problem when they cannot (a disagreement, an excluded designated name, or an unreadable designation). The listing's pane_missing rows name each Herdr-backend record whose recorded pane Herdr itself proves gone, with the placeholder retire command shape that fits its kind (--retire-dead-native, or --retire-dead-adoption for an adopted record with a valid current-rule harness anchor; no command when neither fits, and a coordinator candidate's row is marked designated_coordinator with no command); rows plan no action and print no token or digest. A protected coordinator's recorded tabs are never closed and its live stale tail viewer is never healed automatically (health and check report stale-tail-protected; only a deliberate repair turns it over); restore may close a protected recorded tab only as a proven-dead replacement. Exit 0 for the listing and --apply. See `tabs enable --help`, `tabs disable --help`, and `tabs check --help` for the gardening commands."
    )]
    Tabs(TabsArgs),
    /// Watch every registered agent and tell its manager, else the coordinator, when one finished its turn with a verdict or needs a human: at a harness approval or permission prompt, idle without a verdict, stalled, blocked or silent while working, inside a long turn with input queued behind it, without progress on a declared metric, looping, or dead. Idle episodes warn the nearest reachable manager at the configured threshold, 4 hours and 12 hours, with a red alert over 24 hours (#2995; standing is the idle exception, pinned is not); other episodes send one notice, queued durably for its recipient; never answers a prompt and types into another agent only to interrupt a stuck turn with input queued behind it (the auto-interrupt policy, --auto-deliver-after); opt-in --auto-recover retries verified transient capacity/rate-limit stops
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl watch-agents --coordinator coordinator --once --check-only\n  agentctl --registry ~/project/.agentctl watch-agents --coordinator coordinator --approval-minutes 5 --idle-minutes 5 --stall-minutes 30\n\nEach pass lists the registry, reads every running or starting agent except the coordinator (paused, mid-move, and agentcloud\nagents are skipped; an unreadable record is watched as unreachable), and classifies it. A condition that holds past its\nthreshold is reported once, as one message queued through the same durable path as `agentctl send`, so a busy recipient\nloses nothing; it counts as reported only once queued, and a failed send is retried on its own doubling backoff without\nholding up any other notice. The recipient is the nearest reachable agent up the agent's managed_by chain that can act on\nit (not one itself reported at a prompt, dead, or with a stuck turn), else the coordinator (`agentctl tree` shows the\nchain). A blocked agent (an approval or permission prompt, or a guardrail refusal) is reported in the pass\nthat sees it, past --min-notice-interval, and between passes a quick look every --blocked-check-seconds reads only visible\nrows for one. Log lines on standard error open with the UTC time. A verdict is a prose line (not tool output) of the agent's last reply (from its first block after the last user turn\non screen) that starts with one of --done-marker once any reply bullet is stripped (--done-marker replaces the DONE:/BLOCKED:\ndefaults). An idle agent with a verdict is reported as child-done after --child-done-seconds (default 0: the pass that sees it),\nas one line of its recipient's digest (#3014), once per turn and escalation level between a finish and idle\nwithout a verdict, except a BLOCKED: verdict first read after idle was told, which bypasses at once; when the registry's landing queue (`agentctl hold`) has agents waiting on it, that line\nsays who is next, and the hold is released only once the digest is queued. The first routine notice after a\nquiet period goes in that pass; later routine digests (a DONE: finish, idle below red, the stall family,\nturn-queued, looping, over-expected, no-progress, background-wait, untimed-tool, auto-interrupt, and a\nstatus-file request) are at least --min-notice-interval seconds apart per recipient (default 600; 0 batches\nper pass; a unit that pins 300 keeps 300). A blocked agent, a BLOCKED: verdict, a dead agent, and a red alert\nover 24 hours bypass the interval and the routine unconfirmed-batch cap, carry the pending routine lines\nin the same message (a failed batch proved not to have reached the queue included; one already queued\nkeeps its own ID and is not repeated), and reset it;\nBLOCKED: is urgent by its marker only when that exact marker is in the --done-marker set. Safety side\nnotices (a delivery jam, a held queue, owner requests stuck, a failed filing, team health) stay direct.\nWhere watch-agents runs a lane sends no completion message: its verdict, reply, and handoff are the report,\nwith the idle episode as backstop; it still sends for a question or when no watcher runs. Run one watcher,\nnot watch-agents and inbox watch together. An agent that was never sent\nwork, or still has prompts queued, is never reported idle, and a Claude Code view scrolled up (`N new messages (ctrl+End) ↓`\nabove the input box) is never judged stalled, idle, or finished until it is back at the bottom. Episode memory lives in\n--state-dir (default $XDG_STATE_HOME/agentctl/agent-watch); a digest batch, its notices, and its derived\nqueue ID are persisted before the send, so a restart retries that batch under the same ID, even if another\nnotice became due meanwhile, and the queue recognises it instead of delivering it twice; a state that\ncannot be written sends no digest, and one watcher runs per state directory. With\n--once, exit 0 only when the team could be probed, no episode other than child-done is reported or due, and no view is\nscrolled up, 1 otherwise.\n\n\"Working\" is classified too (#570). The harness's turn timer is masked before screens are compared, and the tool\ncommands and gate steps under the agent's pinned harness process are read from /proc each pass: one that used CPU or moved\nbytes is progressing; one that did not for --stall-minutes is tool-blocked, named with what it waits on (a file lock and\nits holder, terminal input, a network socket, a pipe, an idle child); no tool and no output or token movement is\nstream-silent. The harness's own transcript (#574: Claude Code's session JSONL, Codex's rollout, Muse's journal, found\nby the record's session id or the files the harness holds open) adds the last event, the last model output, an open model\nrequest, and the tool call in flight with its command and timeout: a call no process runs for (an MCP tool, a sub-agent)\nis tool-blocked once nothing moves; untimed-tool: a call with no timeout running past --untimed-tool-minutes. The report's\n`activity` lists what each transcript says. turn-queued: inside one turn past --turn-minutes with input queued behind it.\nauto-interrupt: a stuck turn with input queued is interrupted and the input delivered (--auto-deliver-after). no-progress: a metric declared with `agentctl progress` unchanged for its hours while working.\nover-expected: a gate step past the p95 of --step-history. looping: the same command or error --loop-repeats times, or a\nretry banner, for --loop-minutes. background-wait: idle on background shells that are gone or idle.\n\nDelivery is watched too (#720): an owner (chat-bridge) request waiting undelivered in any agent's queue past\n--owner-stuck-minutes is reported with the reason its last attempt recorded, with a backoff until delivered, one live copy\nat a time, and each prompt quarantined as a PROBABLE MISROUTE is reported once with what to do next, however old its filing (an unproven quarantine says to resend under the same id, which rechecks arrival);\nboth are watcher-rank notices. A notice about an agent's own queue or composer (owner requests, a delivery jam, a held\nqueue, a draft, a misroute) is never queued to that agent or to one whose queue is stuck: it goes to the coordinator, else\na --notice-fallback, else it is logged and one owner alarm is posted through --owner-alarm-bridge (#844).\n\nQueues are drained too (#804): each pass types every interactive agent's queued prompts (at once when idle, at the next tool boundary for a working Muse or Claude Code agent), so a `send --queue-only` prompt is delivered here, never parked; one still pending past --queue-stale-minutes is a queue_drains row naming the agent and the oldest prompt's age, and keeps the pass not ok. A queue holding only inflight items is drained as well (#1434), because recovery runs inside the drain: a dead claimant's item is quarantined as possibly submitted and never retyped, a live claim is left to its owner, and an item provably never typed is typed by the same pass, with the row naming what was found, quarantined, reclassified as delivered, and left in flight, its typed and quarantined figures taken from the drain results themselves. The row carries each remaining claim's age, its ten-minute inflight bound, and why the drain left it there; a young live claim is ordinary concurrent delivery and stays ok, while a claim past the bound, or one the pass couldn't judge (a paused or paneless agent, any other drain error), keeps the pass not ok without counting as stale. --check-only reports without typing or changing anything on disk.\nBridge-down (#3059): every full pass also checks this registry's discovered bridges and reports bridge_alerts under agentctl-agent-watch/v1; --bridge-undelivered-minutes, --bridge-check-budget-seconds and --no-bridge-alerts state the predicate, limits, route, settings switches and one-watcher-per-registry rule. Notify only; unit repair still needs watch.\n\nWithout it the watch runs until stopped; see the sample user unit in `agentctl userguide`."
    )]
    WatchAgents(WatchAgents),
    /// Check every registered agent once for a health condition and exit: with --blank-working, an agent whose OSC title still reports it working while its terminal grid stays blank. One alert per episode goes to the coordinator; built for a tick or cron caller that runs one pass at a time
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl health --blank-working\n  agentctl --registry ~/project/.agentctl health --blank-working --blank-working-minutes 10 --check-only\n\nOne pass, then exit: the tick-friendly form of the per-agent health checks (a tick or cron caller runs it;\nthere is no loop and no interval). Every registered running interactive agent except the coordinator is probed\nonce: Herdr's `agent explain` must say working under a rule whose region is the OSC title (title-only working;\na state derived from the screen never counts), and its rendered visible grid must be blank in every cell (the\nsame test as the composer_unreadable classification). Agents with no recorded pane (headless, agentcloud,\nstopped, paused) are listed as skipped, and an agent that cannot be probed is listed with its probe_error;\nneither starts nor ends an episode.\n\nAn episode is REGISTRY/.blank-working/NAME.json (schema agentctl-blank-working/v1): the first blank pass\nrecords since, later passes extend it, so the duration accumulates across separate invocations. At\n--blank-working-minutes (default: 5) one alert is queued for the coordinator through the same durable path\nas `agentctl send` (message ID derived from the agent and since, so a retry queues nothing twice); a failed\nalert is logged on standard error, never fails the pass, and is retried by the next pass. Continued blank\nsends nothing more; a pass that sees the grid non-blank or the title no longer working ends the episode, and\nonly a later blank stretch may alert again. `agentctl status NAME` shows an open episode as blank_working\n{since, minutes, alerted}. With --check-only the pass reports what it would alert and sends nothing (episode\nstate still advances). Prints the report as JSON (schema agentctl-blank-working/v1). Exit 0 when no agent is\npast its threshold and no alert failed, 1 otherwise."
    )]
    Health(Health),
    /// List the requests agents raised in their status files that wait for the coordinator: each agent's oldest open request, how long it has waited, and its heading
    #[command(
        after_help = "Examples:\n  agentctl requests\n  agentctl requests --json\n\nTurned on by REGISTRY/status-requests.json, for example\n  {\"status_files\": \"temp/{agent}-status.md\"}\nwhere the path is relative to the directory holding the registry. A request is a `#` or `##`\nheading among the newest of an agent's status file whose heading or text carries the marker\n(default COORDINATOR_RESPOND_PLEASE); it is answered once its heading starts with ANSWERED,\nLANDED or another answered word, or carries [answered: ...]. The first line is the list\n`agentctl send` from the designated coordinator ends with: `0 waiting`, or `N waiting: A 12m\n(heading), B 4m (heading)`; one line per request follows, with its status file and line. Stopped\nagents and the coordinator are not read. Agents come first by their oldest request, on\nexact stamps. An agent whose layout, record or status file cannot be read is named in an\n`incomplete:` first line and an `error:` line (--json: `errors`), beside the requests and\nfailed-queue rows that were read, never an empty list. See `agentctl userguide` for every\nrule and setting. Exit 0, or 1 when the registry has no status-requests.json, it or the\nregistry cannot be read (--json: `error` beside `failed_queue`), or the scan is partial."
    )]
    Requests(Requests),
    /// Record that an agent lands after another (the landing queue), list the queue, or drop a hold. `watch-agents` reads it: when OTHER finishes its turn with a verdict that does not start with BLOCKED, OTHER's child-done notice to the coordinator says NAME is next, and once that notice is queued the hold is marked released. Nothing is ever sent to NAME
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl hold cl-ingest --after cl-dedupe --note \"gate green, ready to push\"\n  agentctl --registry ~/project/.agentctl hold --list\n  agentctl --registry ~/project/.agentctl hold cl-ingest --release\n\nThe queue is REGISTRY/landing-queue.json (schema agentctl-landing-queue/v1). One hold per NAME: a new hold replaces the old.\nA chain (B after A, C after B) advances one step per finish. A released hold stays listed, with released_by and\nreleased_at, for a day. Prints the queue as JSON; --release exits 1 when NAME had no hold."
    )]
    Hold(Hold),
    /// Declare what counts as progress for an agent, show it, or clear it: a file the agent updates (optionally only its lines containing --matching) or a command whose output is the metric. `watch-agents` tells the coordinator when the metric has not changed for --hours while the agent works; new output, status lines and heartbeats are activity, not progress
    #[command(
        after_help = "Examples:\n  agentctl progress lane-a --file status.md --matching 'crashes recorded' --hours 6\n  agentctl progress lane-a --command 'ls results/*.json | wc -l' --hours 4\n  agentctl progress lane-a\n  agentctl progress lane-a --clear\n\nThe declaration is REGISTRY/.progress/NAME.json (schema agentctl-progress/v1). A relative --file is read from the agent's\nworking directory; --command runs there with sh -c, for at most 30 s, once per watch-agents pass, and its standard output is\nthe metric (a failing command is no evidence of change). A dispatcher declares the metric right after `agentctl start`.\nPrints {name, progress} (null when none is declared) or, with --clear, {name, cleared} as JSON; --clear exits 1 when there\nwas nothing to clear. The Rust edition only."
    )]
    Progress(Progress),
    /// Compare every registry record with what runs it -- live Herdr state, or a headless wrapper over its control socket with its queue and event log (#3091) -- and report each mismatch; also list under native_session_duplicates every native session id recorded under more than one name (live or archived), with each binding's recorded_at and source, and report under registry a bridged team that does not link the agentctl-chat skill in .agents/skills and .claude/skills or at user level (#3136). Read-only unless --repair-labels, --repair-native-sessions, or --archived-native-sessions-apply. Exit 0 when clean, 1 with findings; the archived-session report exits 0
    #[command(
        after_help = "Examples:\n  agentctl doctor\n  agentctl doctor --archived-native-sessions"
    )]
    Doctor(Doctor),
    /// Rewrite a literal string to [redacted] across one agent's processed queue and events (and, with --include-archived, its archived records' processed queues). Event logs are rewritten only when the agent is stopped. Never touches the live inbox or in-flight entries; refuses while the agent is mid-delivery. Backs up each touched file (0600) under REGISTRY/backups and appends audit lines that never contain the string. Uncovered: queue/failed and queue/cancelled, agent.json, misroutes/readback, chat bridge state, harness transcripts
    #[command(
        after_help = "Examples:\n  agentctl redact reviewer --literal SECRET --dry-run\n  agentctl redact reviewer --literal SECRET --include-archived"
    )]
    Redact(RedactArgs),
    /// Move a registry's agents from the old layout (REGISTRY/NAME/, REGISTRY/.NAME.lock) to layout 2 (REGISTRY/agents/NAME/, REGISTRY/locks/NAME.lock), so the registry's fixed files are not buried among per-agent entries. Reports what it would do unless --apply
    #[command(
        name = "migrate-layout",
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl migrate-layout\n  agentctl --registry ~/project/.agentctl migrate-layout --apply\n  agentctl --registry ~/project/.agentctl migrate-layout --apply --wait 60\n\nEach agent moves by one atomic rename while agentctl holds its old and new lifecycle locks and the registry's\nidentity lock; a crash leaves every agent wholly in one layout, and a rerun continues. An agent whose directory\nanother process has open or works in (a headless wrapper, a drain), whose record names paths inside it (a turn\nrunner's home), or whose old and new lifecycle locks the migration's one ordinary-rank acquisition cannot take within --wait, is left where it is and listed under left; rerun once it is idle. That acquisition checks both layouts' rank gates across both lock attempts and holds neither lock while it waits, and a waiter that resolved layout 1 registers on both layouts' gates in its own one acquisition, so neither this migration nor lower-ranked work that resolves layout 2 after the move can pass a registered urgent or watcher waiter before the 300 s deference cap; when the move went first, that waiter already holds the layout-2 lock. A name with an agent in both layouts is listed under\nconflicts and never touched; only a directory holding an agent record ever moves; a top-level directory without one (a queue-by-path leftover, or an unknown directory a newer build created) is listed under strays, reported and left in place, and known registry directories (restore/, locks/, archive/, bridges/, ...) are never agents. After the move, the old lock files nobody holds are deleted; .coordinator.lock stays.\nRunning it again changes nothing. Prints {registry, apply, layout_before, layout, moved | would_move, left,\nconflicts, strays, removed_lock_files | would_remove_lock_files, kept_lock_files, legacy_support_ends, removal_issue};\nexit 0, or 1 when something was left or conflicts.\n\nCommands that change an agent (start, adopt, stop, send, rename, revive, ...) run the same migration first, without\nwaiting for any lock, and print one notice on standard error when anything moved; set AGENTCTL_LAYOUT_AUTO_MIGRATE=0 to turn that off. Builds older than layout 2 cannot\nsee moved agents, and the tripwire REGISTRY/agents/agent.json makes them refuse to start, adopt or deliver in the\nregistry instead of misreading it: upgrade every agentctl and agent-teams that uses a registry, and the wrkslots\nliveness probe copies, before migrating it. The old layout stays readable until 2026-11-26."
    )]
    MigrateLayout(MigrateLayout),
    /// Archive an exact stale registration and its queued work without stopping any runtime; then use adopt to register the verified live pane
    #[command(
        after_help = "First inspect agent.json and compute sha256sum. Use --dry-run before applying. A matching live registration is refused. An incomplete revive additionally requires its journal SHA-256; a live candidate must be pinned by pane and observed session. Archives preserve the original record, queue and revive artifacts. Rerun the same pins after an interruption; never replay the archived prompts automatically."
    )]
    RetireStaleRegistration(RetireStaleRegistration),
    /// Stop an owned runtime, or safely unregister an adopted one, and archive state
    #[command(
        after_help = "Examples:\n  agentctl stop reviewer\n  agentctl stop sub-cloud-worker\n  agentctl stop reviewer --retire-dead-adoption --expected-token TOKEN --expected-record-sha256 SHA256\n\nFor an agentcloud agent, stop runs `agentcloudctl halt` (the open run is interrupted and no new\nrun starts), closes the recorded agentterm pane, runs `agentcloudctl archive`, and archives the\nregistry record. A halt failure changes nothing locally. stop does not release the node\nreservation; the orchestrator releases it on its own schedule after the halted session goes\nidle (check `agentcloudctl inspect -s SESSION_ID`).\n\nA headless turn-runner worker is retired only when every process its runtime recorded has\nprovably exited: stop --expected-token then archives the record with its runtime home and leaves\nthe tmux window or Herdr tab in place. A live or unprovable runner exits 69 and changes nothing.\n\nA headless (run-headless) agent's stop signals nothing itself: it asks the wrapper over its control\nsocket to stop, waits for it to exit, and archives the record; the wrapper ends its harness's process\ngroup and leftover writers of the session in its own Linux session only. stop refuses, changing\nnothing, when that would end the process running it (the agent's own harness or its session, or a\ncaller that runs the session while an older wrapper still ends every writer on the host). Once it\nholds the wrapper's lock it also refuses, naming the process, while a harness a previous wrapper\nstarted still runs, kept slot or not: stop that process first, then rerun. It does not\nstop or disable a systemd unit; the result notes the unit to disable.\n\nKeep-slot teardown (#3000), per case:\n1. Live, handed-off, released, dirty, or successor-held slot (read any handoff first):\n     agentctl stop NAME --keep-slot\n   Only the recorded pane closes, or for a headless lane only its wrapper is asked to stop (#3328); the slot stays awaiting a coordinator decision. A plain stop of a slotted lane judges the slot's blockers first, headless included, and the lane's own live harness counts among them, which is why this is the ordinary teardown.\n2. Harness exited, its pane at the idle shell: that command refuses asking for a token\n   and prints the exact Recovery command; run it as printed (it pins the registry and\n   Herdr): agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME\n   --expected-token=sha256:<12 hex> --keep-slot. That closes the exact recorded pane.\n3. Unknown native: `agentctl status NAME` prints dead_native_recovery -- the token\n   marker, the raw agent.json SHA-256, and the whole command; run that command as\n   printed: agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME\n   --retire-dead-native --expected-token=sha256:<12 hex>\n   --expected-record-sha256=<64 hex> --keep-slot. It re-proves Herdr reports the agent\n   gone (or the previous-boot proof), archives the pinned record bytes, and closes no\n   pane; an unknown or mismatched agent still in the pane refuses identity.\nA stopping record -- a stop that died before archival -- takes cases 2 and 3 on the\nsame proof (#3050)."
    )]
    Stop(Stop),
    /// Signal one PID only when its command line and start time match what you recorded, and never a thread, the user manager, the Herdr server, another unit's main process, or a process this team cannot prove it owns. Use this instead of a raw kill
    #[command(
        name = "kill-pid",
        after_help = "Example: agentctl kill-pid 1234 --expect-cmdline 'sleep 60' --expect-start 987654\n\nRefusals print the reason and exit 1. Run it in the host PID namespace, or queue the team driver's kill-pid action with team act: a descendant namespace, a damaged registry or relevant configuration, an unproved process and a user-manager unit list that cannot be run, timed out, failed, ran past a cap or did not parse whole all refuse before any signal, never as empty state. The user manager is the user@ main process, proved by its exact program and first argument or its init.scope cgroup; the configured herdr_unit main process refuses however it is renamed or listed. REGISTRY/kill-pid.jsonl is opened, proved private and locked before the signal, the full process identity is rechecked, through a pinned pidfd where the kernel has them (a numeric signal only where pidfds do not exist), and one line is written and synced after it: log-unproved sent nothing, log-failed says the signal was sent. A unit role can still change after the list is read, because the pidfd proves the same process, not the same role, and this direct command carries no boot id (the team action does). A command-line mismatch names only pid and comm, and the success report and log record pid, comm and a command-line SHA-256, never the command line. Record the expectations from /proc/PID/cmdline and field 22 of /proc/PID/stat before you need them: a reused PID fails the start-time check and is refused."
    )]
    KillPid(KillPid),
    /// Relaunch a dead local agent by replaying its recorded launch spec and conversation, carrying its queued prompts into the new generation
    #[command(
        after_help = "Examples:\n  agentctl revive reviewer\n  agentctl revive --all --dry-run\n  agentctl revive reviewer --expected-token TOKEN\n  agentctl revive reviewer --abandon-candidate\n\nA live or unverifiable harness is never relaunched. Recovery opens a fresh tab, verifies the\nresumed runtime, archives the complete old generation, then closes only its proved stale pane.\nThe launch spec (`launch_spec` in status) is what ran: start writes it, adopt and anchor read it\nfrom the pinned process's command line. A record without one is rebuilt from its launch policy\nand profile. An adopted agent needs a spec, and its old pane is left open; the replacement is\nowned. An interrupted revive reserves the name until the same command finishes publication or\ncleanup. When its candidate is proved dead (its pane gone, or holding only an idle shell), the next\nrevive marks the attempt failed, keeps it under REGISTRY/.revives/.abandoned/ with the evidence, and\nlaunches again; --abandon-candidate does so for a candidate that cannot be proved either way, never\nfor one whose harness runs. A headless (run-headless) lane revives in place (#3328): its wrapper is the liveness, so a lane in harness-restart backoff is alive and a silent socket under a held lock is blocked rather than dead, and the relaunch keeps the token, session, queue and any recorded slot, which the wrapper re-proves before it spawns. Turn-runner workers and remote agentcloud sessions are refused."
    )]
    Revive(Revive),
    /// Restart a live agent in its own pane with its recorded session
    #[command(
        after_help = "Example: agentctl restart reviewer --when-idle\n\nExits the harness gracefully at an idle turn boundary, relaunches it in the same pane/tab resuming its recorded session, re-pins it, restores its Herdr name, transfers its wrkslots slot ownership, and queues a re-arm notice (background shells, monitors and session crons do not survive a restart). Refuses with nothing changed when the session is unknown or contradicts the running argv, when input is queued, when Muse's panel lists background items (a running shell, a watching monitor, a live sub-agent, or an unrecognised non-finished row; each is named, and --stop-background-tasks, whose consent covers the items listed at the moment of exit, stops them recorded in the report and re-arm notice), or when Claude Code, whose screen counts background work without naming it, shows its background-task exit dialog."
    )]
    Restart(Restart),
    /// Give a finished lane a new task in a fresh session: end its old session and relaunch it in
    /// its slot, optionally on another harness or model, with your brief as
    /// the new session's first prompt (#3137)
    #[command(
        after_help = "Examples:\n  agentctl replace mu-foo --file brief.md\n  agentctl replace mu-foo 'Review the parser change' --profile claude-worker\n  agentctl replace mu-foo --file brief.md --handoff-file notes.md --cancel-pending\n  agentctl replace mu-foo --file brief.md --dry-run\n\nThis is the send you shouldn't make. Unrelated work sent to a running lane makes every later turn carry context that doesn't help, so replace ends that session instead and starts a fresh one under a brief that stands on its own. Only finished lanes by default: a lane that isn't already idle refuses and names the status, --when-idle waits for the turn, and --force interrupts it, stops its background items and discards its queued UI input. Force never answers an approval prompt, and it doesn't decide agentctl's queue, because prompts there are other senders' work.\n\nThe slot and working directory survive, recycled onto a fresh branch; chat bindings, children and the coordinator designation do not, exactly as deleting and starting new would leave them, unless you pass --keep-bindings. The conversation, goal, background shells, monitors, crons, progress metric and landing hold don't; the old generation stays archived and its transcript stays on disk. A launch carrying profile environment always gets a fresh tab and the old pane closes, because a reused shell can't receive those values; that's the normal case, since our Muse profiles all carry it, and the result says so in its presentation field. --name renames the lane for its new task.\n\nHeadless, cloud, tmux, relay, adopted foreign and unrecognised panes refuse by name. Headless work that should continue under a handoff is `agentctl turnover`."
    )]
    Replace(Replace),
    /// Exit every running agent at an idle turn boundary, recording sessions and panes for restore
    #[command(
        after_help = "Example: agentctl shutdown --wait 600\n\nGentle Herdr-server shutdown: every running local agent is exited at an idle turn boundary (never the caller), and the report records each lane's pane and session so `agentctl restore` can bring the identical layout back. Run it from an external helper, not from a session it would exit."
    )]
    Shutdown(Shutdown),
    /// List registered agents with live status or an explicit probe error
    #[command(
        after_help = "Example: agentctl list --registry .agentctl\n\nEvery row carries last_turn_end_at, last_turn_end_outcome, idle_seconds and idle_source (#2990; see `agentctl idle --help`; --no-probe rows leave them null). A probed interactive Claude Code, Codex or Muse row reports the latest model its transcript tail names (#2838: Muse's last per-run model configuration, Claude Code's last own assistant model, Codex's last turn-context model) as resolved_model and effective_model, in the row only and with no record write; model_source still names the declared model's source, and an unreadable transcript, a timed-out or unprobed row, and cloud, headless and unknown agents keep the stored fields. Rows print in the owner ordering (#2950 agentctl-tab-ordering-policy), the same order tab sync keeps: the lead (the designated coordinator and liaison seats), then coordinators by transitive report count descending, then workers pinned to a live chat thread, then other workers; ties break by agent name ascending.\n\nEvery row also carries the registry's tab_hygiene object {state: on|off|pinned-off|unknown, via: watch|timer|none, unit, duty_tab_hygiene, pin_reason, last_pass, fix, detail}: whether tab gardening runs for this registry, detected read-only by the exact keeper and timer unit names plus the watch health file (no other unit is listed). When the state is off, one stderr warning line names `agentctl tabs enable`, the command that turns gardening on. Every row also carries unchecked_bridges (#3085): journal-bearing bridges the ordering could not judge, ranked for nobody and named rather than skipped; where no row stands, stderr names each one."
    )]
    List(ListArgs),
    /// Show durable metadata, queue state, and the live runtime probe
    #[command(
        after_help = "Examples:\n  agentctl status reviewer\n  agentctl status reviewer --message review-1\n\nThe report carries last_turn_end_at, last_turn_end_outcome, idle_seconds and idle_source (#2990; see `agentctl idle --help`). A probed interactive Claude Code, Codex or Muse row reports the latest model its transcript tail names (#2838: Muse's last per-run model configuration, Claude Code's last own assistant model, Codex's last turn-context model) as resolved_model and effective_model, in the row only and with no record write; model_source still names the declared model's source, and an unreadable transcript, a timed-out or unprobed row, and cloud, headless and unknown agents keep the stored fields. With --message ID, prints only that prompt's definite state (what `agentctl receipt NAME ID` prints, with its exit status: 0 delivered, 75 pending/held/inflight, 76 failed, 65 cancelled, 1 unknown), including its recipient token marker, deadline, and resend decision (#2874).\n\nWhile a blank-working episode is open for the agent (see `agentctl health --blank-working`), the report\ncarries blank_working {since, minutes, alerted}: when the blank stretch was first seen (Unix seconds), how\nmany minutes the health passes have seen it span, and whether the coordinator was told. The field is absent\nwhen no episode is open; this command records no episode of its own.\n\nThe report also carries the registry's tab_hygiene object {state: on|off|pinned-off|unknown, via: watch|timer|none, unit, duty_tab_hygiene, pin_reason, last_pass, fix, detail}: whether tab gardening runs for this registry, detected read-only by the exact keeper and timer unit names plus the watch health file (no other unit is listed). When the state is off, one stderr warning line names `agentctl tabs enable`, the command that turns gardening on."
    )]
    Status(StatusArgs),
    /// Print deterministic idle measurement and the visible turn-end timeline as JSON
    #[command(
        after_help = "Examples:\n  agentctl idle\n  agentctl idle --agent reviewer --agent worker-1\n  agentctl idle --agent reviewer --since 1765400000 --until 1765490000 --limit 50\n\nPrints schema agentctl-idle/v1: generated_at, the bounds and limit, turn_ends_returned and\nturn_ends_truncated, and agents by name. Each agent carries agent_status, last_turn_end_at\n(Unix seconds), last_turn_end_outcome, idle_seconds, idle_source and turn_ends [{at, outcome,\nsource}] oldest first. Interactive Claude Code, Codex and Muse agents measure the bounded tail\nof their own session transcript (source transcript); headless agents measure the bounded window\nof their exact turn.completed event log (source headless-events). No timeline database is kept,\nso ends older than that window are not visible. idle_seconds is set only when no turn, request\nor foreground tool is open and live status is idle or done; a historical last turn end may stay\nwhile working. Cloud, agy, unknown TUIs, timed-out probes and agents with no trustworthy turn\nend carry explicit nulls: creation time, last output and file times never fabricate a clock.\n--since and --until filter turn ends only, never the current measurement; --limit bounds ends\nacross every agent, keeping the newest. Status, list and tabs rows carry the same four fields\n(tabs only for a verified single row-owner; legacy bare-shell and orphan clocks keep those\nsources). Exit 0, or nonzero for a refused bound or unknown --agent."
    )]
    Idle(IdleArgs),
    /// Persist and deliver a prompt when the agent is ready
    #[command(
        after_help = "Examples:\n  agentctl send reviewer 'Review the diff'\n  agentctl send reviewer --file task.txt --message-id review-1\n  agentctl send --to-manager 'The gate is green'\n  agentctl send --to-children --file brief.md\n\nRelationship addressing (#1904): --to-manager and --to-children name no recipient; the caller is\nproved by process ancestry as `agentctl manage` proves its caller, and an unproved caller is\nrefused. --to-manager delivers to the caller's recorded managed_by; with no manager it delivers to\nthe designated coordinator and the header says so (`to-manager: none recorded; designated\ncoordinator`); with neither it refuses. --to-children delivers one durable copy to each live agent\nwhose managed_by is the caller and prints who got it; an explicit --message-id is suffixed per child.\nA send to an ancestor that is not the direct manager, or a descendant that is not a direct child,\nis marked in the header `skip-level: SENDER -> TARGET via CHAIN`; direct, peer and unrelated sends\nstay plain. The mark is computed at send time; no record field is added.\n\nFor an agentcloud agent the prompt is journaled by `agentcloudctl send --end-of-turn`, up to\n102400 bytes: the sender header leads, so slash-shaped text such as /goal is ordinary text\nand is not interpreted (`agentctl goal` is separate and unchanged). When --from-session\n(default: $AGENTCLOUD_SESSION_ID) names a different agentcloud session, agentcloudctl refuses\nthat send, so the prompt goes as an attributed `agentcloudctl send-message` from that session\ninstead; it arrives as an ordinary input and a /goal is not interpreted. An explicit\nhuman send (--from-session '') from inside a different agentcloud session is refused, never\ndisguised. --message-id becomes the idempotency\nkey, so repeating it journals nothing new; without it agentctl generates and prints one. The\ndelivery timeouts and --max-attempts do not apply.\n\nA send to a headless agent persists the prompt first and prints one receipt JSON line to\nstandard error before any delivery wait (#2590): agent (the resolved recipient), message_id,\noutcome pending, queued true, and receipt, the `agentctl receipt NAME ID` command that says\nwhere the prompt ended. A caller that times out during the wait can read that line instead\nof re-sending; standard output stays one JSON document. A headless send exits by its outcome (#3091): 0 delivered, 75 pending, 76 possibly submitted, 65 cancelled, 1 unknown (the input vanished, or its queue could not be read), as `receipt` does; --queue-only pending stays 0, because a durable enqueue is what it asked for.\n\nEvery prompt opens with a sender header line naming who sent it and how, for example\n`[from cl-foo via agentctl · reply: agentctl send cl-foo]`. The sender is the registered agent\nwhose harness runs this command, else $AGENTCTL_AGENT, else the nearest claude, codex, muse or agy\nancestor (`claude:PID@HOST`), else `human@HOST` at a terminal or `unknown@HOST`. Without\n--raw-slash no option suppresses it: slash-shaped text such as `/compact` is attributed\nordinary text under the header, --file included. --raw-slash alone delivers one trimmed slash line bare, and only\nfor a positively proved coordinator or the owner console (see its help)."
    )]
    Send(Send),
    /// Deliver queued prompts that are known not to have been submitted
    #[command(
        after_help = "Examples:\n  agentctl drain reviewer --ready-timeout 60\n  agentctl drain reviewer --deadline 40 --lock-timeout 10 --max-items 1\n\nThe drain types inbox/ and inbox.v2/ together, oldest first, one prompt at a time, except that\nthe owner's prompts (chat-bridge requests and console input) go ahead of the agent backlog. Just before typing each prompt it\nchecks for a tombstone (agentctl cancel) and for an expired --ttl, and sets such a prompt aside in\ncancelled/ instead. A prompt refused as composer_unreadable (a blank terminal grid while Herdr still\nproves the harness working in its pinned foreground process; nothing was typed) is probed again\ninside the same drain after 15 s, then 60 s, then 5 min, bounded by --max-attempts, --deadline and\ncancellation; each probe re-runs readiness and the inbox -> inflight -> processed flow, so a pane\nthat recovers delivers exactly once, and one that does not stays pending with the\ncomposer_unreadable reason recorded in its delivery_error (also shown by agentctl status).\nExit 0 when every examined prompt was confirmed, 75 when prompts remain pending\n(not ready, a bound reached, or a lock timeout), 76 when one was quarantined as possibly submitted,\n65 when every examined prompt was set aside untyped, and 1 when one's queue state is unknown;\na quarantine outranks a remainder, and a headless drain exits by its settle's outcome as a send does (#3091)."
    )]
    Drain(Drain),
    /// Inspect or acknowledge failed queue entries
    #[command(
        after_help = "Examples:\n  agentctl failed list reviewer\n  agentctl failed ack reviewer --all\n  agentctl failed ack reviewer msg-1 msg-2\n\n`failed list NAME` shows the agent's failed entries. `failed ack` moves the named entries (or every one with --all) to failed-archive-<date>/ beside the queue's failed/ and records them shown, so no digest names them again. NAME must be a registered agent: an unknown name is refused and never creates a queue. Exit 0 when every named entry was archived, 1 when one names no failed entry."
    )]
    Failed(Failed),
    /// Retire pending queue entries so they are never typed
    #[command(
        after_help = "Examples:\n  agentctl queue retire reviewer --dry-run\n  agentctl queue retire reviewer --entry msg-1 --reason 'delivered by hand'\n  agentctl queue retire reviewer --all-pending --reason 'delivered by hand'\n\n`queue retire NAME` moves pending entries (inbox/ and inbox.v2/) to cancelled/ with --reason recorded, through the same tombstone as `agentctl cancel`, so no drain types them later as duplicates of a prompt delivered by hand. NAME must be a registered agent: an unknown name is refused and never creates a queue. --entry names one message ID and may be repeated; --all-pending takes every pending entry. --dry-run lists what would be retired and moves nothing (with no selection it lists every pending entry). Retiring an entry already in cancelled/ is a no-op. Prints one JSON object {agent, dry_run, retired: [{id, outcome}]}; exit 0 when every named entry is retired, already cancelled, or tombstoned for the drain holding the queue, 1 when one is inflight, too late, or unknown."
    )]
    Queue(Queue),
    /// Follow a headless agent's event log: one line per event (turns, prose, tools, inputs with their sender), read-only and lock-free
    #[command(
        after_help = "Examples:\n  agentctl tail coordinator --follow\n  agentctl tail coordinator --last 50 --types assistant.text,turn.\n  agentctl tail coordinator --json --since 4180\n  agentctl tail coordinator --at 4182\n\nThe log is REGISTRY/agents/NAME/events/<generation>.jsonl (schema v1, one JSON object per line; see\n`agentctl userguide`). Any number of tails may run beside the agent; closing one never touches it.\nA hole in the sequence (pruned or unreadable lines) prints as a gap line. Not to be confused with\n`agentctl read --output tail`, which reads an interactive agent's pane."
    )]
    Tail(Tail),
    /// Follow a local headless agent and type to it: the tail --follow rendering above an owner input line, each line queued by the wrapper as a plain user turn with its origin logged
    #[command(
        after_help = "Examples:\n  agentctl console coordinator\n  agentctl console coordinator --last 50 --types assistant.text,turn.\n\nLocal headless agents only, and only for the owner at a terminal: standard input and output must be terminals in the foreground, AGENTCTL_AGENT and AGENTCLOUD_SESSION_ID must be unset, and no coding-agent harness may be an ancestor; the wrapper re-checks the peer of every line. A console inside Herdr records its tab as the agent's viewer, best-effort, unless a viewer pass is already running. Enter sends the line as a plain user turn (no sender framing); a bracketed paste is one message; approve aN and deny aN [reason] answer a headless approval and are never sent as messages; /help lists the console commands locally and any other /command is refused locally (neither is ever queued); /effort LEVEL and /model NAME record the override and relaunch the wrapper at the next turn boundary (bare /effort or /model shows a numbered local menu first); /interrupt (or Ctrl-C twice on an empty line) interrupts the running turn; Ctrl-D or /quit leaves, printing a disconnected notice. Leaving never touches the agent. `tail` stays the read-only follower."
    )]
    Console(Console),
    /// List the harness sessions an agent name has run, oldest first: how each began (start, adopt, resume, fresh, rebound, takeover, handback), how it ended, and its transcript; read-only
    #[command(
        after_help = "Examples:\n  agentctl history cl-foo\n  agentctl history cl-foo --all --json\n  agentctl history --session 10154bdf-b1c8-411a-80b2-55d024f32713\n\nLifecycle commands (start, adopt, attach-self, stop, retire-stale-registration, revive, rename,\nrestore, takeover, handback, bind-session, anchor) append to REGISTRY/.lineage/NAME/entries.jsonl after they run (schema agentctl-lineage/v1).\nThe lineage is advisory: routing never reads it, and generations nothing recorded (before this\nbuild, or by another build) are filled in from REGISTRY/archive/ and the live record, marked\nunrecorded. A line groups one continuous piece of work; start begins a new one. Times are\nlocal (set TZ to choose the zone). Exit 1 when the name has no entries, archived generations or\nlive record."
    )]
    History(History),
    /// Read pacing telemetry back: held judgements joined to delivery receipts, with delay and burst size by sender, recipient and tier; read-only
    #[command(
        after_help = "Examples:\n  agentctl pacing\n  agentctl pacing --days 30\n  agentctl --registry ~/project/.agentctl pacing --state-dir ~/.local/state/agentctl/agent-watch\n\nWatcher drains append one body-free row per pacing judgement to pacing-telemetry/<UTC day>.jsonl in the agent watcher state directory, pruned after 90 days (#3131 message-pacing); the legacy pacing-telemetry.jsonl beside it still reads. One held message is judged again on every drain, so the report groups rows by registered recipient and message id before counting, then joins each held message to the processed receipt with that exact id in the live queue or an archived generation of the same name. An id found in more than one place reads as ambiguous, a copy that doesn't prove this message reads as invalid_receipt whatever lane it sits in (acknowledged failures in failed-archive-*/ included), and rows without a valid recipient and message id count as unjoinable rather than being guessed at. A held outcome is uncertain when the archive census or a queue search couldn't see everything, so incomplete evidence never reads as empty or definite. Malformed lines, conflicting rows, skipped files and archive or queue problems count in coverage too; out_of_window_rows covers only the files read, and day files outside the window are listed unread.\n\nThe JSON (schema agentctl-pacing/v1) carries groups by sender, recipient and tier beside a rollup per recipient. queue_delay_seconds is total queue delay for held messages a valid receipt joined, watcher cadence and a busy pane included, so it isn't the part pacing caused; first_held_in_window_to_confirmed_seconds has the same limit after a prompt comes due, and it starts at the first held judgement the window saw: the window filters judgements before folding, so a message held before it and judged due inside it doesn't count as held. Percentiles take the nearest rank. Rename aliases aren't resolved, so rows under a lane's old name read as missing. Burst size is the most distinct judged messages queued in any rolling 60 seconds, and the most joined held messages confirmed in any rolling 60, because a clock minute would split a real burst. Only watcher-judged messages appear, so this isn't total recipient traffic, and the rows carry no coalescing, refusal or held-by reason for the report to claim. Message bodies never reach the output. A state directory with no telemetry reports empty; a telemetry file that can't be read safely and whole is an error naming it. Exit 0 when the report is written."
    )]
    Pacing(Pacing),
    /// Continue a headless agent in a fresh harness session: ask it for one self-contained handoff, stop its wrapper at a turn boundary, switch the record to a new session, queue the handoff as the new session's first input, and start the wrapper again; same name, token, queue and slot
    #[command(
        after_help = "Examples:\n  agentctl turnover cl-foo\n  agentctl turnover cl-foo --handoff-timeout 1800\n  agentctl turnover cl-foo --no-ask            # the harness is wedged: a mechanical handoff\n  agentctl turnover cl-foo --handoff-file notes.md\n  agentctl turnover cl-foo --abort\n\nThe agent writes its handoff to REGISTRY/.lineage/NAME/handoffs/<n>.md, ending with the nonce line\nthe request gives; the turnover continues once that line is there and the agent is idle. Messages\nsent meanwhile wait in the queue and reach the new session after the handoff. The journal\nREGISTRY/.lineage/NAME/turnover.json records the phase, so rerunning the same command continues an\ninterrupted turnover: a lost request is repaired under its recorded identifier, a cancelled or\nfailed one is named with its remedies, and --no-ask or --handoff-file in the asking phase cancels\nthat request and writes a different handoff number. One turnover per agent runs at a time (a\nkept old name resolves first), state the journal cannot prove, a paused or drifted record, and a\nchanged handoff are refused with the journal intact, and the turnover mark stands until the\nhandoff prompt does. The lineage records the old session as ended (turned-over) and the new one\nwith relation turnover and the handoff (agentctl history NAME). Headless agents only in this build.\nExit 0 when turned over (or aborted), 75 when no handoff arrived in time (the agent is unchanged)."
    )]
    Turnover(Turnover),
    /// Run a headless agent's wrapper in the foreground: one persistent harness process (Claude Code stream-json, Muse serve, or Pi RPC) that is the only drainer of the agent's queue; normally run by a systemd user unit
    #[command(
        after_help = "Examples:\n  agentctl run-headless coordinator\n  agentctl install-units --headless coordinator --dest ~/.config/systemd/user\n\nThe wrapper resumes the agent's recorded session when Claude Code has a transcript for it,\nrecovers inputs a previous wrapper left in flight from that transcript, writes the event log,\nand serves REGISTRY/agents/NAME/control.sock. SIGTERM closes the harness's input, waits up to 60 s for\nit to finish, and exits 0. An unexpected harness exit restarts it with --resume (backoff, at\nmost 5 in 10 minutes), then exits 1. Exit 75 when another wrapper already serves NAME. A recorded stop (stop-requested.json in the agent directory, written by a control stop or by agentctl stop finding no wrapper) makes the next wrapper start exit 0 at once without starting the harness, consuming the record; an explicit start or relaunch clears it without that exit. A slotted lane's wrapper refuses to run inside a mount view (a coordinator box or a slot box) before it writes anything or asks the slot manager, since nothing can leave a user namespace from inside it and a cgroup lane would keep the caller's view with every slot writable; run it under its systemd user unit, which the refusal names. Profile environment entries refuse every headless relaunch by name, slotted or not, because the wrapper would set them on the whole child it spawns, slot manager included; the profile file itself is the one start recorded as configuration_root, never a file in the lane's slot, and a slotted lane started before its v2-slot stamp takes that stamp here, before anything spawns."
    )]
    RunHeadless(RunHeadless),
    /// Record a new reasoning effort for a live agent (#1216 agentctl-effort-option): headless agents apply it from the next wrapper launch, TUI agents at a safe point or on restart --resume; a mid-turn agent is never interrupted without --urgent
    #[command(
        after_help = "Examples:\n  agentctl set-effort coordinator high\n  agentctl set-effort coordinator medium --urgent\n\nThe level is validated against the agent's harness (Claude Code: low, medium, high, xhigh, max; Muse: none, minimal, low, medium, high, xhigh, max, ultra; Codex: minimal, low, medium, high, xhigh, max, ultra) and recorded in the agent record at once, overriding its profile. Headless agents apply it when their wrapper next launches (restart the unit or the wrapper to apply now); TUI agents apply it at a safe point through the harness control where one exists, otherwise on restart --resume. Without --urgent a mid-turn agent is left alone and the change is reported as recorded, not yet effective. Prints {name, effort, previous_effort, applies}."
    )]
    SetEffort(SetEffort),
    /// Record a per-agent model override, or change an idle Muse pane live (#1396 agentctl-console-effort-model, #2988 agentctl-live-model-change): plain form wins on relaunch; --live proves the pane switch before recording it
    #[command(
        after_help = "Examples:\n  agentctl set-model coordinator claude-sonnet-4-5\n  agentctl set-model worker model-second --live\n\nPlain form validates the model shape and records an override for relaunch (status effective_args then carries it, launch values redacted without --show-argv, and the relaunch clears the stale resolved model before capture, #2838); AgentCloud refuses, because recording and restart do not patch its cloud session. --live supports a local interactive Muse pane only. It needs a verified idle pane, empty editor, and empty agentctl and Muse queues; it pastes /model MODEL once, presses Enter once, and records the override and resolved model only after Muse's strict answer and footer prove the switch. Uncertain input updates no metadata and is never retried automatically. Muse may also save a catalogued model as the user's saved default. Claude Code and Codex have no proved direct form here, so --live refuses them and names restart. Prints {name, model, previous_model, applies}, plus {effective_model, live, evidence} with --live."
    )]
    SetModel(SetModel),
    /// Interrupt a headless agent's exact running turn; no turn running is a refusal that holds nothing on every adapter, and a harness refusal reaches the caller whole (#3091). Queued inputs stay queued and run next
    #[command(after_help = "Example: agentctl interrupt coordinator")]
    Interrupt(Named),
    /// List the permission prompts a headless agent's wrapper holds for the owner's answer, each with its ID, tool, command summary, and seconds waited and left
    #[command(
        after_help = "Example: agentctl approvals coordinator\n\nA headless Claude Code agent's permission prompts (a hook's or the auto-mode classifier's \"ask\", a path outside\nthe allowed directories) are held by its wrapper, logged as approval.requested, and posted to the chat channel by a\nbridge serving the agent. Prints {name, approvals: [{id, tool, summary, tool_use_id, waiting_s, remaining_s}]}."
    )]
    Approvals(Named),
    /// Approve a headless agent's held permission prompt as the owner at a terminal: the tool call runs unchanged
    #[command(
        after_help = "Examples:\n  agentctl approve coordinator a4182\n  agentctl approve coordinator\n\nWithout ID it answers the only pending prompt (refused when several are pending). The owner can answer the same\nprompt in the chat channel instead, with `approve ID`. Refused unless standard input and output are a terminal and\nAGENTCTL_AGENT is unset, and the wrapper refuses an answer from the agent's own processes. The decision is logged\nas approval.decided with by console:$USER. Prints {name, approval}."
    )]
    Approve(ApprovalAnswer),
    /// Deny a headless agent's held permission prompt as the owner at a terminal: the model reads the denial, with --reason, as the tool's error
    #[command(
        after_help = "Examples:\n  agentctl deny coordinator a4182 --reason 'push to the fork instead'\n  agentctl deny coordinator\n\nWithout ID it answers the only pending prompt (refused when several are pending). In the chat channel the owner\nanswers with `deny ID [reason]`. A prompt nobody answers is denied when its timeout ends (run-headless\n--approval-timeout, or the agent's approval_timeout_s; 0, the default, denies at once). Same terminal and agent checks as approve. Prints {name, approval}."
    )]
    Deny(ApprovalAnswer),
    /// Move a headless agent's session to an interactive Claude Code in a new Herdr tab: wait for the running turn to end (or interrupt it), stop the wrapper, and run `claude --resume SESSION` there
    #[command(
        after_help = "Examples:\n  agentctl takeover coordinator\n  agentctl takeover coordinator --interrupt --workspace wV\n\nThe record is marked taken over before the wrapper is asked to stop, so no supervisor can start\na wrapper until `agentctl handback`; a wrapper started meanwhile exits 0 at once. Deliveries\nare held while the running turn ends, so none starts between that check and the stop. The tab\nruns `agentctl takeover-hold`, which holds the agent's headless lock, refuses to start while any\nprocess runs Claude Code on the session (--resume or --session-id SESSION in its command line),\nruns the interactive Claude Code in its own process group with the terminal, and when it exits\nends whatever is left of that session before it releases the lock. The interactive session gets the record's harness arguments without --permission-prompts, the\nagent's working directory, and the wrapper's CLAUDE_CONFIG_DIR. Inputs sent meanwhile stay\nqueued and run after handback. The event log records lifecycle.takeover and, when the\ninteractive session exits, lifecycle.released."
    )]
    Takeover(TakeoverArgs),
    /// End a takeover: ask the interactive Claude Code to exit, close its tab, and start the headless wrapper again on the same session
    #[command(
        after_help = "Examples:\n  agentctl handback coordinator\n  agentctl handback coordinator --wait 120\n\nEvery process running Claude Code on the session gets SIGTERM, and SIGKILL after half of --wait;\nhandback then waits for the holder to record the end and release the headless lock (it refuses\nwhile a takeover is still stopping the wrapper), closes the takeover tab, clears the record's takeover mark, and starts\nthe wrapper: by restarting its systemd unit when the wrapper ran under one at\ntakeover (a restart, because the stopped wrapper may still be that unit's active main process), otherwise (or when that unit will not restart) through the ordinary relaunch. A recorded slot is re-proved before anything ends. The wrapper resumes the session, so it sees the\ninteractive turns."
    )]
    Handback(HandbackArgs),
    /// Atomically hand the coordinator designation from OLD to NEW: judge whether OLD can stop, verify NEW is alive (reviving it when dead), rewire OLD's reports to NEW and designate NEW, then stop OLD, keeping its slot when it holds one (#747, #3129, #3328)
    #[command(after_help = "Example: agentctl handover coord-old coord-new")]
    Handover(HandoverArgs),
    /// Internal: the pane command of a takeover (holds the headless lock and runs the interactive Claude Code)
    #[command(hide = true)]
    TakeoverHold(TakeoverHold),
    /// Internal: the headless Muse exec transport's relay (one `muse exec` per prompt, behind the wrapper)
    #[command(hide = true, name = "headless-muse-exec-relay")]
    HeadlessMuseExecRelay(MuseExecRelay),
    /// Internal: the coordinator-lean PreToolUse hook a lean launch's settings run before every tool call (#2322); reads the hook input on stdin, prints a deny decision or nothing
    #[command(hide = true, name = "lean-hook")]
    LeanHook(LeanHook),
    /// Internal: the command-guard PreToolUse hook a guarded launch's settings run before Bash and file calls (#2994); reads the hook input on stdin, prints a deny decision or nothing
    #[command(hide = true, name = "command-guard-hook")]
    CommandGuardHook(CommandGuardHook),
    /// Queue /compact for a headless agent; it runs when the current turn ends and the log records compact.started and compact.completed with token counts
    #[command(after_help = "Example: agentctl compact coordinator")]
    Compact(Named),
    /// Ask every drain not to deliver a queued prompt: write its tombstone without waiting for any lock, and report where the prompt is
    #[command(
        after_help = "Examples:\n  agentctl cancel reviewer review-1\n  agentctl cancel reviewer hold-3 --reason superseded\n\nInteractive and headless queues use the same handle, the queue message ID. The tombstone is\nQUEUE/cancel/MESSAGE_ID.json. A drain or wrapper checks it after taking the prompt and before\ndelivering it, so a prompt reported pending is not delivered again. It is moved to cancelled/,\nunless it is a raw slash command typing may already have reached, which files\npossibly_submitted instead. outcome is set_aside (the delivery lock was free, so the prompt was\nmoved to cancelled/ at once), pending (the lock was held, or that raw slash exception applies\neven with the lock free; the next drain or wrapper scheduling scan files it), unknown (no such\nprompt yet; one that arrives later is set aside too), inflight (it has crossed the delivery\nbarrier: an interactive drain may be typing it, and a headless input may already be written to\nthe wrapper's harness, for which there is no recall; the tombstone still sets it aside if it\nreturns to the queue or its stamps prove no input began, and recovery quarantines an ambiguous\nitem as possibly_submitted), too_late (delivered or quarantined), or already_cancelled. A headless\ncancel needs no live wrapper. Once a queue has a tombstone, the other edition refuses to drain it."
    )]
    Cancel(Cancel),
    /// Say where one sent prompt ended: delivered (to which pane), still in transit, filed failed (and whether it reached the pane), or set aside
    #[command(
        after_help = "Examples:\n  agentctl receipt reviewer review-1\n  agentctl receipt reviewer 01796601875304671607-3287431\n\nEvery send prints its message_id and, when it did not end delivered, the receipt command for it\n(#2874 agentctl-send-pending-no-recipient). The receipt reads the agent's queue without changing it\nand prints one JSON document: agent, message_id, sender, recipient_agent, recipient_token (a\nsha256:<12 hex> marker of the recipient generation, never the raw token), state, pane, and resend,\nwhich says what the sender should do. `agentctl status NAME --message ID` prints the same\ndocument with the same exit status. A stopped agent's prompts answer from its archive record.\nstate is one of:\n  delivered  confirmed; pane is the pane it reached, delivery_state processed or queued (taken into\n             the queue of a running turn), proof grading what decided it (harness_transcript, native_goal when Codex already held the exact goal, screen, or lifecycle; #3160, #3180),\n             evidence the words behind that proof, and transcript proved only for the first kind,\n             unproven otherwise, which is never a reason to type the prompt again\n  pending    still queued; deadline is when it ends (its --ttl, else queued_at plus the\n             registry's pending bound pending_expiry_seconds, default 6 h), blocked_reason and\n             blocked_passes name a permanent block's counted passes; the next drain types it,\n             a permanent block files it failed at the pass bound, or the deadline sets it aside\n  held       queued but not typed while an incomplete rename or revive leaves the agent's\n             generation unsure; reason names it, and it is delivered once that completes\n  inflight   a drain is typing it now\n  failed     filed in failed/ and never typed again by a drain; reason says why, and reached_pane\n             (yes, no, or unproven, with reached_pane_evidence and reached_other on a misroute)\n             says whether its text reached the target pane: yes means do not resend, no means\n             resend under the same id, unproven means resend under the same id, which rechecks\n             arrival (transcript and composer) before requeueing; acknowledged is true once\n             `agentctl failed ack` archived it. A send naming an existing --message-id answers\n             that id's state and types nothing new.\n  cancelled  set aside untyped (a tombstone, --ttl expiry, --supersede-key, queue retire, or\n             revive); reason and detail say which\n  unknown    the queue never held this id\nExit 0 delivered, 75 pending, held or inflight, 76 failed, 65 cancelled, 1 unknown. The running\n`agentctl watch-agents` also tells a registered sender once about each of its prompts filed\nfailed, with the same reached_pane answer."
    )]
    Receipt(Receipt),
    /// Inspect blocking questions; reveal collapsed forms without selecting or submitting
    #[command(after_help = "Example: agentctl prompts reviewer")]
    Prompts(Named),
    /// Answer a recognized TUI question, verifying dismissal; never retry uncertain answers
    #[command(
        after_help = "Examples:\n  agentctl answer reviewer --option 2\n  agentctl answer reviewer --text 'Use the existing approach'"
    )]
    Answer(Answer),
    /// Read visible terminal output and save a bounded snapshot
    #[command(
        after_help = "Examples:\n  agentctl read reviewer --lines 100\n  agentctl read sub-cloud-worker --output last\n\nFor an agentcloud agent, --output last prints the last settled run's final reply from\n`agentcloudctl output` (unbounded by --lines); tail and all read the agentterm tab."
    )]
    Read(Read),
    /// Wait until the agent is ready for input; this does not prove goal completion
    #[command(
        after_help = "Example: agentctl wait reviewer --timeout 60\n\nFor an agentcloud agent this is `agentcloudctl wait --until settle`: success means the current or\nlast run completed (or none has run); a failed or interrupted run exits 75 with a redirect."
    )]
    Wait(Wait),
    /// Inspect a goal or set an ongoing objective (native /goal for Codex)
    #[command(
        after_help = "Examples:\n  agentctl goal reviewer\n  agentctl goal reviewer 'Complete the review and report blockers'\n  agentctl goal reviewer --file goal.txt --deadline 120\n\nSetting a goal is bounded like a send: the wait for the agent's lock, the queue and pane locks,\nand readiness all end by --deadline (default: send_deadline_seconds in the registry's\nsettings.json, else 600 s), with exit 75 and the goal's prompt left pending. A stop or archive\nof the agent waits for that lock too, so it proceeds once the goal is typed or gives up.\nSIGTERM, SIGINT and SIGHUP end the command at once, and a Herdr command it was running ends\nwith it."
    )]
    Goal(Goal),
    /// Bind an explicitly known native conversation ID to a verified agent pane
    #[command(after_help = "Example: agentctl bind-session reviewer THREAD_ID")]
    BindSession(BindSession),
    /// Attach a launch profile to an existing agent, pinned to its exact token
    #[command(
        after_help = "Example: agentctl bind-profile reviewer --profile fast --expected-token 123-456"
    )]
    BindProfile(BindProfile),
    /// Redo a slot launch's wrkslots owner bind from outside its box (#786)
    #[command(
        after_help = "Example: agentctl rebind-slot reviewer\n\nEach wrkslots command's non-zero refusal is retried twice (a busy lock 2 seconds apart, any other after 2 then 4 seconds). A bind that lands clears the record's owed bind; one that still refuses records its last reason owed, so status and doctor keep naming it (#1604)."
    )]
    RebindSlot(Named),
    /// Read, set, or clear a native Codex goal through the app-server protocol, without resuming or prompting its thread
    #[command(after_help = crate::codex_goal::command::AFTER_HELP)]
    CodexGoal(crate::codex_goal::command::CodexGoalArgs),
    /// Verify and focus the agent pane for human interaction; does not pause automation
    #[command(after_help = "Example: agentctl pause reviewer && agentctl attach reviewer")]
    Attach(Named),
    /// Show the agentcloud session this process runs in through its viewer in a Herdr tab, and register it so it is listed beside the agents it starts
    #[command(
        after_help = "Examples:\n  agentctl attach-self coordinator\n  agentctl attach-self coordinator --cwd . --workspace-id w2\n\nThe session is $AGENTCLOUD_SESSION_ID; without it attach-self is refused, because a session\nin a local terminal cannot be moved into Herdr. Nothing changes in agentcloud: the tab runs\n`agentterm -s SESSION_ID` with the same endpoint resolution as start. The tab goes to\n--workspace-id, else the configured project workspace, else HERDR_WORKSPACE_ID, else the\nworkspace labelled with the --cwd directory's base name, which is created when absent; agents this session starts later\nwithout an explicit workspace open in the same workspace. stop NAME closes the tab and archives\nthe record but never halts or archives the session, which is the caller itself."
    )]
    AttachSelf(AttachSelf),
    /// Pause automation input without suspending the harness or its running work
    #[command(after_help = "Example: agentctl pause reviewer")]
    Pause(Named),
    /// Reset an idle headless turn-runner worker's conversation context
    #[command(after_help = "Example: agentctl reset worker")]
    Reset(Named),
    /// Recreate a live headless runner's terminal presentation: a turn-runner worker's window, or a running harness-wrapper record's proven-dead console viewer
    #[command(
        after_help = "Examples:\n  agentctl repair worker\n  agentctl repair coordinator\n\nFor a turn-runner record, repair recreates the worker's terminal presentation as before.\nFor a running headless harness-wrapper record it proves the recorded viewer tab and prints\n{name, state, viewer_tab_id, reason}: live (untouched), recreated (the console typed into\nthe recorded tab's own idle pane when that pane is ours and alone, else a fresh console tab\nin the recorded workspace; reason is the dead reason it healed), no-viewer, or unproven\n(untouched, with the proof's reason). No-viewer and unproven exit 1. A paused or\nnon-running headless record and a cloud record refuse by name; cloud agentterm viewers are\nnot recreated here. No harness or cloud session is started or restarted: the console is a\nclient of the running session."
    )]
    Repair(Named),
    /// Move an idle headless turn-runner worker to another terminal backend, preserving its conversation and queue
    #[command(
        after_help = "Examples:\n  agentctl migrate worker --backend tmux\n  agentctl migrate worker --backend herdr --mode interactive\n\nOnly an idle persistent turn-runner session migrates. A busy or queued, paused, or interactive\nTUI worker is refused, and a destination that cannot be confirmed leaves the source runner and\nits window in place. --backend is required and has no default; --mode defaults to retaining\nthe current mode. --mode interactive converts an idle headless Codex worker to its Herdr TUI,\nso it requires --backend herdr, and the worker must have recorded a Codex session."
    )]
    Migrate(Migrate),
    /// Re-enable automation input; queued messages still require drain or send
    #[command(after_help = "Example: agentctl resume reviewer && agentctl drain reviewer")]
    Resume(Named),
    /// Serve MCP stdio access to the same named sessions and operations as this CLI
    #[command(after_help = "Example: agentctl mcp")]
    Mcp,
    /// Initialize, inspect, recover, or run a durable chat bridge
    #[command(
        after_help = "Example: agentctl chat status --bridge-state ~/.local/state/agentctl/chat"
    )]
    Chat(Chat),
    /// Queue notices about workers for a coordinator and deliver them as one prioritized batch
    #[command(
        after_help = "Examples:\n  agentctl inbox quickstart\n  agentctl inbox post --to coord --from reviewer --kind idle --text 'Review done'\n  agentctl inbox deliver --to coord --via print"
    )]
    Inbox(crate::inbox::InboxArgs),
    /// Print a short, runnable introduction to starting and controlling a worker
    Quickstart,
    /// Print the operator reference, including dependencies and delivery guarantees
    Userguide,
}

#[derive(Args)]
struct CapabilitiesArgs {
    /// Print one JSON document carrying "schema": "agentctl-capabilities/v1" (the default is
    /// the same document without that field; a failure then prints an agentctl-error/v1
    /// document on standard output beside the message on standard error)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Requests {
    /// Print the requests as one JSON document instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Named {
    /// Registered agent name (1-32 lowercase letters, digits, and hyphens)
    name: String,
}

#[derive(Args)]
struct StatusArgs {
    /// Registered agent name (1-32 lowercase letters, digits, and hyphens)
    name: String,
    /// Show full launch argument values in the launch spec (default: flag names only, values elided)
    #[arg(long)]
    show_argv: bool,
    /// Print only the definite state of this queued prompt (what `agentctl receipt NAME ID`
    /// prints, with its exit status), for a sender script following one send (#2874)
    #[arg(long, value_name = "MESSAGE_ID")]
    message: Option<String>,
    /// Print one JSON document carrying "schema": "agentctl-status/v1", or
    /// "agentctl-receipt/v1" with --message (the status row's own record schema gives way to
    /// it and nothing else differs, and the exit status doesn't change; a failure then prints
    /// an agentctl-error/v1 document on standard output beside the message on standard
    /// error)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ListArgs {
    /// Show full launch argument values in each row's launch spec (default: flag names only, values elided)
    #[arg(long)]
    show_argv: bool,
    /// Skip the live probe of every agent: print each agent's registry record only, with no Herdr call (record-only rows carry no live status fields)
    #[arg(long)]
    no_probe: bool,
    /// Print one JSON document, {"schema": "agentctl-list/v1", "registry": DIR, "agents":
    /// [...]}, naming the registry that answered (the default is the bare array of rows, and
    /// an incomplete listing still exits 1; a failure then prints an agentctl-error/v1
    /// document on standard output beside the message on standard error)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct IdleArgs {
    /// Registered agent to measure; repeatable (default: every listed agent)
    #[arg(long, value_name = "NAME")]
    agent: Vec<String>,
    /// Earliest turn end to return, Unix seconds, inclusive (default: no lower bound)
    #[arg(long, value_name = "UNIX_SECONDS")]
    since: Option<f64>,
    /// Latest turn end to return, Unix seconds, inclusive (default: no upper bound)
    #[arg(long, value_name = "UNIX_SECONDS")]
    until: Option<f64>,
    /// Most turn ends to return across every agent, newest kept, from 1 to 1000 (default: 200)
    #[arg(long, default_value_t = 200, value_parser = bounded_u32::<1, 1000>, value_name = "COUNT")]
    limit: u32,
}

#[derive(Args)]
struct Coordinator {
    #[command(subcommand)]
    command: CoordinatorCommand,
}

#[derive(Subcommand)]
enum CoordinatorCommand {
    /// Designate a registered agent as this registry's coordinator
    Set(Named),
    /// Print the designation and the state of the agent it names, as JSON; exit 1 when none is designated
    Show,
    /// Remove the designation
    Clear,
    /// Audit or repair reports stranded on an earlier coordinator generation: records whose managed_by names that coordinator and this registry with a token no readable record here answers to. Changes nothing without --apply, and --apply refuses while a record is unreadable (#3129)
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl coordinator repair-reports\n  agentctl --registry ~/project/.agentctl coordinator repair-reports --apply\n  agentctl --registry ~/project/.agentctl coordinator repair-reports --from coord-old --apply\n\nA coordinator replacement rewires the old generation's reports itself now, but one from before that fix left every lane carrying an earlier token: the tree still hangs them under the designated coordinator, watcher notices still fall back to it, and the direct-report cap counts none of them. Without --apply this is a dry-run audit that takes no lock and writes nothing, lock files included; --apply rewires the stranded set to the designated coordinator under the chat-binding, designation, sorted lane lifecycle, and cap locks, in name order with proof assigned, and created_by never changes. The set is narrow on purpose: a stranded report names --from (default: the designated coordinator's own name) and this registry, with a token no readable record here answers to, every readable lifecycle included and the coordinator itself excluded. The name and the registry are the whole proof, not a designation history, so lanes that reported to an earlier ordinary agent of that name are in the audit for the operator to judge. --from OLD is the literal name a different-name handover's edges were written with, never an alias lookup, and OLD need not be registered any more; the warning is about OLD's set, not another one. An unowned lane, another registry's lane, a lane stranded on some other name, and a token some readable record still answers to are never claimed, so a shared registry stays safe to repair; the report still names the live tree children the cap does not count. --apply refuses while any record stands unreadable, naming it and writing nothing, because that record might answer to a token the audit calls stranded, former tokens included; make it readable again and repeat --apply. Where the repair would leave the coordinator in a raw cycle -- its recorded manager is a stranded lane, say -- its own manager edge clears first under the same locks, so the printed split stays runnable. The cap refuses nothing here: a repair that leaves the root over it warns, as an adopt does, and a record that cannot be written is named in failed while the rest still move, so repeating the command finishes what is left. Prints one JSON document (schema agentctl-coordinator-repair-reports/v1: registry, apply, coordinator, from, stranded with token markers and a proof bounded to assigned, harness-ancestry or unknown, would_rewire or rewired, would_clear_coordinator_edge or coordinator_edge_cleared, failed, unreadable, counted and uncounted names, counts before and after, warnings, and repair_command, the exact --apply command for this registry). Exit 0 when the audit or repair was carried out; 1 when no designated coordinator resolves, --from is not an agent name, --apply meets an unreadable record, or a record could not be written; 2 for a usage error; 75 when the registry or a lock cannot be read or taken, or the coordinator or its reports kept changing while they were being locked."
    )]
    RepairReports(RepairReports),
    /// Preview or delete proved entries of this host's coordinator index whose registry no longer exists. Host-wide: --registry is ignored and no Herdr is needed. Changes nothing without --apply
    #[command(
        after_help = "Examples:\n  agentctl coordinator prune-index\n  agentctl coordinator prune-index --apply\n\nThe index is $AGENTCTL_COORDINATOR_INDEX_DIR when set, else $XDG_STATE_HOME/agentctl/coordinators,\nelse ~/.local/state/agentctl/coordinators; an absent index is an empty report and is never created.\n`coordinator set` writes one entry per designated registry (schema agentctl-coordinator-index/v1),\nand an entry is left behind when its registry is deleted. An entry is proved only when it is a\nregular file this user owns, read without following a link, of exactly that schema, naming a\nnonempty absolute registry, under the file name that registry hashes to; it is deleted only when\nthe registry path itself is not found. Everything else is named and kept: registry-exists (a\nregistry directory, a link to one, or one whose designation is gone), unproved-registry (a file, a\nbroken link, a path under a file, or a permission error), unproved-entry (malformed, another\nschema, a wrong hash name, a relative registry, a link, a directory, or another user's file),\nentry-changed when --apply finds a different proved registry, and ignored names not ending in\nexactly .json, atomic-write temporaries included. No entry token is ever printed. --apply\nre-proves each candidate immediately before deleting it, records a failed deletion and runs the\nrest, and counts an entry already vanished as removed. Prints one JSON document (schema\nagentctl-coordinator-index-prune/v1: index, apply, would_remove or removed, kept, failed,\nignored). Exit 0 when the preview or deletion was carried out, kept rows included; 1 when a\ndeletion or the directory sync failed; 2 for a usage error; 75 when the index cannot be listed,\nso nothing is deleted."
    )]
    PruneIndex(PruneIndex),
}

#[derive(Args)]
struct PruneIndex {
    /// Delete the proved entries whose registry no longer exists, re-proving each one first (default: only report what would be removed)
    #[arg(long)]
    apply: bool,
}

#[derive(Args)]
struct RepairReports {
    /// Coordinator name the stranded edges must carry, exactly as they were written (default: the designated coordinator's own name; name the old coordinator for a different-name handover, registered or not)
    #[arg(long, value_name = "OLD")]
    from: Option<String>,
    /// Rewire the stranded reports to the designated coordinator, refusing while any record is unreadable (default: only audit them, taking no lock and writing nothing)
    #[arg(long)]
    apply: bool,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("manager").args(["by", "clear", "pin", "unpin"])))]
struct Manage {
    #[command(flatten)]
    agent: Named,
    /// Make this registered agent the manager (default: the calling agent)
    #[arg(long, value_name = "MANAGER")]
    by: Option<String>,
    /// Remove the manager; the agent then answers to the designated coordinator
    #[arg(long)]
    clear: bool,
    /// Record the agent as pinned, a persistent lane (#917 chat-bang-commands)
    #[arg(long)]
    pin: bool,
    /// Remove the explicit pinned flag; the derived classification applies again
    #[arg(long)]
    unpin: bool,
}

#[derive(Args)]
struct Delegate {
    /// Existing live agent of this registry that takes the reports (required); creating one stays `start`, with --takes-reports while full
    #[arg(long, value_name = "SUB")]
    to: String,
    /// Reports to move, by name or kept alias, at least one; duplicates, the root, the target, mixed effective parents, and cycles refuse the whole command
    #[arg(value_name = "NAME", num_args = 1..)]
    names: Vec<String>,
    /// UTF-8 file holding the sub-coordinator's brief (required, nonempty); its raw content identifies the roster message, so a retry with the same file briefs nobody twice
    #[arg(long, value_name = "PATH")]
    brief_file: PathBuf,
    /// Print the validated move, counts before and after for both managers, and the roster as one JSON document; write and send nothing, lock files included
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct Org {
    #[command(subcommand)]
    command: OrgCommand,
}

#[derive(Subcommand)]
enum OrgCommand {
    /// Insert a new root above the current coordinator, or move one agent and its subtree to a new parent, keeping every implicit and explicit report
    #[command(
        after_help = "Examples:\n  agentctl org move --root liaison --dry-run\n  agentctl org move --root liaison\n  agentctl org move lane-a --under lieutenant --dry-run\n  agentctl org move lane-a --under lieutenant --json\n\nText is the default: a summary, the Before and After trees, every write with its reason, warnings, and the read-back line. --json prints one schema agentctl-org-move/v1 document instead, with dry_run, operation, the names involved, before and after tree documents plus parent maps, writes, warnings, the designation before and after, and read_back. Token markers follow --show-tokens.\n\n--dry-run takes no locks and writes nothing at all, lock files, alias pruning, layout migration, the host index, team declarations, and tabs included. A real run re-plans in full under the locks, writes pins first and the designation last, and reads the complete registry back before it lets the locks go. Ambiguous cases refuse by name and change nothing: an unreadable record, a pending rename or revive journal, an unresolved designation, two records answering to a named token, a name that is both a live alias and a live record, a launch-failed new root, and any report the plan would pin over a manager in another registry. Moving that agent itself is explicit and allowed. Stale, malformed, self, and cycle-cut reports are pinned and named with their reason. An effective match does not end planning: a raw cycle the tree hides, through the coordinator's ignored manager or under a chain the move reshaped or attached, is pinned too (coordinator-edge or raw-cycle), while a disconnected cycle stays untouched, and the read-back compares recorded managers and rejects a cycle through any requested or written chain.\n\nThe direct-report cap follows manage for --under, so a destination the move would increase past direct_report_cap in REGISTRY/settings.json (absent 8, 0 off) refuses. Pins and --root only warn, because the old coordinator's effective team did not grow even though its counted span jumps once implicit reports become explicit. The warnings are the cap's own ones: the warning at 6 and an over-cap span each print the fitted sub-coordinator split (#3129), and a manager with at least three live tree children the cap does not count is named with those lanes and, where some are stranded on the coordinator the move leaves designated, the repair-reports audit and --apply commands. An org root move never rewires the old coordinator's explicit reports to the new root as a coordinator set does; it pins only what would drift. restore.json, chat bridges, and watcher units are not changed; restore problems are warnings. Handover is a different command, because it stops the old coordinator. Exit 0 on success, 1 for a validation refusal, 2 for a usage error, and 75 for a partial write failure or a read-back mismatch, each naming the repeat command."
    )]
    Move(OrgMove),
    /// Grant, revoke, or list the lieutenants the root has named to speak for the team
    #[command(
        after_help = "Examples:\n  agentctl org speaker grant lieutenant\n  agentctl org speaker list\n  agentctl org speaker revoke lieutenant\n\nGrant and revoke need the proved designated coordinator or the owner console, and they print JSON. A grant names the root generation that made it, so a new root, or the speaker becoming coordinator, makes it not current; the list says why. Eligibility is judged at grant time only, and a stale grant becomes current again if the granting root generation returns. The gate is not a security boundary against same-user processes, since designation itself takes no caller proof; it guards against accidents and confused lanes. `agentctl tree` shows a current speaker, and a stale grant as stale. Revocation stops new sends and speaker delivery of new arrivals; it does not recall mail already in an outbox."
    )]
    Speaker(OrgSpeaker),
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("move-form").required(true).args(["root", "name"])))]
struct OrgMove {
    /// Agent to move, by name or kept alias, with its whole subtree; needs --under, and the designated coordinator itself moves only through --root
    #[arg(value_name = "NAME", conflicts_with = "root", requires = "under")]
    name: Option<String>,
    /// Insert this registered agent above the current coordinator, which keeps every report it has and then reports to the new root; naming the current coordinator moves no designation, though it still normalizes a raw cycle through that root
    #[arg(long, value_name = "NAME", conflicts_with = "under")]
    root: Option<String>,
    /// New parent for NAME; a self-move and a descendant at any depth refuse, because either would make a cycle
    #[arg(long, value_name = "PARENT", requires = "name")]
    under: Option<String>,
    /// Print the before and after trees and every write the move would make, taking no locks and writing nothing (default: make the move, then read it back)
    #[arg(long)]
    dry_run: bool,
    /// Print one agentctl-org-move/v1 JSON document instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct OrgSpeaker {
    #[command(subcommand)]
    command: OrgSpeakerCommand,
}

#[derive(Subcommand)]
enum OrgSpeakerCommand {
    /// Name a lieutenant who may speak for the team: the proved designated coordinator or the owner console grants it, and the speaker needs a live effective direct report at grant time
    #[command(
        after_help = "Example: agentctl org speaker grant lieutenant\n\nThe root itself, a launch-failed record, an agent with no live effective direct reports, and an unresolved or unreadable registry refuse by name, exit 1. A grant that is already current stands as it is, grant id included. Prints the speaker row as JSON, with the previous grant where there was one."
    )]
    Grant(Named),
    /// Take a team-speaker grant away, as the proved designated coordinator or the owner console; mail already in an outbox is not recalled
    #[command(
        after_help = "Example: agentctl org speaker revoke lieutenant\n\nRevoking an agent with no grant writes nothing and reports revoked false. The owner may still revoke when no coordinator resolves, because a grant whose root is gone must not be stuck. Prints JSON with the previous row."
    )]
    Revoke(Named),
    /// Print schema agentctl-team-speakers/v1 as JSON: the registry, the coordinator, and every speaker with its grant and whether it is current, with no raw token anywhere
    #[command(
        after_help = "Example: agentctl org speaker list\n\nThis is the resolved view agent-teams shells, in the spirit of `coordinator show`, so it takes no locks and writes nothing. No designation lists every grant as not current rather than erroring. An incomplete registry refuses instead of answering for the records it happened to read."
    )]
    List,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("setting").required(true).args(["standing", "no_standing", "viewer_tab", "no_viewer_tab", "args", "add_arg", "remove_arg", "clear_args"])))]
struct SetArgs {
    #[command(flatten)]
    agent: Named,
    /// Mark the agent standing: watch-agents sends no idle-without-verdict notice about it
    #[arg(long)]
    standing: bool,
    /// Mark the agent not standing, restoring the idle-without-verdict notice (the default for every agent)
    #[arg(long)]
    no_standing: bool,
    /// Name the Herdr tab viewing this agent (a headless agent's tail --follow or console tab, as w1:t2): tab hygiene ranks it with the agent under the owner ordering, so a designated coordinator's viewer stays at the front; no pane id changes
    #[arg(long, value_name = "TAB_ID")]
    viewer_tab: Option<String>,
    /// Clear the agent's named viewer tab, restoring the default unmanaged ranking for it
    #[arg(long)]
    no_viewer_tab: bool,
    /// Replace the agent's launch arguments (everything after the program), given after a `--` separator, e.g. set NAME --args -- --strict-mcp-config --mcp-config /path/empty.json; takes effect at the next launch or restart, never forces one (#2558)
    #[arg(long, value_name = "ARG", num_args = 1.., allow_hyphen_values = true)]
    args: Option<Vec<String>>,
    /// Append one argument to the agent's launch arguments, or one flag with its value as --flag=value (#2558). Only the strict-MCP pin and the harness effort form may change; an effort form becomes the agent's declared reasoning effort, and the result reports previous_effort and declared_effort. The record is stamped: an agentctl build without #2558 refuses commands for that agent and skips it in every registry scan (coordinator and caller lookups, the control tree), so set refuses the designated coordinator unless --allow-coordinator is given; run set only when every agentctl reading this registry has #2558
    #[arg(long, value_name = "ARG", allow_hyphen_values = true)]
    add_arg: Option<String>,
    /// Remove one flag from the agent's launch arguments, with its value when the flag takes one (#2558)
    #[arg(long, value_name = "FLAG", allow_hyphen_values = true)]
    remove_arg: Option<String>,
    /// Clear the recorded launch-argument override, back to the launch profile's arguments (#2558). It also puts back the declared reasoning effort the override's sets replaced, unless set-effort chose a level since; the result reports previous_effort and declared_effort. Without an override it changes nothing
    #[arg(long)]
    clear_args: bool,
    /// With --args, --add-arg or --remove-arg: change the designated coordinator's launch arguments too, which set otherwise refuses because an agentctl build without #2558 stops finding a changed coordinator (#2558). A headless coordinator is never refused: its record carries no stamp
    #[arg(long)]
    allow_coordinator: bool,
}

#[derive(Args)]
struct PurposeArgs {
    #[command(flatten)]
    agent: Named,
    /// New one-line purpose (at most 200 characters); omit to only read
    #[arg(value_name = "TEXT", conflicts_with = "clear")]
    text: Option<String>,
    /// Clear the recorded purpose; the agent then carries none
    #[arg(long)]
    clear: bool,
}

#[derive(Args)]
struct Tree {
    /// Print the tree as JSON instead of indented text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("selection").required(true).args(["option", "text"])))]
struct Answer {
    #[command(flatten)]
    agent: Named,
    /// One-based option number printed by prompts
    #[arg(long, value_name = "N")]
    option: Option<usize>,
    /// Literal single-line answer for a supported empty or identical-draft free-text form
    #[arg(long, value_name = "TEXT")]
    text: Option<String>,
    /// Confirm answering a dangerous-operation permission prompt (the refusal and the answer both name the matched warning line; hook confirmations stay refused) (#2046)
    #[arg(long)]
    confirm_dangerous: bool,
}

#[derive(Args)]
struct Restore {
    /// Mark the report as the boot hook's run (agent-restore.service passes it)
    #[arg(long)]
    boot: bool,
    /// Run even when this boot's report already says the restore completed
    #[arg(long)]
    force: bool,
    /// Report what would be done without reviving, promoting, registering, starting units, notifying, or writing a report; never waits for the restore lock or for Herdr, refusing by name when a restore is running and sampling Herdr once in the readiness gate, reporting it as it is now without starting its unit (a down Herdr is not probed again for headless viewers, which read unproven; planning against a live Herdr queries it more)
    #[arg(long)]
    dry_run: bool,
    /// Startup-readiness deadline for each revived harness in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
    /// Write the desired-state agents list in restore.json from the live non-coordinator records: previews the change and writes nothing unless --apply is also given. Example: agentctl restore --write-agents --apply
    #[arg(long, conflicts_with_all = ["boot", "force", "dry_run", "migrate_reports", "migrate_watch_settings"])]
    write_agents: bool,
    /// Move restore reports from the old registry locations (REGISTRY/restore-reports, REGISTRY/agents/restore-reports) into REGISTRY/restore/reports: previews the move and changes nothing unless --apply is also given. Run it only after every agentctl that touches this registry is at the #1359 build (b73d2163) or later: an older build's layout migration moves the new restore/ directory into agents/. Example: agentctl restore --migrate-reports --apply
    #[arg(long, conflicts_with_all = ["boot", "force", "dry_run", "write_agents", "migrate_watch_settings"])]
    migrate_reports: bool,
    /// Move the watch settings (duties, herdr_unit, timers, bare_shell_grace_seconds, close_bare_shells, daily_turnover_source_max_age_seconds) still in REGISTRY/restore.json into REGISTRY/watch.json (schema agentctl-watch/v1): previews the move and changes nothing unless --apply is also given, and restores nothing either way. Both files and the pair the move would leave are judged first, so a key in both files with differing values, or a corrupt or unusable file, refuses and writes nothing; an identical copy is dropped. An apply backs the originals up under REGISTRY/backups/watch-settings-<unix seconds>/, writes watch.json atomically before trimming restore.json, keeps every other key's value in both files, and a rerun changes nothing. Run it only after every agentctl that restores this registry is at 0.8.0 or later: an older restore ignores watch.json, so it would start no herdr_unit and follow the default duties. Prints {registry, apply, source, destination, backup, moved | would_move, duplicates_removed | would_remove_duplicates}; exit 0, or 75 when it refuses. Example: agentctl restore --migrate-watch-settings --apply
    #[arg(long, conflicts_with_all = ["boot", "force", "dry_run", "write_agents", "migrate_reports"])]
    migrate_watch_settings: bool,
    /// Actually write (with --write-agents), move the reports (with --migrate-reports), or move the watch settings (with --migrate-watch-settings); without it the change is only previewed
    #[arg(long)]
    apply: bool,
}

#[derive(Args)]
struct RestoreTeams {
    /// Teams file (JSON schema agentctl-restore-teams/v1: {"registries": [DIR or {"registry": DIR, "herdr_bin": PATH}, ...]}, absolute paths) naming the registries to restore, in order. At least one of --config and --registry is required
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// A registry to restore; repeat for several, in the order given. With --config, each value only limits the config's list, so one value confines the run to that registry alone. Relative paths resolve against the current directory
    #[arg(long = "registry", value_name = "DIR")]
    registry: Vec<PathBuf>,
    /// Mark each per-registry report as the boot hook's run (agent-restore-teams.service passes it)
    #[arg(long)]
    boot: bool,
    /// Run each registry even when this boot's report already says its restore completed
    #[arg(long)]
    force: bool,
    /// Report what each registry would do without reviving, promoting, registering, starting units, notifying, or writing reports, and without waiting for certificates, restore locks, or Herdr: a registry whose restore is running is refused by name as its error row and the next registry still runs, and Herdr is sampled once per registry in the readiness gate, reported as it is now without starting its unit (a down Herdr is not probed again for headless viewers, which read unproven; planning against a live Herdr queries it more)
    #[arg(long)]
    dry_run: bool,
    /// Startup-readiness deadline for each revived harness in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
    /// Seconds to wait for each registry's configured user certificate file before that registry is left unlaunched and counted as retry-later (75), from 0 (check once) to 3600 (default: 600)
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    cert_wait_seconds: u64,
}

#[derive(Args)]
struct Team {
    #[command(subcommand)]
    command: TeamCommand,
}

#[derive(Subcommand)]
enum TeamCommand {
    /// Check whether this registry's team really came back: every desired agent live with its declared profile and no drift, every unit active and every bridge healthy with its target present, no queued prompt archived undelivered, the watcher fresh this boot, every pane at an input prompt, and the coordinator's outage notice delivered. Read-only apart from dismissing an allowlisted dialog. Prints schema agentctl-team-verify/v1; exit 0 only when no check failed
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team verify\n  agentctl --registry ~/project/.agentctl team verify --check-only\n\nChecks, each reported by name with subject, evidence, and fix: desired-live (the restore desired set: coordinator plus the pinned agents list when restore.json has one, else every record running at shutdown; exclude always wins), units-bridges (systemctl --user is-active per restore.json early or late unit, once each, plus chat health per REGISTRY/bridges state directory and per bridge discovery proves for the registry (index-only included, so a missing bridges/ skips nothing), target agent included, with any deregistration journal an unchecked failure; a unit held by a turnover pin — REGISTRY/turnover.pin, REGISTRY/turnover-pins/<unit>.pin, or the services global.pin — reports held with its reason, never unhealthy), queued-not-archived (status queued_archived_undelivered plus this boot's restore-report queued counts; anything archived undelivered fails), watcher-dead-agents (watch health.json fresh, this boot, and ok), tab-hygiene (the agentctl tabs check verdict delegated whole: pass when tab gardening is on and every tab invariant holds, held with the pin reason under an opt-out pin, fail when a runner is dead, a tab invariant is broken, or cleanliness cannot be proven; run agentctl tabs enable to turn gardening on), pane-at-prompt (an allowlisted dialog is dismissed and re-read, anything else blocking fails; --check-only reports instead; agentcloud and headless agents are skipped by record backend, viewer pane or not), coordinator-ack (this epoch's restore notice processed in the coordinator's queue). A check that cannot apply is skipped and says why; missing evidence fails. An active driver alarm is reported under alarm."
    )]
    Verify(TeamVerify),
    /// Print this registry's recovery facts as schema agentctl-team-manifest/v1: the desired set with an allowlist projection per agent (never record tokens or launch arguments), record_gaps naming every record missing profile, bypass flag, declared effort or recorded session (report-only — recovery never rewrites records), a queued census, unit booleans, lost work, fact-gathering errors, and a bounded projection of the team verify report. Never dismisses dialogs or rewrites records/driver state; status probing may tighten queue subdirectory permissions and profile reading may run git. Exit 0 when the manifest was built (its ok field mirrors team verify), 1 when it could not be built
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team manifest\n  agentctl --registry ~/project/.agentctl team manifest --state-dir ~/.local/state/agentctl\n\nThe manifest is the facts contract the recovery shepherd and team act share (#1559 restore-recovery-agent-plan): desired_state_source (pinned-list when restore.json has an agents list, else registry-derived), agents[] (harness, profile, declared/effective model and effort, lifecycle, liveness, pane, slot, native_session_present, queued pending/inflight/archived_undelivered, and for a session-less interactive record session_candidates/session_candidate_count: the newest 16 report-only store matches with id, cwd, bounded first_prompt, last_activity), record_gaps[] per deficient record (a session gap also carries candidate_count/candidate_ids), units[] active/held booleans, lost[] for in-session work no restore can bring back, errors[] with one line per failed fact, and verify (a bounded projection of agentctl-team-verify/v1: closed fields and evidence classes, fix lines bounded free text, alarm present/absent only; checks run with check-only semantics)."
    )]
    Manifest(TeamManifest),
    /// Queue one allowlisted recovery action for the team driver to execute: facts, revive, start-unit, reset-unit, drain, kill-pid, declare-done, escalate. The driver is the sole effect owner: it validates against a fresh manifest, persists the receipt, and re-verifies. Prints schema agentctl-team-act/v1; exit 0 done and verified (or delivered/dry-run), 75 queued/running or done with recovery still pending, 1 refused/failed/unknown. Refuses outside the host PID namespace
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team act --incident 0123abcd4567 --request-id shepherd-1 facts\n  agentctl --registry ~/project/.agentctl team act --incident 0123abcd4567 --request-id r2 revive lane\n  agentctl --registry ~/project/.agentctl team act --incident 0123abcd4567 --request-id k1 kill-pid 4242 --expect-cmdline 'sleep 99' --expect-start 12345 --boot-id BOOT\n\nA request is a durable create-only file under the driver's actions/ directory, bound to the incident and driver epoch at enqueue and to the SHA-256 of its canonical fields (typed action, --dry-run, requester). Repeating the same --request-id with identical fields returns the recorded receipt without re-running; the same id with different fields is refused. The requester is proved from process ancestry when an agent (never from an environment claim), else named human/unknown. The command kicks the driver, then polls the persisted receipt for --wait-seconds (default 600; 0 only enqueues and kicks). A session gap's candidates are report-only: revive runs only with a recorded native session, and no action binds a session or rewrites a record. Human operators may drive the same protocol by hand."
    )]
    Act(TeamAct),
    /// Run this registry's deterministic restore driver until its next exit point: DETECT, restore when something is missing, VERIFY with the same checks as team verify, then HANDOFF or ESCALATE with armed deadlines. One driver per team under its state flock; a second invocation only reports state. Prints the persisted agentctl-team-driver/v1 record; exit 0 verified healthy or escalation delivered, 75 recovery pending, 1 refused. Refuses outside the host PID namespace
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team restore-driver\n  agentctl --registry ~/project/.agentctl team restore-driver --handoff-timeout-seconds 900\n\nState lives at <state root>/team-drivers/<key>/state.json (key: first 16 hex of the canonical registry path hash) beside driver.lock and alarm.json. The driver persists before every effect, so a crash repeats at most one idempotent effect. It exits only healthy, with a delivered escalation, or with a wake armed for its deadline (waiting in-process when no timer can be armed). Escalation routes come from --escalation-config or ~/.config/agent-utils/escalation.toml: ordered plain commands read the incident on stdin, with {host}, {team} and {incident} substituted in argv; the first exit 0 delivers."
    )]
    RestoreDriver(TeamRestoreDriver),
    /// Start or report this registry's team driver: through its agentctl-team@<key>.service when a user manager answers and starts it, in the foreground otherwise. Idempotent — safe for anyone to fire after an outage. Prints schema agentctl-team-kick/v1; exit 0 healthy or escalation delivered, 75 recovery pending, 1 refused. Refuses outside the host PID namespace
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team kick\n  agentctl team kick --all --config ~/.config/agentctl/teams.json\n\nWith --all, --config names a teams file (schema agentctl-restore-teams/v1) and every registry it lists is kicked in order; the report wraps one kick object per registry under kicks and the exit is 1 when any registry refused, else 75 when any is pending, else 0. A kick to a running driver changes nothing and reports its state."
    )]
    Kick(TeamKick),
    /// Shepherd this registry's team back after a boot: judge team manifest facts with stateless run-agent-prompt one-shots (muse, then claude, then codex) and effect only through team act, one incident per restore epoch, until a deterministic YES (lead running, bridge healthy, handoff acked) or bounded give-up escalates and stamps. A live lead means judge-only. Prints schema agentctl-team-shepherd/v1; exit 0 every judged team YES, 75 gave up, 1 refused
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl team shepherd\n  agentctl --registry ~/project/.agentctl team shepherd --config ~/.config/agentctl/teams.json --max-rounds 5\n\nOne incident per restore epoch (kernel boot plus user-manager identity): a rerun in the same epoch reports the existing stamp and repeats no effect. Inside the incident the loop gathers team manifest facts each round, spawns and owns the restore child for its own team only while its lead is down, watches it (no acts, no give-up, no stamp until it exits), and accepts at most one own-team team act proposal per round from the one-shot's final JSON line; acts only enqueue, never kick a driver. Teams named by --config are judged read-only, as is its own team while its lead is live (team-restore step 0). Bounds: --max-rounds/--max-minutes per incident, --call-timeout-seconds per one-shot chain, early give-up after --no-progress-rounds identical manifests. The per-incident stamp and state live under <state root>/shepherd/<team-key>/<boot-id>-<epoch-tag>/ (stamp.json schema agentctl-team-shepherd-stamp/v1). The claim, state and stamp are proved bounded private files matching this boot and incident (#3043): a damaged or foreign one refuses by path, left alone, instead of repeating or inventing recovery, and a live claim from before the epoch key still blocks. Install the boot unit with install-units --shepherd; installing never enables it."
    )]
    Shepherd(TeamShepherd),
}

#[derive(Args)]
struct TeamVerify {
    /// Report an allowlisted dialog without dismissing it. Example: agentctl team verify --check-only
    #[arg(long)]
    check_only: bool,
    /// Agentctl state root holding watch/health.json and team-drivers/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Seconds an unprocessed outage notice may wait before coordinator-ack calls it overdue in its evidence, from 0 to 86400 (default: 1800); only a processed notice passes either way
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    ack_timeout_seconds: u64,
}

#[derive(Args)]
struct TeamManifest {
    /// Agentctl state root holding watch/health.json and team-drivers/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Seconds an unprocessed outage notice may wait before the embedded verify calls it overdue in its evidence, from 0 to 86400 (default: 1800); only a processed notice passes either way
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    ack_timeout_seconds: u64,
}

#[derive(Args)]
struct TeamAct {
    #[command(flatten)]
    driver: TeamDriverFlags,
    /// Incident this request is bound to, from the manifest or kick report (12 hex)
    #[arg(long, value_name = "ID")]
    incident: String,
    /// Idempotence key for this action in this incident: same id + same fields replays the receipt, different fields are refused
    #[arg(long, value_name = "ID")]
    request_id: String,
    /// Validate and record only; run no effect
    #[arg(long)]
    dry_run: bool,
    /// Seconds to poll for the terminal receipt after kicking, from 0 to 3600 (default: 600; 0 enqueues and kicks only)
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    wait_seconds: u64,
    /// Enqueue only: record the request and return queued (75) without kicking or running the driver. The recovery shepherd uses this so its acts can never start a driver or a unit; the driver runs from its own paths
    #[arg(long)]
    enqueue_only: bool,
    #[command(subcommand)]
    action: TeamActAction,
}

#[derive(Subcommand)]
enum TeamActAction {
    /// Rebuild the recovery manifest and record it; no effect
    Facts,
    /// Revive one desired agent with a recorded native session
    Revive {
        /// Registered agent to revive
        agent: String,
    },
    /// Start one configured unit
    StartUnit {
        /// Configured unit name from restore.json early_units or units
        unit: String,
    },
    /// Reset-failed, then start, one configured unit
    ResetUnit {
        /// Configured unit name from restore.json early_units or units
        unit: String,
    },
    /// Drain one agent's queued prompts (bounded: 30s ready, 60s deadline)
    Drain {
        /// Registered agent whose queue drains
        agent: String,
    },
    /// Guarded kill of one exact process through the kill-pid guard; every expectation is required
    KillPid {
        /// Process identifier to signal
        pid: u32,
        /// Substring the verified command line must contain
        #[arg(long = "expect-cmdline", value_name = "TEXT")]
        expect_cmdline: String,
        /// /proc start time (field 22), exactly as read
        #[arg(long = "expect-start", value_name = "TICKS")]
        expect_start: String,
        /// Kernel boot id the expectations were read in
        #[arg(long = "boot-id", value_name = "ID")]
        boot_id: String,
        /// Signal name from TERM, KILL, INT, HUP, QUIT, USR1, USR2, CONT (default: TERM)
        #[arg(long, value_name = "NAME")]
        signal: Option<String>,
    },
    /// Run the full verify and declare recovery done only on explicit YES
    DeclareDone,
    /// Escalate text (at most 1000 chars) through the configured routes
    Escalate {
        /// Text a route delivers to a human
        text: String,
    },
}

#[derive(Args)]
struct TeamDriverFlags {
    /// Agentctl state root holding team-drivers/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Startup-readiness deadline for each revived harness in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
    /// Seconds HANDOFF gets before ESCALATE, positive and bounded (default: 1800)
    #[arg(long, default_value_t = 1800, value_parser = handoff_seconds, value_name = "SECONDS")]
    handoff_timeout_seconds: u64,
    /// Seconds a sole unprocessed coordinator notice may stay pending in VERIFY before it counts as failed, bounded (default: 1800)
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    ack_timeout_seconds: u64,
    /// Escalation route file (default: escalation.toml in the synced configuration directory under $XDG_CONFIG_HOME, else under ~/.config; an absent file means no routes)
    #[arg(long, value_name = "PATH")]
    escalation_config: Option<PathBuf>,
}

#[derive(Args)]
struct TeamRestoreDriver {
    #[command(flatten)]
    driver: TeamDriverFlags,
}

#[derive(Args)]
struct TeamKick {
    #[command(flatten)]
    driver: TeamDriverFlags,
    /// Kick every registry the teams file at --config names, in order
    #[arg(long)]
    all: bool,
    /// Teams file for --all (JSON schema agentctl-restore-teams/v1, absolute registry paths)
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

#[derive(Args)]
struct TeamShepherd {
    /// Teams file (JSON schema agentctl-restore-teams/v1) whose registries are judged read-only; only this command's --registry team is ever acted on
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Agentctl state root holding shepherd/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Maximum judgement rounds in one incident, from 1 to 100 (default: 20)
    #[arg(long, default_value_t = 20, value_parser = bounded_u32::<1, 100>, value_name = "ROUNDS")]
    max_rounds: u32,
    /// Maximum wall minutes in one incident, from 1 to 1440 (default: 120)
    #[arg(long, default_value_t = 120, value_parser = bounded_u64::<1, 1440>, value_name = "MINUTES")]
    max_minutes: u64,
    /// Hard seconds budget for one run-agent-prompt chain, from 1 to 3600 (default: 300)
    #[arg(long, default_value_t = 300, value_parser = bounded_u64::<1, 3600>, value_name = "SECONDS")]
    call_timeout_seconds: u64,
    /// Seconds between rounds, from 0 to 3600 (default: 30)
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    round_delay_seconds: u64,
    /// Consecutive identical-manifest rounds that escalate early, from 1 to 100 (default: 2)
    #[arg(long, default_value_t = 2, value_parser = bounded_u32::<1, 100>, value_name = "ROUNDS")]
    no_progress_rounds: u32,
    /// The run-agent-prompt executable (default: run-agent-prompt on PATH)
    #[arg(long, value_name = "PATH")]
    run_agent_prompt: Option<PathBuf>,
    /// Ordered recovery profiles TOML (default: REGISTRY/recovery-profiles.toml when present); judgement runs only on a current all-pass recovery smoke record for the file
    #[arg(long, value_name = "PATH")]
    profile_file: Option<PathBuf>,
    /// Escalation route file for pages (default: the synced escalation.toml; refused as a default under a test harness)
    #[arg(long, value_name = "PATH")]
    escalation_config: Option<PathBuf>,
    /// Minutes a restore may run before the wedged escalation is enqueued (default: 60)
    #[arg(long, default_value_t = 60, value_parser = bounded_u64::<1, 1440>, value_name = "MINUTES")]
    restore_bound_minutes: u64,
    /// Seconds a team act execution may wait for its receipt, from 0 to 3600 (default: 60)
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    act_wait_seconds: u64,
}

#[derive(Args)]
struct Recovery {
    #[command(subcommand)]
    command: RecoveryCommand,
}

#[derive(Subcommand)]
enum RecoveryCommand {
    /// Validate the ordered profile file, optionally render the start-recovery unit (never enable it), then smoke-test every profile and record the result
    Install(RecoveryInstall),
    /// Run one real tiny structured round trip per enabled profile plus one whole-chain run, and record install-smoke.json
    Smoke(RecoverySmoke),
    /// Print the proved incident claim, state, terminal stamp and alarm; a damaged one errors by path, and nothing changes
    Status(RecoveryStatus),
}

#[derive(Args)]
struct RecoveryInstall {
    /// Ordered profiles TOML to copy into REGISTRY/recovery-profiles.toml (default: the file already there)
    #[arg(long, value_name = "PATH")]
    profiles: Option<PathBuf>,
    /// Also render agentctl-shepherd.service into --unit-dest (writes only; never enables)
    #[arg(long)]
    write_unit: bool,
    /// Directory --write-unit renders into (default: $XDG_CONFIG_HOME/systemd/user, else ~/.config/systemd/user)
    #[arg(long, value_name = "DIR")]
    unit_dest: Option<PathBuf>,
    /// The run-agent-prompt executable (default: run-agent-prompt on PATH)
    #[arg(long, value_name = "PATH")]
    run_agent_prompt: Option<PathBuf>,
    /// Agentctl state root holding recovery/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct RecoverySmoke {
    /// Smoke only this profile name (default: every enabled profile, plus the chain)
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
    /// Profiles TOML (default: REGISTRY/recovery-profiles.toml)
    #[arg(long, value_name = "PATH")]
    profiles: Option<PathBuf>,
    /// The run-agent-prompt executable (default: run-agent-prompt on PATH)
    #[arg(long, value_name = "PATH")]
    run_agent_prompt: Option<PathBuf>,
    /// Agentctl state root holding recovery/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct RecoveryStatus {
    /// Agentctl state root holding recovery/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct StartRecovery {
    /// Stay in the foreground with the supervisor (containers, manual runs, process supervisors)
    #[arg(long)]
    foreground: bool,
    /// Maximum judgement rounds for the supervisor, from 1 to 100 (default: 20)
    #[arg(long, default_value_t = 20, value_parser = bounded_u32::<1, 100>, value_name = "ROUNDS")]
    max_rounds: u32,
    /// Seconds between supervisor rounds, from 0 to 3600 (default: 30)
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    round_delay_seconds: u64,
    /// Consecutive identical-manifest rounds before early give-up, from 1 to 100 (default: 2)
    #[arg(long, default_value_t = 2, value_parser = bounded_u32::<1, 100>, value_name = "ROUNDS")]
    no_progress_rounds: u32,
    /// Seconds before a same-boot claim with no heartbeat counts as stale, from 10 to 86400 (default: 180)
    #[arg(long, default_value_t = 180.0, value_parser = stale_seconds, value_name = "SECONDS")]
    stale_seconds: f64,
    /// The run-agent-prompt executable the supervisor uses (default: run-agent-prompt on PATH)
    #[arg(long, value_name = "PATH")]
    run_agent_prompt: Option<PathBuf>,
    /// Escalation route file for pages (default: the synced escalation.toml; refused as a default under a test harness); forwarded to the supervisor
    #[arg(long, value_name = "PATH")]
    escalation_config: Option<PathBuf>,
    /// Agentctl state root holding recovery/ (default: $XDG_STATE_HOME/agentctl, else ~/.local/state/agentctl)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct Services {
    /// Directory holding snapshots (ROOT/snapshots/COMMIT12/) and refresh records
    /// (ROOT/refreshes/STAMP-COMMIT12/) (default: $XDG_STATE_HOME/agentctl/services, else
    /// ~/.local/state/agentctl/services)
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,
    /// systemctl executable, name on PATH or an explicit path; always run with --user
    #[arg(long, global = true, default_value = "systemctl", value_name = "PATH")]
    systemctl: PathBuf,
    /// systemd-run executable, name on PATH or an explicit path; always run with --user
    #[arg(
        long,
        global = true,
        default_value = "systemd-run",
        value_name = "PATH"
    )]
    systemd_run: PathBuf,
    #[command(subcommand)]
    command: ServicesCommand,
}

#[derive(Subcommand)]
enum ServicesCommand {
    /// Show each service of this registry: unit, binary and the commit it reports, the process
    /// running now, plugin home, outbound helper, state directories, log, and whether it runs the
    /// newest snapshot. Reads systemd and files; changes nothing
    #[command(
        after_help = "Example: agentctl --registry ~/project/.agentctl services list\n\nThe commit is what the binary prints on --version (a build that names no commit shows none).\nThe running process is checked against the unit's binary, so a service still running a binary\nreplaced on disk, or one whose unit changed without a restart, is called out. A service is on the\nnewest snapshot when it runs that snapshot's bin/agentctl and, for a bridge, its AGENTCTL_HOME is\nthe snapshot's plugin home. --json prints schema agentctl-services-list/v1. Exit status 0."
    )]
    List(ServicesList),
    /// Build a snapshot: a normal `cargo build --release --locked` of agentctl and the Slack
    /// plugin package from a clean `git archive` of one commit, installed into ROOT/snapshots/COMMIT12/
    /// with the Slack plugin home and its manifest. Prints the snapshot as JSON
    #[command(
        after_help = "Examples:\n  agentctl services build --from ~/project/agent-utils\n  agentctl services build --from ~/project/agent-utils --revision origin/main\n\nOnly the committed tree is built: uncommitted edits and untracked files never reach a snapshot.\nThe build runs in a fresh directory under --work-dir with AGENTCTL_SOURCE_COMMIT set, so the\nbinary reports its commit on --version, and no earlier target directory is reused. The snapshot is\nstaged under a dot name, checked (its agentctl must report the commit; plugin discovery must\naccept its plugin home), described in snapshot.json with every file's SHA-256, and renamed into\nplace. A complete snapshot of the same commit is reused (built: false). Snapshots are never\nchanged after they are written. Cargo's progress goes to standard error. Exit status 0 when the\nsnapshot exists; 75 when the build or a check failed (nothing is left in place)."
    )]
    Build(ServicesBuild),
    /// Move each service onto a snapshot, one at a time: back up its unit, write rollback commands,
    /// restart it on the snapshot's binary with every argument and environment variable kept,
    /// check its health, and roll it back automatically when the check fails. Prints old -> new
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl services refresh --dry-run\n  agentctl --registry ~/project/.agentctl services refresh\n  agentctl --registry ~/project/.agentctl services refresh --only chat-bridge --snapshot 1a2b3c4d\n\nOnly the agentctl binary changes, and for a bridge AGENTCTL_HOME, pointed at the snapshot's plugin\nhome so its Slack plugin matches. The outbound helper is part of the bridge's configuration\n(bridge.json) and a plain refresh leaves it alone; `services list` says when it differs from the snapshot's,\nand services team-pin moves a helper the snapshots own.\n\nA transient unit (made by systemd-run) is stopped and made again by systemd-run from its own\ndefinition, line for line. First, the same properties start a check unit whose shell only sleeps,\ngiven the planned command as arguments; it must read back as planned, so neither the change nor\nthe rollback can trip on a property systemd-run cannot express. A transient unit with drop-ins is\nrefused. A unit file runs through its services link ROOT/links/UNIT (a symbolic link to the\nsnapshot): the drop-in DROP_IN_DIR/UNIT.d/zz-agentctl-services.conf names the link, never a commit,\nso a move repoints the link and restarts the unit. It reloads (systemctl --user daemon-reload)\nonly when the drop-in must change (the first move to this link form, or a changed command) or\nsystemd reports NeedDaemonReload=yes for the unit: systemd applies a changed drop-in to a loaded\nunit only after a reload. Without --allow-reload (the default) nothing reloads, not even a rollback:\nsuch a unit is skipped unchanged and named (reason needs-daemon-reload: ...), and transient units\nmove as always. The report shows\nper unit form (transient, link, drop-in) and reload (none, daemon-reload). Before an unavoidable\nreload, `services transients --save` and, after it, `--check` show whether a live transient unit\nwas lost.\n\nEach service must pass the same health check before it is touched, or it is left alone. After the\nchange, for 30 seconds or more within --health-timeout counted from the new process's start\n(stopping the old process can take its full stop timeout; that time is added to the window and\nsaid in the report; a watcher or watch daemon gets at least its pass budget (or its interval)\nplus 90 s), the unit must stay active with the same main process running the new binary, then a\nbridge's `chat health` (run with the new binary) must not say DOWN, must see that process, which must\nrun with the snapshot's AGENTCTL_HOME, and its event stream must have delivered something since\nthe restart; a watcher or watch daemon must complete a pass\n(agent-watch.json or health.json checked_at after the restart) or show a daemon\nstarted after the restart with its heartbeat advancing at least twice\n(pass-progress.json in its state directory, written at daemon start;\nphase starting until its first pass begins, then pass); the report's\nhealth detail names the proof applied (health proof completed-pass,\npass-progress or daemon-start-progress); a headless wrapper must answer status on its\ncontrol socket from that process. A headless agent in a turn is waited for (--headless-wait), then\nskipped. Watchers go first, bridges next, headless wrappers last; the first failure stops the run.\n\nBefore changing a unit, ROOT/refreshes/STAMP-COMMIT12/ gets UNIT.before (its `systemctl cat`) and\nthe unit's commands in ROLLBACK.sh; report.json follows. Units that are not active are skipped.\nAn interrupt, hangup or termination signal does not stop a service halfway: the one in hand is\nfinished or rolled back, and the rest are not attempted. A SIGKILL can still leave a service\nstopped: run refresh in a terminal or a pane, not under a tool's timeout.\nA registry carrying REGISTRY/team-pin.json is refused by name (#3109): services team-pin --apply deploys it, and refresh is not a way around its pin. A unit whose definition already names the snapshot while its process still runs an old or deleted binary, as a crash between a link swap and its restart leaves it, restarts through these same gates instead of reading current, and a restore-teams unit that lists a pinned team, or whose teams cannot be proved, is refused. Exit status: 0 every selected service runs the snapshot and passed; 1 a service was refused or\nfailed and was rolled back (later services untouched); 4 a rollback failed too: run ROLLBACK.sh."
    )]
    Refresh(ServicesRefresh),
    /// Delete snapshots nothing needs: keep every snapshot a live unit runs, a refresh rollback record names, a turnover pin protects, and the newest few; list the rest. Changes nothing without --apply
    #[command(
        after_help = "Examples:\n  agentctl services prune\n  agentctl services prune --keep 5\n  agentctl services prune --apply\n\nDiscovery is host-wide, like turnover: a snapshot is kept when a live (active) unit runs it, when a rollback record under ROOT/refreshes/ names it (its run directory, report.json, a UNIT.before, or ROLLBACK.sh), when a turnover pin (REGISTRY/turnover.pin, REGISTRY/turnover-pins/<unit>.pin, or ROOT/global.pin for the global binary) protects the unit that runs it, when a services link or a team's current or previous link points at it (#3109), when a bridge's bridge.json names its outbound helper (a bridge.json prune cannot read blocks the run), when the unit's registry, or a team its restore-teams unit lists, carries a team-pin marker, or when it is among the newest --keep snapshots (by commit time). Everything else is deleted. The default is a dry run: it lists each snapshot it would delete and why each kept snapshot is kept, and changes nothing; --apply deletes. A unit that runs agentctl but cannot be read blocks the run, and so does team state that cannot be proved (a malformed marker in any registry in play, a dangling or non-snapshot team link, a restore-teams unit whose teams file cannot be read): nothing is deleted and the exit status is 1. --json prints schema agentctl-services-prune/v1. Exit status: 0 the plan is safe (and, with --apply, was carried out); 1 blocked or a deletion failed."
    )]
    Prune(ServicesPrune),
    /// Turn every daemon on this host over to main, only where its code changed: build one snapshot, refresh each changed unpinned unit of every registry (bridges last, the global binary last of all), or only report who is behind
    #[command(
        after_help = "Examples:\n  agentctl services turnover --report\n  agentctl services turnover --from ~/project/agent-utils --dry-run\n  agentctl services turnover --from ~/project/agent-utils --notify 'agentctl send coordinator'\n\nDiscovery is host-wide: every user unit running an agentctl binary, whatever registry it names (chat run, watch-agents, watch, restore, restore-teams, run-headless), plus other agent-utils daemons by binary name (reported; no snapshot carries them). Scope is opt-out: a pin at REGISTRY/turnover.pin or REGISTRY/turnover-pins/<unit>.pin (contents are the reason; an empty pin is refused) skips that registry or unit, a registry carrying REGISTRY/team-pin.json deploys from its committed submodule pin instead (#3109; services team-pin), a restore-teams unit is held by a marker or pin in any team its teams file lists and is unknown when that file cannot be proved, and ROOT/global.pin pins the global binary. A service refreshes only when paths affecting it changed between its running commit (the process an active daemon runs, not only its definition; an inactive oneshot's binary --version) and the candidate (--from at --revision); unchanged services are not restarted. Per registry, restore, watchers and headless wrappers go first and bridges last; the global binary (--global-binary, default ~/.local/bin/agentctl) moves last of all, with a backup under ROOT/global-backups/. --notify COMMAND (or a registry's turnover-notify file, which wins) runs before a registry's first refresh and after each of its units with TURNOVER_PHASE, TURNOVER_REGISTRY, TURNOVER_UNIT, TURNOVER_OLD_SHA, TURNOVER_NEW_SHA and TURNOVER_VERDICT in its environment; its failure is reported, never fatal.\n\n--report changes nothing: one line per unit (kind, registry, unit, running and candidate commits, changed-path count, decision) plus one tab-gardening row per registry (behind naming agentctl tabs enable when neither the keeper nor the timer is active and no opt-out pin exists, held under a pin, current with a runner active; turnover refreshes a running keeper and never installs one silently), exit 0 all current, 74 some behind (a behind gardening row counts), 75 errors or unknown commits that fail it. An unknown long-running unit systemd calls inactive at discovery (no commit, or a commit the checkout cannot compare) is skipped untouched and named in the notes, with active_state on its JSON row, and changes no exit code in a report, a dry run or an apply run and joins no alert (#3074); an active, reloading, activating, deactivating or failed unknown, a restore oneshot (inactive between boots), an unreadable unit and the global binary still exit 75 and alert. --dry-run prints the ordered plan including pins and notify calls. A watch or watch-agents unit's health window scales from its configured pass budget or interval (plus 90 s) unless --health-timeout-for names it exactly. A turnover run exits 0 when everything current or refreshed is healthy (a needs-daemon-reload, known inactive or inactive unknown skip is named with its reason and does not fail the run), 1 when a refresh or the global binary move failed, 4 when a rollback failed; a completed rollback leaves that unit on its old binary and the run continues with the remaining units, naming the rolled-back ones at the end. For a scheduled (timer) run, exits 0 and 74 are successes and 1, 4 and 75 are failures that alert the coordinator through the notify command, naming each failing unit and why and never a blank unit; notify reasons carry no raw unit values, sh -c script, or systemd-run output (a definition difference names the differing keys only, with full detail in the local report), and the verdict and unit fields are bounded with a truncation marker (use 'agentctl services turnover-notify', which sends under the turnover-timer identity). Like services refresh, turnover never runs a user-manager daemon-reload unless --allow-reload: a unit-file service whose move needs one (its first move to link form, a changed command, or NeedDaemonReload=yes) is skipped unchanged and named in the notes, and the rest move; use --allow-reload only in a window where a reload is safe. --exclude-window 'HH:MM-HH:MM TIMEZONE' (#3075, default none) defers a run that starts inside that IANA wall-clock window, a Persistent timer's boot catch-up included, before any discovery in every mode, and judges an applying run again before its build, after it, before each registry and group, per service, and before the global move: a build or service in hand finishes, nothing new starts inside, exclusion_window names the reading, and the exit is 74 unless a harder failure decided it. --json prints schema agentctl-services-turnover/v1."
    )]
    Turnover(ServicesTurnover),
    /// Notify wrapper for a timer-driven turnover: read TURNOVER_PHASE, TURNOVER_REGISTRY, TURNOVER_UNIT, TURNOVER_OLD_SHA, TURNOVER_NEW_SHA and TURNOVER_VERDICT, format them into a file, and send it to the coordinator under the timer identity (default: turnover-timer). Used as turnover's --notify command
    #[command(
        after_help = "Example: agentctl services turnover --notify 'agentctl services turnover-notify'\n\nThe scheduled turnover entry sets AGENTCTL_AGENT=turnover-timer and SuccessExitStatus for exits 0 and 74; exits 1, 4 and 75 are failures, and turnover sends a run-failed phase through this wrapper so the coordinator is alerted. Exit status is the send's."
    )]
    TurnoverNotify(ServicesTurnoverNotify),
    /// One team on the commit its own repository pins (#3109 team-pinned-agentctl): census this registry against the committed submodule gitlink, build that exact snapshot, or refresh only this registry's units on this host and flip the team's current link last. The global binary and other teams are never touched
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl services team-pin --superproject ~/project --submodule tools/agent-utils --from ~/project/mirror/agent-utils.git\n  agentctl --registry ~/project/.agentctl services team-pin --superproject ~/project --submodule tools/agent-utils --from ~/project/mirror/agent-utils.git --declare\n  agentctl --registry ~/project/.agentctl services team-pin --superproject ~/project --submodule tools/agent-utils --from ~/project/mirror/agent-utils.git --apply\n\n--registry DIR is required in effect: the bare .agentctl default is refused, because neither the environment nor an ancestor directory may choose the team a deployer moves (spell a registry here ./.agentctl). The committed gitlink decides the version, proved with replace refs off, inherited GIT_* variables removed, and submodule ignore settings overridden, so repository config cannot rewrite the proof. The run proves it from the superproject's HEAD tree, refuses a staged or dirty pin move, and proves the object source (--from, else the submodule checkout) holds that full commit; a mirror supplies objects and never chooses what runs. With no mode flag it is a census that writes nothing of its own: pin, the proved snapshot (files, hashes, --version, plugin home), marker, the team's current and previous links, every unit of this registry conditioned for this host with its definition and running process judged apart (a bridge's plugin home included, an unproved one blocking a current claim by name while a move already due sets AGENTCTL_HOME and proves the new process), units conditioned for another host, and anything uncovered, exit 0 converged and 74 on drift. It does execute each relevant binary's --version, as services list does, so read-only means no writes, not no execution. --declare writes only REGISTRY/team-pin.json, which host-wide turnover reads in planning and again before each unit, so turnover leaves this registry alone while watch repair still works; a turnover binary older than this command does not know the marker, so move that executor first or disable its timer. --build builds or reuses the pinned snapshot and touches no unit. --apply builds, then re-proves the pin, the marker, and the snapshot under the refresh lock (a marker declared or a snapshot pruned during the build blocks it), declares, and refreshes only the in-scope units with refresh's backups, health checks, stop on failure, and automatic rollback. In scope means this registry, ConditionHost and AssertHost passing here, active bridges, watchers, the watch, and headless wrappers, plus a restore oneshot in any state. Discovery is host-wide, because the installed restore-teams unit names no registry: its teams are proved from its --config teams file and filters, and one that restores this team, or whose teams cannot be proved, never moves for one team and blocks by name. Unknown and unreadable candidates are host-judged too, so another host's unit neither moves nor blocks here. Inactive or unreadable units, a bridge whose outbound helper the snapshots do not own, and other agentctl units naming this registry block the apply by name until --allow-uncovered UNIT names each one. A helper the snapshots do own is the apply's work: only the pinned snapshot's canonical bin/agentctl-slack-outbound counts as on the pin, because the bridge seals its helper at startup and refuses a path with a symlink in it, so the team's current link can never stand in bridge.json. The apply changes that one string under the bridge's state lock, backed up first, after a transient bridge stops or just before a unit-file bridge restarts, and restarts a current bridge for the helper alone; a skip writes nothing, a failure puts a real old helper back before the old unit starts, and standing authority that pins bridge.json by digest blocks the move. A warm worker stays outside the pin and the census names its socket. The team directory and both links are preflighted before any unit moves, the census runs again after the refresh so a unit installed mid-apply or a daemon still on old code holds the flip by name, and a final census or flip that still fails keeps the report and deploy record naming what moved. The team's current link (ROOT/teams/KEY/current, so the team CLI is its bin/agentctl) flips last, and only when every in-scope unit is current in process as well as definition, refreshed, or updated while inactive: a needs-daemon-reload or busy-headless skip leaves current where it was and exits 1, a failed rollback 4. There is no --dry-run, because status is the census, and no revision flag, because a rollback is a committed gitlink revert deployed the same way. The snapshot still carries agentctl, the Slack plugin, and the Slack outbound helper only; wrkslots and the other tools are named uncovered. --json prints schema agentctl-services-team-pin/v1. The services guide has the migration, frequent pin bumps, and rollback."
    )]
    TeamPin(ServicesTeamPin),
    /// Read-only: list every live transient unit (scopes and services made through the systemd API) with its cgroup and accounting, save that list, or check a saved list after a daemon-reload: each unit whose cgroup still runs must still be active by name in systemd, in the same cgroup, with its CPU accounting still readable
    #[command(
        after_help = "Examples:\n  agentctl services transients\n  agentctl services transients --save ~/reload-window/before.json\n  agentctl services transients --check ~/reload-window/before.json\n\nFor a user-manager daemon-reload that cannot be avoided (the one-time move of a unit file to link form by services refresh), save the list just before the reload and check it just after. The record has, per transient unit: systemd's ActiveState/SubState, ControlGroup and MainPID, and from the cgroup under --cgroup-root: populated (cgroup.events), processes (cgroup.procs), cpu usage_usec (cpu.stat) and memory.current. The check reads both again. A unit whose cgroup still has processes is LOST when systemd no longer lists it by name, reports it inactive or failed, names another cgroup, or its cpu.stat stops reading or goes backwards: a meter that finds the unit by name would go blind. A unit whose cgroup has no processes now ENDED (its work finished or it was stopped); units started since are listed. Nothing is changed; --save refuses an existing file. --json prints schema agentctl-services-transients/v1 (list, save) or agentctl-services-transients-check/v1 (check). Exit status: 0 listed, saved, or no recorded unit lost; 1 a recorded unit was lost."
    )]
    Transients(ServicesTransients),
    /// Print the services guide
    Userguide,
}

#[derive(Args)]
struct ServicesTurnoverNotify {
    /// Agent to send the formatted turnover message to (default: the designated coordinator of the registry TURNOVER_REGISTRY names — its restore.json coordinator, else its coordinator.json name, else coordinator — resolved in that registry)
    #[arg(long, value_name = "NAME")]
    to: Option<String>,
    /// Sender identity for the send (default: turnover-timer, the designed timer identity)
    #[arg(long, value_name = "NAME", default_value = "turnover-timer")]
    agent: String,
}

#[derive(Args)]
struct ServicesList {
    /// Print the report as JSON (schema agentctl-services-list/v1) instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ServicesBuild {
    /// The Git checkout to build (default: $AGENT_UTILS_CHECKOUT, else the checkout containing the current directory)
    #[arg(long = "from", value_name = "CHECKOUT")]
    from: Option<PathBuf>,
    /// The commit to build, any revision Git accepts (default: HEAD)
    #[arg(long, default_value = "HEAD", value_name = "REV")]
    revision: String,
    /// cargo executable (default: cargo on PATH, else ~/.cargo/bin/cargo)
    #[arg(long, value_name = "PATH")]
    cargo: Option<PathBuf>,
    /// Parent of the temporary source and target directory, which is removed afterwards (default: the system temporary directory)
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,
    /// Keep the temporary directory, for inspecting a failed build
    #[arg(long)]
    keep_work: bool,
}

#[derive(Args)]
struct ServicesTransients {
    /// Write the list to FILE (which must not exist) for a later --check
    #[arg(long, value_name = "FILE", conflicts_with = "check")]
    save: Option<PathBuf>,
    /// Compare FILE, written by --save, with what systemd and the kernel say now
    #[arg(long, value_name = "FILE")]
    check: Option<PathBuf>,
    /// The cgroup v2 mount the ControlGroup paths are under
    #[arg(long, value_name = "DIR", default_value = "/sys/fs/cgroup")]
    cgroup_root: PathBuf,
    /// Print JSON instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ServicesRefresh {
    /// Refresh only this unit (with or without .service); repeat for several (default: every service of the registry)
    #[arg(long, value_name = "UNIT")]
    only: Vec<String>,
    /// Print the plan and the commands it would run; change and write nothing
    #[arg(long)]
    dry_run: bool,
    /// The snapshot to move onto, by at least 7 characters of its commit (default: the snapshot of the newest commit, by commit time)
    #[arg(long, value_name = "COMMIT")]
    snapshot: Option<String>,
    /// Restart a service that already runs the snapshot
    #[arg(long)]
    force: bool,
    /// Seconds a restarted service has to pass its health check, 10-3600 (default: 120)
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    health_timeout: u64,
    /// Explicit health timeout for one unit, UNIT=SECONDS (10-3600); repeat for several. Wins exactly over the scaled watch window
    #[arg(long = "health-timeout-for", value_name = "UNIT=SECONDS")]
    health_timeout_for: Vec<String>,
    /// Seconds to wait for a headless agent in a turn to go idle before skipping it, 0-86400 (default: 600)
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    headless_wait: u64,
    /// Where drop-ins for unit-file services go (default: $XDG_CONFIG_HOME/systemd/user, else ~/.config/systemd/user)
    #[arg(long, value_name = "DIR")]
    drop_in_dir: Option<PathBuf>,
    /// Run `systemctl --user daemon-reload` where a unit-file move needs one (the one-time move to link form, a changed command, or NeedDaemonReload=yes). Without it (the default) no path reloads, not even a rollback: such a unit is skipped unchanged and named (reason needs-daemon-reload), and the rest move. Use it only in a window where a reload is safe on this host
    #[arg(long)]
    allow_reload: bool,
    /// Print the report as JSON (schema agentctl-services-refresh/v1) instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ServicesPrune {
    /// How many of the newest otherwise-unreferenced snapshots to keep (default: 3)
    #[arg(long, default_value_t = 3, value_name = "N")]
    keep: usize,
    /// Delete the snapshots the report names; without this the run changes nothing
    #[arg(long)]
    apply: bool,
    /// The global agentctl binary a ROOT/global.pin can protect (default: ~/.local/bin/agentctl; an empty value skips it)
    #[arg(long, value_name = "PATH")]
    global_binary: Option<String>,
    /// Print the report as JSON (schema agentctl-services-prune/v1) instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ServicesTurnover {
    /// Read-only: report who is behind, per unit; build and move nothing. Exit 0 all current, 74 some behind, 75 errors or unknown commits that fail it (an inactive unknown long-running unit is named and does not, #3074)
    #[arg(long)]
    report: bool,
    /// Print the ordered plan (refresh order, pins, notify calls); change nothing
    #[arg(long)]
    dry_run: bool,
    /// The Git checkout main is resolved and built from (default: $AGENT_UTILS_CHECKOUT, else the checkout containing the current directory)
    #[arg(long = "from", value_name = "CHECKOUT")]
    from: Option<PathBuf>,
    /// The commit to turn over to, any revision Git accepts (default: HEAD)
    #[arg(long, default_value = "HEAD", value_name = "REV")]
    revision: String,
    /// cargo executable for the snapshot build (default: cargo on PATH, else ~/.cargo/bin/cargo)
    #[arg(long, value_name = "PATH")]
    cargo: Option<PathBuf>,
    /// Parent of the snapshot build's temporary directory (default: the system temporary directory)
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,
    /// Keep the snapshot build's temporary directory, for inspecting a failed build
    #[arg(long)]
    keep_work: bool,
    /// Command run before a registry's first refresh and after each of its units, with TURNOVER_PHASE, TURNOVER_REGISTRY, TURNOVER_UNIT, TURNOVER_OLD_SHA, TURNOVER_NEW_SHA and TURNOVER_VERDICT set; a registry's own turnover-notify file wins. Its failure is reported, never fatal
    #[arg(long, value_name = "COMMAND")]
    notify: Option<String>,
    /// The global agentctl binary moved last of all (default: ~/.local/bin/agentctl; an empty value skips it)
    #[arg(long, value_name = "PATH")]
    global_binary: Option<String>,
    /// Seconds a restarted service has to pass its health check, 10-3600 (default: 120)
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    health_timeout: u64,
    /// Explicit health timeout for one unit, UNIT=SECONDS (10-3600); repeat for several. Wins exactly over the scaled watch window
    #[arg(long = "health-timeout-for", value_name = "UNIT=SECONDS")]
    health_timeout_for: Vec<String>,
    /// Seconds to wait for a headless agent in a turn to go idle before skipping it, 0-86400 (default: 600)
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    headless_wait: u64,
    /// Where drop-ins for unit-file services go (default: $XDG_CONFIG_HOME/systemd/user, else ~/.config/systemd/user)
    #[arg(long, value_name = "DIR")]
    drop_in_dir: Option<PathBuf>,
    /// Run `systemctl --user daemon-reload` where a unit-file move needs one (the one-time move to link form, a changed command, or NeedDaemonReload=yes). Without it (the default) such a unit is skipped unchanged and named, and the rest move: use it only in a window where a reload is safe on this host
    #[arg(long)]
    allow_reload: bool,
    /// Move only the global agentctl binary (#2997 services-global-only-adopt): discover no units, run no notify calls, and garden no tabs; the refresh lock, ROOT/global.pin, verified snapshot, backup, commit check, and automatic rollback still apply
    #[arg(long)]
    global_only: bool,
    /// Explicit consent to adopt a global binary whose --version names agentctl but no commit; only with --global-only. Its previous target or file backup and SHA-256 are recorded under ROOT/global-backups
    #[arg(long, requires = "global_only")]
    adopt_unknown_global: bool,
    /// Defer inside a local wall-clock window, 'HH:MM-HH:MM TIMEZONE' with an IANA timezone (#3075; default: none, so a run without it is unchanged). The start minute is inside, the end minute outside, and an end not after the start runs through midnight. A run that starts inside, a Persistent timer's boot catch-up included, discovers, builds, notifies and moves nothing in every mode and exits 74 with exclusion_window naming the reading; an applying run is judged again before its build, after it, before each registry and group, per service, and before the global move, so a build or service in hand finishes and nothing new starts inside, exit 74 unless a harder failure decided the code. Example: --exclude-window '07:00-09:00 America/New_York'
    #[arg(long, value_name = "WINDOW", value_parser = parse_exclusion_window)]
    exclude_window: Option<crate::services::turnover::ExclusionWindow>,
    /// Print the report as JSON (schema agentctl-services-turnover/v1) instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ServicesTeamPin {
    /// The harness repository whose committed tree holds the pin; it must be the repository top level, never a directory inside one (required)
    #[arg(long, value_name = "DIR")]
    superproject: PathBuf,
    /// The submodule carrying this tool, as a plain relative path inside the superproject. A separate tools submodule keeps a development primary out of the deploy path (required)
    #[arg(long, value_name = "PATH")]
    submodule: PathBuf,
    /// Where the pinned objects come from, a bare mirror or another clone proved to hold the gitlink commit (default: the submodule checkout, which must be a checkout of its own)
    #[arg(long = "from", value_name = "SOURCE")]
    from: Option<PathBuf>,
    /// Write REGISTRY/team-pin.json only, so host-wide turnover skips this registry in planning and in its fresh per-unit check while watch repair still works. No unit is discovered or moved; a turnover binary older than this command does not know the marker
    #[arg(long, conflicts_with_all = ["build", "apply"])]
    declare: bool,
    /// Build or reuse the exact pinned snapshot in the shared cache. No unit is discovered or moved and no link flips
    #[arg(long, conflicts_with = "apply")]
    build: bool,
    /// Build the pin, declare ownership, refresh only this registry's units on this host, and flip ROOT/teams/KEY/current last when every in-scope unit passes. Without a mode flag the run is a read-only census
    #[arg(long)]
    apply: bool,
    /// Accept one uncovered unit by name, with or without .service; repeat for several. Uncovered means inactive, unreadable, cross-team, outbound-helper drift, or another agentctl unit naming this registry, and each unaccepted one blocks an apply before anything moves
    #[arg(long, value_name = "UNIT")]
    allow_uncovered: Vec<String>,
    /// Restart a service that already runs the pinned snapshot
    #[arg(long)]
    force: bool,
    /// cargo executable for the snapshot build (default: cargo on PATH, else ~/.cargo/bin/cargo; needed only when the snapshot is not built)
    #[arg(long, value_name = "PATH")]
    cargo: Option<PathBuf>,
    /// Parent of the snapshot build's temporary directory (default: the system temporary directory)
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,
    /// Keep the snapshot build's temporary directory, for inspecting a failed build
    #[arg(long)]
    keep_work: bool,
    /// Seconds a restarted service has to pass its health check, 10-3600 (default: 120)
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    health_timeout: u64,
    /// Explicit health timeout for one unit, UNIT=SECONDS (10-3600); repeat for several. Wins exactly over the scaled watch window
    #[arg(long = "health-timeout-for", value_name = "UNIT=SECONDS")]
    health_timeout_for: Vec<String>,
    /// Seconds to wait for a headless agent in a turn to go idle before skipping it, 0-86400 (default: 600). A skipped wrapper blocks the current flip
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    headless_wait: u64,
    /// Where drop-ins for unit-file services go (default: $XDG_CONFIG_HOME/systemd/user, else ~/.config/systemd/user)
    #[arg(long, value_name = "DIR")]
    drop_in_dir: Option<PathBuf>,
    /// Run `systemctl --user daemon-reload` where a unit-file move needs one. Without it (the default) such a unit is skipped unchanged, the current link does not flip, and the run exits 1 naming it: use it only in a window where a reload is safe on this host
    #[arg(long)]
    allow_reload: bool,
    /// Print the report as JSON (schema agentctl-services-team-pin/v1) instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct InstallUnits {
    /// Directory to write the units into, normally ~/.config/systemd/user (required)
    #[arg(long, value_name = "DIR")]
    dest: PathBuf,
    /// The agentctl executable the units run (default: this executable; with --daily-turnover, ~/.local/bin/agentctl, the global binary turnover moves)
    #[arg(long, value_name = "PATH")]
    agentctl: Option<PathBuf>,
    /// The chat bridge unit to order after the Herdr server; writes UNIT.d/zz-agentctl-after-herdr.conf, named to sort after numbered drop-ins. The drop-in refuses a restart on exit 78, but it cannot fix the command, so that command still needs its own absolute --herdr-bin
    #[arg(long, value_name = "UNIT")]
    bridge_unit: Option<String>,
    /// List what would be written without writing
    #[arg(long)]
    dry_run: bool,
    /// Replace existing files whose contents differ (default: refuse and name them); never a unit whose one direct ExecStart names another registry, or a file that could not be read
    #[arg(long)]
    force: bool,
    /// Write only agentctl-headless-NAME.service, which runs `agentctl run-headless NAME` for
    /// the headless agent NAME, instead of the restore units; the unit gets this shell's PATH, the recorded harness's own binary as PATH finds it (nothing pinned when no headless record stands yet), and CLAUDE_CONFIG_DIR when set for a Claude Code lane
    #[arg(long, value_name = "NAME", conflicts_with_all = ["bridge_unit", "bridge"])]
    headless: Option<String>,
    /// Write only agentctl-bridge-NAME.service, the persistent user unit that runs the chat
    /// bridge NAME (state REGISTRY/bridges/NAME), instead of the restore units; repeat for
    /// several bridges. The unit pins the resolved absolute --herdr-bin and refuses a restart
    /// on exit 78, and the report warns when a services drop-in in the destination shadows
    /// the base command
    #[arg(long, value_name = "NAME", conflicts_with = "bridge_unit")]
    bridge: Vec<String>,
    /// Write only the persistent timer/service pairs named by the team spec: for every
    /// `scheduled` entry ({name, on_calendar, command}) in REGISTRY/restore.json, write
    /// agentctl-scheduled-NAME.timer plus agentctl-scheduled-NAME.service (with
    /// ConditionHost set to this host), instead of the restore units
    #[arg(long, conflicts_with_all = ["bridge_unit", "bridge", "headless"])]
    scheduled: bool,
    /// Write only agent-restore-teams.service, the boot unit that runs
    /// `restore-teams --config PATH --boot` for every team the teams file
    /// at PATH names (schema agentctl-restore-teams/v1), instead of the
    /// restore units. Example: agentctl install-units --dest ~/.config/systemd/user --teams-config ~/.config/agentctl/teams.json
    #[arg(long, value_name = "PATH", conflicts_with_all = ["bridge_unit", "bridge", "headless", "scheduled"])]
    teams_config: Option<PathBuf>,
    /// Write only agentctl-tab-hygiene.service plus agentctl-tab-hygiene.timer, the opt-in
    /// scheduled tab-hygiene pair for this registry (#1971): the timer runs
    /// `agentctl tabs --apply` shortly after boot and then every five minutes, so canonical
    /// tab order and bare-shell closes happen without a watch daemon. Writes nothing else
    /// and enables nothing; the operator enables the timer after reviewing the files.
    /// Example: agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --tab-hygiene
    #[arg(long, conflicts_with_all = ["bridge_unit", "bridge", "headless", "scheduled", "teams_config"])]
    tab_hygiene: bool,
    /// Write only this registry's agentctl-shepherd-<key>.service, the always-on boot unit that runs `agentctl start-recovery` for this registry (#1559), instead of the restore units. Writes the file only and never enables, starts, or reloads anything: the operator enables it deliberately. Example: agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --shepherd
    #[arg(long, conflicts_with_all = ["bridge_unit", "bridge", "headless", "scheduled", "teams_config"])]
    shepherd: bool,
    /// Write the daily services-turnover entry into REGISTRY/restore.json (`scheduled` name turnover: 05:30 America/New_York, a two-hour timeout, HOME, a built PATH, this shell's XDG roots and AGENTCTL_AGENT=turnover-timer, exits 0 and 74 as success, services turnover-notify as the notify command) and only its agentctl-scheduled-turnover timer pair, bound to this host, instead of the restore units (#3072). --from is required; a differing entry or pair is refused unless --force, an identical rerun changes no configuration, and nothing is enabled, started, or reloaded. Example: agentctl --registry ~/project/.agentctl install-units --dest ~/.config/systemd/user --daily-turnover --from ~/project/source-mirror.git
    #[arg(long, requires = "from", conflicts_with_all = ["bridge_unit", "bridge", "headless", "scheduled", "teams_config", "tab_hygiene", "shepherd"])]
    daily_turnover: bool,
    /// With --daily-turnover (required there): the Git checkout or bare mirror turnover resolves and builds from, proved to hold --revision before anything is written. Keeping it current stays the host's step, a mirror feed or a pull; no source is guessed
    #[arg(long = "from", value_name = "CHECKOUT", requires = "daily_turnover")]
    from: Option<PathBuf>,
    /// With --daily-turnover: the revision turnover turns over to, any revision Git accepts in --from (default: main)
    #[arg(long, value_name = "REV", requires = "daily_turnover")]
    revision: Option<String>,
    /// With --daily-turnover: the systemd OnCalendar value, which may name a timezone (default: *-*-* 05:30:00 America/New_York)
    #[arg(long, value_name = "SCHEDULE", requires = "daily_turnover")]
    on_calendar: Option<String>,
    /// With --daily-turnover: a user unit the turnover service is ordered after, such as the mirror feed that keeps --from current; repeat for several (default: none; ordering only, so the feed must be started by its own timer)
    #[arg(long, value_name = "UNIT", requires = "daily_turnover")]
    after: Vec<String>,
    /// With --daily-turnover: write this exclusion window, 'HH:MM-HH:MM TIMEZONE' with an IANA timezone, into the installed turnover command (#3075; default: none, so the entry is the one every earlier install wrote). The timer stays Persistent=true; a missed run caught up at boot inside the window defers with a named report at exit 74, a success the entry already names, and the next scheduled run retries. Example: --exclude-window '07:00-09:00 America/New_York'
    #[arg(long, value_name = "WINDOW", requires = "daily_turnover", value_parser = parse_exclusion_window)]
    exclude_window: Option<crate::services::turnover::ExclusionWindow>,
}

#[derive(Args)]
struct Turnover {
    #[command(flatten)]
    agent: Named,
    /// Seconds to wait for the agent's handoff before giving up with the agent unchanged (default: 900)
    #[arg(long, default_value = "900", value_parser = clap::value_parser!(u64).range(1..), value_name = "SECONDS")]
    handoff_timeout: u64,
    /// Seconds to wait for a running turn to end before the wrapper stops (default: 600)
    #[arg(long, default_value = "600", value_parser = clap::value_parser!(u64).range(1..), value_name = "SECONDS")]
    wait: u64,
    /// Deliver the handoff request mid-turn as a headless send whose urgent flag is set, so it waits for the lifecycle lock at urgent rank, and interrupt a running turn instead of waiting for it before the stop
    #[arg(long)]
    interrupt: bool,
    /// Use this file as the handoff instead of asking the agent (for a wedged or dead harness): a bounded regular text file with a body, a readable link included; in the asking phase it cancels the known request and replaces its handoff under a different number
    #[arg(long, value_name = "PATH", conflicts_with = "no_ask")]
    handoff_file: Option<PathBuf>,
    /// Do not ask the agent: write a mechanical handoff from its event log, queue and working tree; in the asking phase it cancels the known request and replaces its handoff under a different number
    #[arg(long)]
    no_ask: bool,
    /// Abandon a turnover that has not stopped the wrapper yet, cancelling its known handoff request first (the handoff file is kept)
    #[arg(long, conflicts_with_all = ["handoff_file", "no_ask", "interrupt"])]
    abort: bool,
}

#[derive(Args)]
struct History {
    /// Agent name whose sessions to list (required unless --session); a former name works too
    #[arg(
        value_name = "NAME",
        required_unless_present = "session",
        conflicts_with = "session"
    )]
    name: Option<String>,
    /// Include earlier lines too: work the name ran before its latest fresh start
    #[arg(long, conflicts_with = "session")]
    all: bool,
    /// Print the history as one JSON document instead of text
    #[arg(long)]
    json: bool,
    /// List the agents (name and generation token) that ran this harness conversation ID instead
    #[arg(long, value_name = "ID")]
    session: Option<String>,
}

#[derive(Args)]
struct Pacing {
    /// The agent watcher's state directory holding pacing-telemetry/; name it when watch-agents runs with a custom --state-dir, since the default state directory is shared by every registry that didn't choose one (default: $XDG_STATE_HOME/agentctl/agent-watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Days of judgements to read, from 1 to 365 (default: 7). Day files keep 90 days whatever this says; the single file earlier builds wrote can be older
    #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(u64).range(1..=365), value_name = "N")]
    days: u64,
}

#[derive(Args)]
struct Tail {
    #[command(flatten)]
    agent: Named,
    /// Keep printing new events until interrupted (polls every 250 ms, across wrapper restarts and segment rotations); without --last or --since it starts with the last 200 events
    #[arg(long, short = 'f')]
    follow: bool,
    /// Print only events after this sequence number (use --since 0 with --follow for the whole log)
    #[arg(long, value_name = "SEQ", conflicts_with = "last")]
    since: Option<u64>,
    /// Print only the last N matching events (then follow, with --follow)
    #[arg(long, value_name = "N")]
    last: Option<usize>,
    /// Print events verbatim as JSON lines; holes in the sequence print as {"gap": ...}
    #[arg(long)]
    json: bool,
    /// Comma-separated event types to print; a trailing dot matches a prefix (example: tool.,turn.completed)
    #[arg(long, value_name = "TYPES", value_delimiter = ',')]
    types: Vec<String>,
    /// Columns to wrap at, at least 20 (default: the terminal's width, read again before each event so a resized pane rewraps; 100 when standard output is not a terminal)
    #[arg(long, value_name = "COLS")]
    width: Option<usize>,
    /// Plain text: no colors, Markdown markers kept as written (default when standard output is not a terminal, NO_COLOR is set and not empty, or TERM is dumb)
    #[arg(long, conflicts_with_all = ["pretty", "json"])]
    plain: bool,
    /// Colors and styled Markdown even when standard output is not a terminal, as for `less -R`
    #[arg(long, conflicts_with = "json")]
    pretty: bool,
    /// Lines of a tool result shown under the call before the rest is folded into "… N more lines"; 0 shows none (default: 4)
    #[arg(long, default_value = "4", value_name = "N")]
    tool_lines: usize,
    /// Print the event with this sequence number and the rest of its turn, then exit; exit 1 when it does not exist
    #[arg(long, value_name = "SEQ", conflicts_with_all = ["follow", "since", "last"])]
    at: Option<u64>,
}

#[derive(Args)]
struct Console {
    #[command(flatten)]
    agent: Named,
    /// Print only the last N matching events before the input line (default: the last 200)
    #[arg(long, value_name = "N")]
    last: Option<usize>,
    /// Comma-separated event types to print; a trailing dot matches a prefix (example: tool.,turn.completed)
    #[arg(long, value_name = "TYPES", value_delimiter = ',')]
    types: Vec<String>,
    /// Columns to wrap at, at least 20 (default: the terminal's width, read again before each event so a resized pane rewraps; 100 when standard output is not a terminal)
    #[arg(long, value_name = "COLS")]
    width: Option<usize>,
    /// Plain text: no colors, Markdown markers kept as written (default when standard output is not a terminal, NO_COLOR is set and not empty, or TERM is dumb)
    #[arg(long, conflicts_with_all = ["pretty"])]
    plain: bool,
    /// Colors and styled Markdown even when standard output is not a terminal, as for `less -R`
    #[arg(long)]
    pretty: bool,
    /// Lines of a tool result shown under the call before the rest is folded into "… N more lines"; 0 shows none (default: 4)
    #[arg(long, default_value = "4", value_name = "N")]
    tool_lines: usize,
}

/// Run `agentctl console NAME`: the tail rendering above an owner input
/// line, in this process, until the owner leaves it.
fn run_console(
    manager: &crate::subagents::ManagedAgents<'_, dyn crate::subagents::ManagedApi>,
    registry: &Path,
    value: Console,
) -> Result<i32, Failure> {
    let terminal = io::stdout().is_terminal();
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
        || std::env::var_os("TERM").is_some_and(|value| value == "dumb");
    let options = crate::headless::tail::TailOptions {
        follow: true,
        last: value.last,
        types: value.types,
        width: value.width.unwrap_or(100).max(20),
        auto_width: value.width.is_none() && terminal,
        pretty: value.pretty || (terminal && !no_color && !value.plain),
        tool_lines: value.tool_lines,
        console: true,
        ..crate::headless::tail::TailOptions::default()
    };
    crate::console::run(manager, registry, &value.agent.name, options).map_err(Failure::Usage)
}

#[derive(Args)]
struct TakeoverArgs {
    #[command(flatten)]
    agent: Named,
    /// Herdr workspace for the interactive tab (default: the caller's own, from HERDR_WORKSPACE_ID)
    #[arg(long, value_name = "ID")]
    workspace: Option<String>,
    /// Interrupt a running turn instead of waiting for it to end
    #[arg(long)]
    interrupt: bool,
    /// Seconds to wait for a running turn to end before giving up with the agent unchanged (default: 600)
    #[arg(long, default_value = "600", value_parser = clap::value_parser!(u64).range(1..), value_name = "SECONDS")]
    wait: u64,
    /// Claude Code executable for the interactive session (default: the one the wrapper ran when it was named by absolute path, else claude on the tab's PATH)
    #[arg(long, value_name = "PATH")]
    claude_bin: Option<PathBuf>,
}

#[derive(Args)]
struct HandoverArgs {
    /// Current coordinator to stop after the handover
    #[arg(value_name = "OLD")]
    old: String,
    /// New coordinator to designate (started, or a dead record to revive)
    #[arg(value_name = "NEW")]
    new: String,
}

#[derive(Args)]
struct HandbackArgs {
    #[command(flatten)]
    agent: Named,
    /// Seconds to wait for the interactive session to end; SIGKILL follows SIGTERM after half of it (default: 60)
    #[arg(long, default_value = "60", value_parser = clap::value_parser!(u64).range(1..), value_name = "SECONDS")]
    wait: u64,
}

#[derive(Args)]
struct TakeoverHold {
    #[command(flatten)]
    agent: Named,
    /// The takeover's token from the record
    #[arg(long)]
    token: String,
    /// Claude Code executable
    #[arg(long, value_name = "PATH")]
    claude_bin: Option<PathBuf>,
}

#[derive(Args)]
struct LeanHook {
    /// The lean agent this hook guards; send and interrupt may name only agents whose managed_by chain leads to it, or a --lane
    #[arg(long, value_name = "NAME")]
    agent: String,
    /// Longest Bash call allowed, in seconds; a call asking for a longer timeout is refused
    #[arg(long, value_name = "SECONDS", default_value = "30")]
    bash_timeout: u64,
    /// An agent send and interrupt may also name (repeatable), such as the hands lane
    #[arg(long = "lane", value_name = "NAME")]
    lanes: Vec<String>,
    /// An operator-added read-only command, as space-separated words that a command must start with (repeatable)
    #[arg(long = "extra-command", value_name = "WORDS")]
    extra_commands: Vec<String>,
}

#[derive(Args)]
struct CommandGuardHook {
    /// The agent this hook guards; a refusal names its recorded lane coordinator for a false-positive report
    #[arg(long, value_name = "NAME")]
    agent: String,
    /// A configured protected root a recursive walk is refused at, above, or unallowed under (repeatable, absolute)
    #[arg(long = "protected-root", value_name = "PATH")]
    protected_roots: Vec<String>,
    /// A configured allowed root exempting a walk under a protected root (repeatable, absolute)
    #[arg(long = "allowed-root", value_name = "PATH")]
    allowed_roots: Vec<String>,
    /// The lane's own folder, its registered working directory at render time
    #[arg(long, value_name = "PATH")]
    own_folder: Option<String>,
}

#[derive(Args)]
struct MuseExecRelay {
    /// The recorded Muse session each `muse exec` resumes
    #[arg(long, value_name = "UUID")]
    session: String,
    /// Muse executable
    #[arg(long, value_name = "PATH", default_value = "muse")]
    muse_bin: String,
    /// Model passed to each `muse exec`
    #[arg(long, value_name = "ID")]
    model: Option<String>,
    /// Provider passed to each `muse exec`
    #[arg(long, value_name = "ID")]
    provider: Option<String>,
    /// The relay runs inside a slot box or mask namespace: each exec runs the runtime with its own sandbox off
    #[arg(long)]
    disable_sandbox: bool,
}

#[derive(Args)]
struct ApprovalAnswer {
    #[command(flatten)]
    agent: Named,
    /// The prompt's ID from `agentctl approvals` or the chat post (a<digits>); omitted, the only pending prompt
    id: Option<String>,
    /// Why, passed to the model with a denial (at most 500 bytes; deny only)
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
}

/// The watchers' stale threshold (#2874): `--queue-stale-minutes` when given, else the
/// registry's `settings.json` `queue_stale_seconds`, else 10 minutes.
fn queue_stale(registry: &Path, minutes: Option<u16>) -> Duration {
    if let Some(minutes) = minutes {
        return Duration::from_secs(u64::from(minutes) * 60);
    }
    let (threshold, warning) = crate::profiles::queue_stale(registry);
    if let Some(warning) = warning {
        eprintln!("agentctl: {warning}");
    }
    threshold
}

/// Name a send's recipient in its JSON (#2874 agentctl-send-pending-no-recipient): the agent
/// (`agent`), the pane its record names (`pane`), and, unless the prompt was delivered, the
/// `agentctl receipt` command that says where it ended. A queue-only send returns before any
/// drain, so this is how its sender follows it to a definite state.
fn name_recipient<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &crate::subagents::ManagedAgents<'_, A>,
    target: &str,
    document: &mut Value,
) {
    if !document.is_object() {
        return;
    }
    // The recipient is the resolved record agent, never a typed alias (#2874).
    let resolved = manager.resolved_agent_name(target);
    if document.get("agent").is_none() {
        document["agent"] = json!(resolved);
    }
    if document.get("pane").is_none() {
        if let Some(pane) = manager.recorded_pane(target) {
            document["pane"] = json!(pane);
        }
    }
    if document.get("recipient").is_none() {
        document["recipient"] = json!({
            "agent": resolved,
            "pane": document.get("pane").cloned().unwrap_or(Value::Null),
            "token": manager.recorded_token_marker(target),
        });
    }
    let delivered = document["outcome"] == "delivered";
    if let Some(identifier) = document["message_id"]
        .as_str()
        .filter(|identifier| !delivered && !identifier.is_empty())
    {
        document["receipt"] = json!(format!("agentctl receipt {resolved} {identifier}"));
    }
}

/// `agentctl approve` or `agentctl deny` (`#671 headless-approval-surface`).
fn answer_prompt<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &crate::subagents::ManagedAgents<'_, A>,
    value: &ApprovalAnswer,
    decision: crate::headless::approval::Decision,
) -> Result<Value, Failure> {
    if decision == crate::headless::approval::Decision::Approve && value.reason.is_some() {
        return Err(Failure::Usage(
            "--reason goes with deny; an approval runs the call unchanged".to_owned(),
        ));
    }
    if let Some(id) = value.id.as_deref() {
        if !crate::headless::approval::valid_id(id) {
            return Err(Failure::Usage(format!(
                "{id:?} is not an approval ID (a<digits>, as `agentctl approvals` lists)"
            )));
        }
    }
    Ok(manager.headless_answer(
        &value.agent.name,
        value.id.as_deref(),
        decision,
        value.reason.as_deref(),
    )?)
}

#[derive(Args)]
struct SetEffort {
    #[command(flatten)]
    agent: Named,
    /// New reasoning effort level, validated against the agent's harness (Claude Code: low, medium, high, xhigh, max; Muse: none, minimal, low, medium, high, xhigh, max, ultra; Codex: minimal, low, medium, high, xhigh, max, ultra)
    #[arg(value_name = "LEVEL")]
    level: String,
    /// Allow the change to take effect even while the agent is mid-turn (the running turn itself is never killed; the new level applies from the next turn or launch)
    #[arg(long)]
    urgent: bool,
}

#[derive(Args)]
struct SetModel {
    #[command(flatten)]
    agent: Named,
    /// New model name, validated against the agent's harness (the harness itself accepts the name; agentctl keeps no model allowlist)
    #[arg(value_name = "MODEL")]
    model: String,
    /// Change an idle local Muse pane now, with no restart; refuse busy, staged, queued, or unproved cases and update no metadata on uncertainty (default: record for relaunch only)
    #[arg(long)]
    live: bool,
}

#[derive(Args)]
struct RunHeadless {
    #[command(flatten)]
    agent: Named,
    /// Reasoning effort for the headless harness (Claude Code levels: low, medium, high, xhigh, max); recorded in the agent record and overriding its profile, so later launches and latency stamps use it (default: the recorded effort, else the harness default)
    #[arg(long, alias = "reasoning-effort", value_name = "LEVEL")]
    effort: Option<String>,
    /// Owner-declared off-limits path to mask for this agent; repeatable. Recorded on the agent record and winning over its launch profile's masked_paths on every launch; a wrapper launch whose mask cannot be set up is refused (default: the recorded or profile masks, else no masking)
    #[arg(long = "masked-paths", value_name = "PATH")]
    masked_paths: Vec<String>,
    /// The recorded harness's executable, despite the historical flag name: a binary belonging to another headless harness refuses by name, and a Muse exec lane carries it as its relay's --muse-bin rather than losing the relay (default: the harness binary on PATH)
    #[arg(long, value_name = "PATH")]
    claude_bin: Option<PathBuf>,
    /// Lines of each tool result kept, credential-shaped words masked, as the `preview` of its tool.completed event, at most 8; 0 keeps no output in the log (default: 8)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(0..=8))]
    tool_preview_lines: Option<u64>,
    /// Seconds a permission prompt waits for the owner's answer before it is denied: 0 denies at once (after a 3 s grace for the host's own permission hooks), or 10 to 86400 to ask the owner (default: the agent's profile approval_timeout_s, then the registry default in profiles.json, then 0)
    #[arg(long, value_parser = approval_timeout_seconds, value_name = "SECONDS")]
    approval_timeout: Option<u64>,
    /// Deny permission prompts at once instead of asking the owner (runs Claude Code with --permission-prompts none)
    #[arg(long)]
    no_approvals: bool,
    /// Accept answers from processes in the harness's own control group (by default refused, so a tool call that left the harness's process tree still cannot answer); for a wrapper that is not run as its own systemd unit
    #[arg(long)]
    approval_shared_cgroup: bool,
}

/// `run-headless --approval-timeout` (#2421): 0 (deny at once) or 10 to 86400 seconds.
fn approval_timeout_seconds(text: &str) -> std::result::Result<u64, String> {
    let seconds: u64 = text
        .parse()
        .map_err(|_| format!("{text:?} is not a whole number of seconds"))?;
    if seconds == 0 || (10..=86_400).contains(&seconds) {
        Ok(seconds)
    } else {
        Err("must be 0 (deny at once) or from 10 to 86400".to_owned())
    }
}

/// `agentctl tabs` (#1793 agentctl-workspace-cultivation, #2878
/// agentctl-tab-gardening-default-on): list every managed tab with its
/// owner, foreground process, idle time and verdict, rows in canonical order within each
/// workspace (the owner ordering, #2950 agentctl-tab-ordering-policy: lead, coordinators by
/// transitive report count, thread-pinned workers, other workers, unmanaged last).
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
struct TabsArgs {
    #[command(subcommand)]
    command: Option<TabsCommand>,
    /// Name the actions a hygiene pass would take, and take none (the listing itself never changes anything)
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    /// Run one hygiene pass now — canonical tab order (lead, coordinators by transitive report count, thread-pinned workers, other workers, unmanaged last), bare-shell closes under the recorded grace clocks in REGISTRY/tab-hygiene.json — and print what it did, instead of only listing (the scheduled form: install-units --tab-hygiene runs this from a user timer)
    #[arg(long)]
    apply: bool,
}

#[derive(Subcommand)]
enum TabsCommand {
    /// Turn tab gardening on for this registry: print the listing dry run first, refuse changing nothing when it is not safe to act on, then install and start the keeper and verify it gardens
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl tabs enable\n  agentctl --registry ~/project/.agentctl tabs enable --timer\n  agentctl --registry ~/project/.agentctl tabs enable --verify-timeout-seconds 300\n\nThe report (schema agentctl-tabs-enable/v1) carries the dry run under dry_run: the resolved own workspace, census completeness, and every proposed move, rename, close, and viewer creation. Enable refuses, changing nothing, when the own workspace does not resolve, the records census is incomplete, a proposed close fails the close-time re-check rules against the dry-run facts, an opt-out pin (REGISTRY/tab-hygiene.pin) exists, or the other runner (keeper versus timer) is already active; the refusal names the reason and the next command. Exactly one runner gardens a registry, at boot too: enabling one runner while the other is stopped but still systemd-enabled or listed in restore.json units disables that other runner and removes it from restore.json units before starting the new one, so the switch never leaves both to start at boot (a keeper serving another registry is never disabled). Otherwise it writes the units (as install-units does), sets the tab_hygiene duty on, records the runner in restore.json units, runs daemon-reload, enables and starts the keeper agent-watch.service (or, with --timer, the per-registry timer pair and one first pass), and waits bounded for a fresh watch health file naming tab_hygiene true (or an active timer and its first completed pass), then prints the unit name and the command showing gardening state (agentctl tabs check). A verification failure leaves the units installed, reports verification_failed, and exits 1; it never claims success. Re-running on an enabled registry prints the dry run and the current state and changes nothing. Exit 0 when gardening is on and verified, 1 on a refusal or a verification failure."
    )]
    Enable(TabsEnable),
    /// Record the opt-out: write REGISTRY/tab-hygiene.pin with --reason, set the tab_hygiene duty off, and disable the timer when it is the runner. The keeper keeps its other duties and honours the pin
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl tabs disable --reason \"manual tab layout for the demo\"\n\nThe pin file's trimmed contents are the reason, as with turnover pins; an empty reason is refused. While the pin exists, hygiene passes are report-only, status reports pinned-off with the reason, team verify reports the tab-hygiene check held, and tabs enable refuses and names the pin. Removing the pin is a deliberate file deletion by the operator; then tabs enable turns gardening back on. Prints schema agentctl-tabs-disable/v1. Exit 0 when the opt-out is recorded, 1 when refused or a step failed (the report names what was written)."
    )]
    Disable(TabsDisable),
    /// Prove read-only whether every tab invariant holds: runner alive, coordinator first, canonical order, no stray bare shells or orphan tabs past proof, no dead viewer. Safe for CI, a tick, or a script on a live team
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl tabs check\n  agentctl --registry ~/project/.agentctl tabs check --json\n\nThe check writes nothing: no Herdr move, close, rename, or typing; no registry, health, or grace-clock write; no send; no unit change. Each broken invariant prints one violation row with evidence and fix: hygiene-daemon-dead, coordinator-tab-not-first, tab-order-drift, stray-bare-shells, orphan-tabs, dead-viewer. A pinned-off registry reports held rows for runner and duty state and still evaluates the live-tab rows. The runner is the keeper agent-watch.service, the per-registry tab-hygiene timer, or, where neither gardens (including a host without systemd), a long-running agentctl watch under any supervisor proven by REGISTRY/tab-hygiene-foreground.json: its pid alive with the recorded start ticks, this boot, a pass within max(900 s, three intervals); a stopped or stale one is hygiene-daemon-dead, and a live one beside an active keeper or timer is the both-runners problem. A state that cannot be proven (records incomplete, own workspace unresolved, Herdr unreachable, a viewer pane unprobed, no socket order, or a bridge holding a deregistration journal, whose target and bindings are unchecked) prints an unproven row; unproven is not clean. --json prints schema agentctl-tabs-check/v1 (ok, violations, held, unproven, unchecked_bridges, own_workspace, runner, checked_at, version) with the same rows as the text form. A designation_problem is reported in both forms but is no violation or unproven row by itself, and a protected coordinator's stale tail is a held stale-tail-protected row, so the exit rests only on drift automation may act on plus unproven rows. Exit 0 when no violation and no unproven row exists, 1 when a violation is proven (a proven violation wins over unproven rows), 2 when the check cannot prove the workspace clean."
    )]
    Check(TabsCheck),
}

#[derive(Args)]
struct TabsEnable {
    /// Install the per-registry tab-hygiene timer pair instead of the watch keeper, for a registry that runs no watch daemon (default: the keeper agent-watch.service)
    #[arg(long)]
    timer: bool,
    /// Directory to write the units into (default: $XDG_CONFIG_HOME/systemd/user, else ~/.config/systemd/user)
    #[arg(long, value_name = "DIR")]
    dest: Option<PathBuf>,
    /// Replace unit files whose contents differ (default: refuse and name them, as install-units does); never a unit whose one direct ExecStart names another registry, or a file that could not be read
    #[arg(long)]
    force: bool,
    /// Seconds to wait for verification evidence — a fresh watch health file naming tab_hygiene true, or the timer's first completed pass — from 0 (check once) to 3600 (default: 120)
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    verify_timeout_seconds: u64,
    /// Directory holding the watch health.json to verify against (default: $XDG_STATE_HOME/agentctl/watch, else ~/.local/state/agentctl/watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct TabsDisable {
    /// Why tab gardening is off, recorded in REGISTRY/tab-hygiene.pin and repeated by status and team verify; an empty reason is refused
    #[arg(long, value_name = "TEXT")]
    reason: String,
    /// Directory holding the watch health.json the reported state reads (default: $XDG_STATE_HOME/agentctl/watch, else ~/.local/state/agentctl/watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct TabsCheck {
    /// Print schema agentctl-tabs-check/v1 as JSON instead of text rows (the rows are the same)
    #[arg(long)]
    json: bool,
    /// Directory holding the watch health.json runner detection reads (default: $XDG_STATE_HOME/agentctl/watch, else ~/.local/state/agentctl/watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
}

#[derive(Args)]
struct Watch {
    /// Seconds between passes, from 10 to 3600 (default: 60)
    #[arg(long, default_value = "60", value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    interval: u64,
    /// Run one pass, print it as JSON, and exit
    #[arg(long)]
    once: bool,
    /// Report only: start, restart, reset-failed, and remount nothing, and send no alert
    #[arg(long)]
    check_only: bool,
    /// Directory for health.json and pass-progress.json (default: $XDG_STATE_HOME/agentctl/watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// The agent watcher's state directory, where this watch's drains write pacing reminders and telemetry for its digest; name it when watch-agents runs with a custom --state-dir (default: $XDG_STATE_HOME/agentctl/agent-watch)
    #[arg(long, value_name = "DIR")]
    agent_watch_state_dir: Option<PathBuf>,
    /// Minutes a queued prompt may stay pending before the pass reports it as stale, naming the agent and the age (default: queue_stale_seconds in the registry's settings.json, else 10 minutes)
    #[arg(long, value_name = "MINUTES", value_parser = clap::value_parser!(u16).range(1..=1440))]
    queue_stale_minutes: Option<u16>,
    /// Override one watch duty for this run, repeatable: NAME=on|off with NAME one of notify, status_requests, tab_hygiene, unit_repair, herdr, slot_images, restore_check, queue_drain (default: config, else all on). An unknown name is refused. Example: --duty unit_repair=off runs hygiene and notices without ever restarting an owner-managed bridge unit
    #[arg(long = "duty", value_name = "NAME=on|off", value_parser = duty_override)]
    duties: Vec<String>,
}

fn duty_override(value: &str) -> std::result::Result<String, String> {
    crate::restore::parse_duty_override(value)
        .map(|_| value.to_owned())
        .map_err(|error| error.to_string())
}

#[derive(Args)]
struct WatchAgents {
    /// Registered name of the coordinator that receives notices about agents with no reachable manager, and is not itself watched (default: the registry's designated coordinator, else coordinator). A notice about an agent goes to the nearest reachable agent up its managed_by chain instead
    #[arg(long, value_name = "NAME")]
    coordinator: Option<String>,
    /// Seconds between passes, from 10 to 3600 (default: 60)
    #[arg(long, default_value = "60", value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    interval: u64,
    /// Run one pass, print it as JSON, and exit
    #[arg(long)]
    once: bool,
    /// Report only: send no notice to the coordinator, and run no `agent-teams pump` (each pass otherwise pumps this host's agent-teams outbox at most every 10 minutes while it holds deferred messages)
    #[arg(long)]
    check_only: bool,
    /// Minutes an approval or permission prompt may hold before it is reported, from 0 to 1440 (default: 0, the pass or quick check that first sees it); a blocked agent's notice bypasses --min-notice-interval once per agent per window
    #[arg(long, default_value = "0", value_parser = clap::value_parser!(u64).range(0..=1440), value_name = "MINUTES")]
    approval_minutes: u64,
    /// Seconds between quick checks for a blocked agent (an approval or permission prompt, or a guardrail refusal) between full passes, from 0 to 3600 (default: 60; 0, or a value not below --interval, turns them off). A quick check reads only each watched agent's visible rows; idle, stall and every other condition wait for the full pass
    #[arg(long, default_value = "60", value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    blocked_check_seconds: u64,
    /// Minutes an agent may sit idle without a verdict, with an unchanged screen, before it is reported, from 1 to 1440 (default: 5); an idle agent whose screen shows work running (Claude Code's `esc to interrupt`, or a count of background shells or agents) is held to --stall-minutes instead
    #[arg(long, default_value = "5", value_parser = watch_minutes, value_name = "MINUTES")]
    idle_minutes: u64,
    /// Seconds an agent may sit idle with a verdict in its last reply, with an unchanged screen, before it is due as child-done, from 0 to 3600 (default: 0, the pass that first sees it); a DONE: finish rides its recipient's digest under --min-notice-interval, and a BLOCKED: verdict bypasses it when that exact marker is configured
    #[arg(long, default_value = "0", value_parser = clap::value_parser!(u64).range(0..=3600), value_name = "SECONDS")]
    child_done_seconds: u64,
    /// Minutes a working agent, or an idle one whose screen shows work running, may show no new output before it is reported stalled, from 1 to 1440 (default: 30)
    #[arg(long, default_value = "30", value_parser = watch_minutes, value_name = "MINUTES")]
    stall_minutes: u64,
    /// Minutes a running record's harness may be unreachable before it is reported dead, from 1 to 1440 (default: 5)
    #[arg(long, default_value = "5", value_parser = watch_minutes, value_name = "MINUTES")]
    dead_minutes: u64,
    /// Line prefix that counts as a verdict; repeatable, and replaces the defaults (default: DONE: and BLOCKED:); a verdict is urgent only when the exact marker BLOCKED: is in the set and opens it, never by free text after another marker
    #[arg(long = "done-marker", value_name = "PREFIX")]
    done_markers: Vec<String>,
    /// Minimum seconds between two routine digests to one recipient, finishes and status-file requests included, from 0 to 86400 (default: 600; 0 batches per pass, and an existing unit that pins 300 keeps 300); the first routine notice after a quiet period goes in that pass, and a blocked agent, a BLOCKED: verdict, a dead agent, or a red alert bypasses the interval with the pending routine lines and resets it
    #[arg(long, default_value = "600", value_parser = clap::value_parser!(u64).range(0..=86400), value_name = "SECONDS")]
    min_notice_interval: u64,
    /// Directory for agent-watch-state.json, agent-watch.json, pass-progress.json and digest-ledger/<UTC day>.jsonl, a best-effort record of digest sends and unsent notices withdrawn, not at-least-once (keys, due times and flags only, day files older than 90 days removed; a ledger that cannot be written blocks no digest; the user guide names the crash holes) (default: $XDG_STATE_HOME/agentctl/agent-watch)
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Minutes a sender may wait for an agent's lifecycle lock before the coordinator is told, from 0 to 1440 (default: 10; 0 turns the check off). Every managed send holds that lock until its delivery is confirmed, so messages to a busy agent wait in turn; the notice names the holder and the waiters, is sent once per jam, and waits at watcher lock rank
    #[arg(long, default_value = "10", value_parser = clap::value_parser!(u64).range(0..=1440), value_name = "MINUTES")]
    delivery_wait_minutes: u64,
    /// Minutes a chat-bridge (owner) request may wait undelivered in a registered agent's queue before the coordinator is told, from 0 to 1440 (default: 5; 0 turns the check off). The notice names the agent, how many of the owner's requests wait and for how long, and the reason the last attempt gave (such as a draft agentctl did not type in the agent's editor); a request that waits only because its agent is working does not count; it waits at watcher lock rank, names the time it was written (ET) and the oldest held request's age, and repeats with a backoff until the requests are delivered: after 1, 3, 6 and 12 times this interval, then every 36 times (restarting when the kind of reason changes), each repeat first withdrawing the previous copy if it is still unread (and none queued while a copy is being typed), so at most one waits anywhere. It is never queued to the agent whose queue holds the requests, nor to any agent whose own owner requests are stuck: it goes to the coordinator, else the first --notice-fallback, else it is logged and one owner alarm is raised for the episode (--owner-alarm-bridge); a delivered episode withdraws its notice
    #[arg(long, default_value = "5", value_parser = clap::value_parser!(u64).range(0..=1440), value_name = "MINUTES")]
    owner_stuck_minutes: u64,
    /// Minutes a turn may run with input queued behind it (in the harness's own queue, such as Codex's queued follow-up inputs, which Codex submits only when the turn ends, or in agentctl's queue) before it is reported as turn-queued, from 1 to 10080 (default: 120). The turn's age is the harness's turn timer, else how long the watcher has seen the agent working
    #[arg(long, default_value = "120", value_parser = turn_minutes, value_name = "MINUTES")]
    turn_minutes: u64,
    /// Obsolete and ignored: auto-delivery now applies to every agent unless named with --no-auto-deliver (see --auto-deliver-after); accepted so existing units still start; repeatable (default: none)
    #[arg(long = "auto-deliver", value_name = "NAME")]
    auto_deliver: Vec<String>,
    /// Minutes a working agent with input queued for it must show no progress before the watcher interrupts its turn (Escape) and delivers the input, from 0 to 10080 (default: 60; 0 turns auto-delivery off). It acts only when all hold: input is queued (in the harness's queue or agentctl's); no progress on at least --auto-deliver-checks consecutive passes spanning these minutes (screen unchanged with the turn timer and queued input masked, no CPU or I/O under its tools, nothing new in its transcript); its tools could be sampled from /proc; no approval prompt and no draft in its input box; not named with --no-auto-deliver; not auto-interrupted within these minutes. Each interrupt is a one-line auto-interrupt notice to the coordinator saying why
    #[arg(long, default_value = "60", value_parser = clap::value_parser!(u64).range(0..=10080), value_name = "MINUTES")]
    auto_deliver_after: u64,
    /// Consecutive passes without progress that --auto-deliver-after also requires, from 1 to 100 (default: 2)
    #[arg(long, default_value = "2", value_parser = clap::value_parser!(u64).range(1..101), value_name = "N")]
    auto_deliver_checks: u64,
    /// Minutes without progress that replace --auto-deliver-after when queued input is marked urgent (the word "urgent" in its first line), from 0 to 10080 (default: 15; 0 gives urgent input no shorter wait)
    #[arg(long, default_value = "15", value_parser = clap::value_parser!(u64).range(0..=10080), value_name = "MINUTES")]
    auto_deliver_urgent_after: u64,
    /// Agent never auto-interrupted; repeatable (default: none)
    #[arg(long = "no-auto-deliver", value_name = "NAME")]
    no_auto_deliver: Vec<String>,
    /// Minutes a tool call that set no timeout, and that its harness does not bound, may run before it is reported as untimed-tool, read from the harness's own transcript (Claude Code's session JSONL, Codex's rollout, Muse's journal), from 1 to 10080 (default: 60)
    #[arg(long, default_value = "60", value_parser = turn_minutes, value_name = "MINUTES")]
    untimed_tool_minutes: u64,
    /// Agent whose model-capacity/API-rate-limit failures may be retried after 60, 120 and 240 seconds (maximum three attempts per episode); repeatable, default none. Never answers approval prompts or retries quota/safety refusals. An uncertain submission stops automatic retries
    #[arg(long = "auto-recover", value_name = "NAME")]
    auto_recover: Vec<String>,
    /// How many times in a row the same tool command, or in how many separate attempts the same error line, must show on screen to count as a loop, from 2 to 100 (default: 3)
    #[arg(long, default_value = "3", value_parser = clap::value_parser!(u64).range(2..=100), value_name = "N")]
    loop_repeats: u64,
    /// Minutes a loop or a retry banner may hold before it is reported, from 1 to 1440 (default: 10)
    #[arg(long, default_value = "10", value_parser = watch_minutes, value_name = "MINUTES")]
    loop_minutes: u64,
    /// A step runner's per-step profile CSV (columns step and elapsed_s) recording how long each gate step takes; a step running past the p95 of at least 5 recorded runs is reported as over-expected; repeatable (default: none, no step is judged against history)
    #[arg(long = "step-history", value_name = "CSV")]
    step_history: Vec<PathBuf>,
    /// Seconds one pass may spend checking agents, from 10 to 3600 (default: 120). Agents still unchecked when it runs out are listed under "unchecked" in the report (and on standard error), the pass is not ok, and their episodes neither advance nor end; each Herdr call is also limited to 30 s. The budget bounds checking only: the serial queue drain after it has per-agent deadlines and no global bound, so a pass can run well past it
    #[arg(long, default_value = "120", value_parser = clap::value_parser!(u64).range(10..=3600), value_name = "SECONDS")]
    pass_budget_seconds: u64,
    /// Say on standard error what each pass checks: every agent's status and how long its check took, and the pass's totals
    #[arg(long)]
    verbose: bool,
    /// Minutes a queued prompt may stay pending before the pass reports it as stale, naming the agent and the age, and before each registered sender of such a prompt is told once that it is still pending; every pass drains the queues first (default: queue_stale_seconds in the registry's settings.json, else 10 minutes). A stale queue held by a refusal that typed nothing (an unreadable composer, a refused recipient check, a draft in the editor, an unknown pane status; not a working agent) is escalated once per hold: the coordinator is told, or, when the held queue is the coordinator's own, each local agent with a message held there and the first --notice-fallback (with no fallback, one owner alarm is raised instead)
    #[arg(long, value_name = "MINUTES", value_parser = clap::value_parser!(u16).range(1..=1440))]
    queue_stale_minutes: Option<u16>,
    /// Agent told about the coordinator's own queue or composer, which a notice never waits in; repeatable, tried in order, skipping any agent whose own queue is stuck (default: none). Such a notice (owner requests stuck in the coordinator's queue, a delivery jam, a held queue, a draft in its editor) otherwise goes to no agent: it is logged and one owner alarm is raised (--owner-alarm-bridge)
    #[arg(long = "notice-fallback", value_name = "NAME")]
    notice_fallback: Vec<String>,
    /// Treat this agent as standing for this watcher, as `agentctl set NAME --standing` does for every watcher: no idle-without-verdict notice, every other notice as before; repeatable (default: only agents whose record says standing)
    #[arg(long = "standing", value_name = "NAME")]
    standing: Vec<String>,
    /// Agent woken with hourly health-sweep findings (#3100); default off. Notify only: the sweep never stops, restarts or designates anyone, and one wake per finding fingerprint per six hours
    #[arg(long = "health-monitor", value_name = "NAME")]
    health_monitor: Option<String>,
    /// Profile for automatic turnover of a rechecked-dead coordinator (#3100); default off. The watcher smoke-picks a working Muse model, stops the dead coordinator, starts a fresh same-name replacement with a handoff brief, designates it, and allows one turnover per agent per six hours
    #[arg(long = "health-turnover", value_name = "PROFILE")]
    health_turnover: Option<String>,
    /// Chat bridge state directory whose outbound helper posts the watcher's owner alarm, one per episode, to the bridge's first channel when no agent can be told (default: none; the alarm is then only logged)
    #[arg(long, value_name = "DIR")]
    owner_alarm_bridge: Option<PathBuf>,
    /// Minutes owner work may be held in a discovered bridge's state before the bridge-down alert (#3059), from 0 to 1440 (default: 5; 0 means no age bound, never off). Every full pass checks this registry's discovered bridges, even when the agent probe failed: a proved missing target alerts at once, stopped and empty included, because new provider work may never be admitted; non-busy pending or submitting work alerts at this bound and busy or never-tried work at the later of 10 minutes and twice it, all threads, uncertain and settled work never; an attributable state that cannot be read alerts as could-not-check. Target truth is record state, as binding health, with no pane, cloud, Herdr or provider probe for pane, headless, cloud or unknown-harness targets, so chat health may say DOWN sooner. Not-running with no old work, a stopped runner with a standing target, a dead pane, no harness, a stalled loop, a full store, provider gaps, reply backlog and binding anomalies alert only as old work, in chat health, or in watch. One deduped episode per bridge, backoff after 1, 3, 6 and 12 bases then every 36 (base the later of this bound and 5 minutes), to a proved-live coordinator, --notice-fallback or --health-monitor in order, else one --owner-alarm-bridge alarm, else a logged failing report tried again in 5 minutes; chat alarm ack --bridge-down silences speech, never truth. Scope damage no one watcher owns fails the report and pages nobody. One watch-agents per registry must run; a bridge in neither bridges/ nor the index is invisible, index off leaves bridges/ only, and two watchers on one registry in two state directories can each tell it once. Latency is the bound plus --interval plus the pass work before the check, whose serial queue drain has no global bound, so there is no hard promise. Rust only
    #[arg(long, default_value = "5", value_parser = clap::value_parser!(u64).range(0..=1440), value_name = "MINUTES")]
    bridge_undelivered_minutes: u64,
    /// Seconds for bridge state reads alone (#3059), from 1 to 600 (default: 20), outside --pass-budget-seconds, which keeps meaning agent checking only. Reads are serial, deferred bridges first then sorted id rotated past a cut pass; the first bridge is always attempted, one read may overrun, a busy lock is deferred, and deferred or unchecked rows advance and end nothing and fail the pass. Discovery is bounded by its 256 caps and its time is in the reported elapsed time
    #[arg(long, default_value = "20", value_parser = clap::value_parser!(u64).range(1..601), value_name = "SECONDS")]
    bridge_check_budget_seconds: u64,
    /// Turn the bridge-down check off for this run (#3059, default: on). It reads nothing, settings included, reports status off, and fails nothing. The fast switch is "bridge_alerts": false in REGISTRY/settings.json, reread every pass; "bridge_alerts_opt_out": ["<bridge_id or bridges/ entry name>"] in the same file opts one bridge out, an unknown word is listed, and an unusable value leaves the check on with no opt-outs and config_error true. Queue zero, --owner-alarm-after off, outbound off, index off, --check-only and --once keep their one meanings; --check-only reports due bridge rows and writes no episode file
    #[arg(long)]
    no_bridge_alerts: bool,
}

#[derive(Args)]
struct Health {
    /// Run the blank-working check: an agent whose OSC title reports it working while its terminal grid stays blank (see the long help)
    #[arg(long)]
    blank_working: bool,
    /// Minutes an agent may stay blank while its OSC title reports it working before the coordinator is told, from 0 to 1440 (default: 5; 0 tells on the first blank pass)
    #[arg(
        long,
        default_value_t = crate::blank_working::DEFAULT_MINUTES,
        value_parser = clap::value_parser!(u64).range(0..=1440),
        value_name = "MINUTES"
    )]
    blank_working_minutes: u64,
    /// Registered name of the coordinator that receives the alert (default: the registry's designated coordinator, else coordinator); the coordinator itself is never checked
    #[arg(long, value_name = "NAME")]
    coordinator: Option<String>,
    /// Report only: queue no alert (episode state still advances, so a later real pass alerts on the same episode)
    #[arg(long)]
    check_only: bool,
}

#[derive(Args)]
struct Hold {
    /// Agent that waits to land (1-32 lowercase letters, digits, and hyphens); required unless --list
    #[arg(value_name = "NAME", required_unless_present = "list")]
    name: Option<String>,
    /// Agent whose finish releases NAME; required to record a hold
    #[arg(long, value_name = "OTHER", required_unless_present_any = ["list", "release"], conflicts_with_all = ["list", "release"])]
    after: Option<String>,
    /// Free text repeated in the release notice, such as what NAME is ready to land (default: empty)
    #[arg(long, value_name = "TEXT", default_value = "", requires = "after")]
    note: String,
    /// Drop NAME's hold, released or not, instead of recording one
    #[arg(long, conflicts_with = "list")]
    release: bool,
    /// Print the landing queue and change nothing
    #[arg(long, conflicts_with = "name")]
    list: bool,
}

#[derive(Args)]
struct Progress {
    /// Registered agent name (1-32 lowercase letters, digits, and hyphens)
    name: String,
    /// A file the agent updates; a relative path is read from the agent's working directory
    #[arg(long, value_name = "PATH", conflicts_with_all = ["command", "clear"])]
    file: Option<PathBuf>,
    /// Count only the lines of --file that contain this text, such as a counter's label (default: the whole file)
    #[arg(long, value_name = "TEXT", requires = "file")]
    matching: Option<String>,
    /// A shell command whose standard output is the metric, run with sh -c in the agent's working directory
    #[arg(
        long = "command",
        id = "command",
        value_name = "COMMAND",
        conflicts_with = "clear"
    )]
    shell: Option<String>,
    /// Hours the metric may stay unchanged while the agent works before the coordinator is told, greater than 0 (default: 4)
    #[arg(long, default_value = "4", value_parser = positive_hours, value_name = "HOURS")]
    hours: f64,
    /// Remove the declaration
    #[arg(long)]
    clear: bool,
}

#[derive(Args)]
struct Promote {
    /// Registered agent name (1-32 lowercase letters, digits, and hyphens)
    name: String,
    /// Require this exact record generation: raw token or its sha256:<12 hex> marker as printed by default
    #[arg(long, value_name = "TOKEN")]
    expected_token: Option<String>,
}

#[derive(Args)]
struct Revive {
    /// Registered name to recover; required unless --all
    #[arg(
        value_name = "NAME",
        required_unless_present = "all",
        conflicts_with = "all"
    )]
    name: Option<String>,
    /// Inspect every registered generation and continue through independent recovery refusals
    #[arg(long, conflicts_with_all = ["name", "expected_token"])]
    all: bool,
    /// Print safe recovery plans without changing records, tabs, queues, or lock files
    #[arg(long)]
    dry_run: bool,
    /// Require this exact old generation: raw token or its sha256:<12 hex> marker as printed by default; applies only to a named revive
    #[arg(long, requires = "name", value_name = "TOKEN")]
    expected_token: Option<String>,
    /// Start a fresh conversation instead of resuming the recorded one (Claude Code only: agentctl chooses the new session ID); for an agent whose conversation is lost or no longer wanted. Applies only to a named revive
    #[arg(long, requires = "name", conflicts_with = "dry_run")]
    fresh: bool,
    /// Revive a record that `stop` archived: restore the newest archived generation, then revive it. Applies only to a named revive
    #[arg(long, requires = "name")]
    archived: bool,
    /// Mark an interrupted revive's candidate failed even when agentctl cannot prove it dead, then launch again; refused while a harness process runs for the candidate. A candidate proved dead (its pane gone, or holding only an idle shell) is abandoned without this flag. The attempt is kept under REGISTRY/.revives/.abandoned/ with the evidence. Applies only to a named revive
    #[arg(long, requires = "name", conflicts_with_all = ["archived", "fresh"])]
    abandon_candidate: bool,
    /// Relaunch from the launch profile's current definition (argv, environment, model, reasoning effort), keeping the conversation, queue and token; for a profile edited since the agent started. A plain revive already rebuilds this way (#1928); this flag additionally rewrites the recorded launch first and reports the changed fields. Refused when the profile now names another harness or mode. Applies only to a named revive
    #[arg(long, requires = "name", conflicts_with_all = ["dry_run", "archived", "abandon_candidate"])]
    refresh_profile: bool,
    /// Startup-readiness deadline in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
}

#[derive(Args)]
struct Restart {
    /// Registered name to restart; required unless --team
    #[arg(
        value_name = "NAME",
        required_unless_present = "team",
        conflicts_with = "team"
    )]
    name: Option<String>,
    /// Restart every agent managed by the caller (AGENTCTL_AGENT, else the designated coordinator), workers first, never the caller
    #[arg(long)]
    team: bool,
    /// Wait until the agent finishes its turn and is idle with nothing queued, instead of refusing
    #[arg(long)]
    when_idle: bool,
    /// Stop the background items Muse's panel lists at the moment of exit (running shells, watching monitors, live sub-agents, and unrecognised non-finished rows, named in the restart report and re-arm notice; the consent covers whatever is listed then, which --when-idle may reach long after the flag was given, not only the items seen when it was) and accept Claude's exit-dialog stop-tasks choice (only when the agent confirms the listed tasks are stale) (#2838)
    #[arg(long)]
    stop_background_tasks: bool,
    /// Discard the harness's queued UI inputs that the exit would drop without replay (only when the human or coordinator confirms each is stale; what was discarded is recorded in the restart journal and report) (#2045)
    #[arg(long)]
    discard_queued_input: bool,
    /// Relaunch from the launch profile's current definition (argv, environment, model, reasoning effort), keeping the conversation, queue and token. A plain restart already rebuilds this way through its revive (#1928); this flag additionally rewrites the recorded launch before the harness exits. Checked before the harness exits; refused when the profile now names another harness or mode
    #[arg(long, conflicts_with = "team")]
    refresh_profile: bool,
    /// Switch this pane to PROFILE's harness in place (#3090): distinct local interactive Muse, Claude, Codex or agy panes keep their name, pane, tab, queue, slot and chat bindings, and the target starts a fresh conversation with a handoff. The exact --expected-token is required, --dry-run only prints the plan, and --when-idle, --discard-queued-input and --stop-background-tasks mean what they mean for a restart
    #[arg(long, value_name = "PROFILE", conflicts_with_all = ["team", "refresh_profile"], requires = "expected_token")]
    switch_profile: Option<String>,
    /// Print the harness-switch plan without exiting or changing anything (default: perform the restart)
    #[arg(long, requires = "switch_profile")]
    dry_run: bool,
    /// Require this exact record generation for a harness-switch plan: raw token or its sha256 marker
    #[arg(long, value_name = "TOKEN", requires = "switch_profile")]
    expected_token: Option<String>,
    /// How long --when-idle may wait in seconds, greater than 0 and at most 3600 (default: 3600)
    #[arg(long, default_value = "3600", value_name = "SECONDS")]
    wait_idle: f64,
    /// Startup-readiness deadline in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
}

#[derive(Args)]
struct Replace {
    /// Registered name of the finished lane to give a new task
    #[arg(value_name = "NAME")]
    name: String,
    #[command(flatten)]
    prompt: Prompt,
    /// A handoff you already have, put between the preamble and the brief. Without it the old conversation is discarded, which is the point of a new task
    #[arg(long, value_name = "PATH")]
    handoff_file: Option<PathBuf>,
    /// Local interactive profile for the fresh session, the same harness or another. Without it the recorded profile and per-agent overrides stay, rebuilt as the profile stands now
    #[arg(long, value_name = "PROFILE")]
    profile: Option<String>,
    /// Model for the fresh session, recorded as its override
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    /// Reasoning effort for the fresh session (alias: --reasoning-effort); validated against its harness, and ultra refuses when the launch doesn't carry its gate
    #[arg(long, alias = "reasoning-effort", value_name = "LEVEL")]
    effort: Option<String>,
    /// What the lane is for now (default: the brief's first meaningful line)
    #[arg(long, value_name = "TEXT")]
    purpose: Option<String>,
    /// Set prompts queued for the old task aside untyped in cancelled/, with the reason recorded. Without this or --finish-pending-first, a replace refuses while any prompt waits and lists them
    #[arg(long, conflicts_with = "finish_pending_first")]
    cancel_pending: bool,
    /// Let the old session drain its own queue before it ends, so those prompts go to the context they were written for and never to the new one
    #[arg(long)]
    finish_pending_first: bool,
    /// Wait for the running turn to end instead of refusing a lane that isn't idle
    #[arg(long, conflicts_with = "force")]
    when_idle: bool,
    /// Interrupt a running turn, stop its background items and discard its queued UI input, all recorded. An approval prompt or a composer draft still refuses, and prompts in agentctl's queue still need --cancel-pending or --finish-pending-first
    #[arg(long)]
    force: bool,
    /// Stop the background items the panel lists at the moment of exit, as a restart's flag does
    #[arg(long)]
    stop_background_tasks: bool,
    /// Discard the harness's queued UI inputs that the exit would drop without replay, recorded in the journal
    #[arg(long)]
    discard_queued_input: bool,
    /// The new lane's name, with the harness prefix its fresh session deserves. Unrelated work should always pass one; a lane holding a slot recycles it under the new name, so --keep-checkout can't join a slotted rename
    #[arg(long = "name", value_name = "NEW")]
    new_name: Option<String>,
    /// Carry active chat bindings to the new name inside the rename journal, as a rename's flag does
    #[arg(long, conflicts_with = "end_bindings", requires = "new_name")]
    move_bindings: bool,
    /// End active chat bindings with the rename, which is usually right for unrelated work
    #[arg(long, requires = "new_name")]
    end_bindings: bool,
    /// Keep chat channel and thread bindings, children and the coordinator designation routing to the fresh session. Deleting and starting new wouldn't, so this deviation is opt-in
    #[arg(long)]
    keep_bindings: bool,
    /// Keep the checkout as it is. By default a slotted lane's slot is recycled through wrkslots: cruft archived, caches kept, a fresh branch at the landed ref
    #[arg(long)]
    keep_checkout: bool,
    /// The new task's slug, for the slot and its default branch
    #[arg(long, value_name = "SLUG")]
    task: Option<String>,
    /// Base ref for one repository, as REPO=REF (default: its recorded landed ref)
    #[arg(long, value_name = "REPO=REF")]
    base: Vec<String>,
    /// Branch for one repository, as REPO=BRANCH
    #[arg(long, value_name = "REPO=BRANCH")]
    branch: Vec<String>,
    /// You inspected the pane after a quarantined or lost brief, so an interrupted replace's journal may close
    #[arg(long)]
    brief_inspected: bool,
    /// Print what would survive, what the fresh session would launch as, and what still waits for the old task, changing nothing
    #[arg(long)]
    dry_run: bool,
    /// Require this exact record generation: raw token or its sha256 marker (default: the generation the command reads, bound in its journal)
    #[arg(long, value_name = "TOKEN")]
    expected_token: Option<String>,
    /// Stable caller-supplied ID for the brief (default: derived from the fresh session, so a rerun queues nothing twice)
    #[arg(long, value_name = "ID")]
    message_id: Option<String>,
    /// How long --when-idle or --finish-pending-first may wait in seconds, greater than 0 and at most 3600 (default: 3600)
    #[arg(long, default_value = "3600", value_parser = wait_idle_seconds, value_name = "SECONDS")]
    wait_idle: f64,
    /// Startup-readiness deadline in seconds, greater than 0 and at most 300 (default: 30)
    #[arg(long, default_value = "30", value_parser = startup_seconds, value_name = "SECONDS")]
    startup_timeout: f64,
}

#[derive(Args)]
struct Shutdown {
    /// How long each agent may take to become idle in seconds (default: 600)
    #[arg(long, default_value = "600", value_name = "SECONDS")]
    wait: f64,
}

#[derive(Args)]
struct Rename {
    #[command(flatten)]
    agent: Named,
    /// New registered name (lowercase letters, digits, hyphens)
    #[arg(value_name = "NEW")]
    new_name: String,
    /// Keep the old name as an alias of the new one for this long (for example 14d, 48h, 30m); without it the old name stops resolving at once
    #[arg(long = "keep-alias", value_name = "DURATION")]
    keep_alias: Option<String>,
    /// Carry the agent's active chat bindings to the new name, posting an [agentctl chat bridge] notice in each thread (default: refuse the rename while any active binding exists)
    #[arg(long = "move-bindings", conflicts_with = "end_bindings")]
    move_bindings: bool,
    /// End the agent's active chat bindings with the rename, posting an [agentctl chat bridge] notice in each thread (default: refuse the rename while any active binding exists)
    #[arg(long = "end-bindings")]
    end_bindings: bool,
    /// A bridge state directory to scan for bindings, in addition to the bridges registered for discovery (repeatable; default: discovered bridges only, with undiscovered ones reported as unchecked)
    #[arg(long = "bridge-state", value_name = "DIR", value_parser = bridge_state_path)]
    bridge_state: Vec<PathBuf>,
}

#[derive(Args)]
struct Alias {
    #[command(subcommand)]
    command: AliasCommand,
}

#[derive(Subcommand)]
enum AliasCommand {
    /// List the live rename aliases as JSON (expired ones are removed)
    List,
    /// Remove one alias now; the old name is unknown afterwards
    Rm(Named),
}

#[derive(Args)]
struct Anchor {
    #[command(flatten)]
    agent: Named,
    /// Replace anchors that no longer match (the pane may hold another program; inspect it first)
    #[arg(long)]
    replace: bool,
    /// Native conversation id to record in the launch spec when Herdr reports none; a Claude agent anchoring itself can pass "$CLAUDE_CODE_SESSION_ID". Refused if it contradicts Herdr's report. Default: Herdr's report, then the conversation the harness command line selects
    #[arg(long = "session-id", value_name = "ID")]
    session_id: Option<String>,
    /// Explicitly rebind the record to a NEW conversation in its live pane (requires --replace --session-id NEW): the foreground process must be the recorded harness in the recorded cwd running the recorded argv apart from its resume tail
    #[arg(long)]
    new_conversation: bool,
    /// With --new-conversation: keep the prompts queued for the old conversation and deliver them to the new one. Without this or --cancel-pending, the rebind refuses while any prompt waits and lists them with their age
    #[arg(long, requires = "new_conversation", conflicts_with = "cancel_pending")]
    deliver_pending: bool,
    /// With --new-conversation: cancel the prompts queued for the old conversation, untyped (each lands in the queue's cancelled/)
    #[arg(long, requires = "new_conversation")]
    cancel_pending: bool,
}

#[derive(Args)]
struct RedactArgs {
    #[command(flatten)]
    agent: Named,
    /// Literal string to rewrite to [redacted] inside JSON string values. WARNING: it is visible in argv, process listings and shell history — prefer --literal-file
    #[arg(long, value_name = "STRING", conflicts_with_all = ["literal_file", "literal_stdin"])]
    literal: Option<String>,
    /// Read the literal from a file (one trailing newline is stripped); keeps it out of argv
    #[arg(long, value_name = "FILE", conflicts_with = "literal_stdin")]
    literal_file: Option<std::path::PathBuf>,
    /// Read the literal from standard input (one trailing newline is stripped)
    #[arg(long)]
    literal_stdin: bool,
    /// Also rewrite the agent's archived records' processed queues and events
    #[arg(long)]
    include_archived: bool,
    /// List the files and match counts without writing anything
    #[arg(long)]
    dry_run: bool,
    /// Do not back up touched files first (backups contain the literal; retention is yours to manage)
    #[arg(long)]
    no_backup: bool,
}

#[derive(Args)]
struct Doctor {
    /// Restore the tab label and Herdr agent name of owned agents whose every other anchor still matches
    #[arg(long)]
    repair_labels: bool,
    /// Record the native session of live Muse and Codex lanes that lack one, observed from the process each record pins (never guessed among several)
    #[arg(long)]
    repair_native_sessions: bool,
    /// Report archived records that kept no native session, matched by cwd and lifetime from the full Claude, Codex, and Muse stores (heads only) or a session the record already names; inference, not proof; writes nothing and shows only a truncated session fingerprint
    #[arg(long, conflicts_with_all = ["repair_labels", "repair_native_sessions"])]
    archived_native_sessions: bool,
    /// Report as --archived-native-sessions and fill only appliable exactly-one matches into the existing native_session field (explicit registry write; stale-registration, turn-runner, and pending-revive rows stay report-only)
    #[arg(long, conflicts_with_all = ["repair_labels", "repair_native_sessions"])]
    archived_native_sessions_apply: bool,
    /// Report as --archived-native-sessions, showing full session ids instead of truncated fingerprints
    #[arg(long, conflicts_with_all = ["repair_labels", "repair_native_sessions"])]
    show_full_session_ids: bool,
    /// Print one JSON document carrying "schema": "agentctl-doctor/v1", or
    /// "agentctl-doctor-archived-native-sessions/v1" for the archived-session report (the
    /// default is the same document without that field, and a registry that isn't clean still
    /// exits 1; a failure then prints an agentctl-error/v1 document on standard output beside
    /// the message on standard error)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct MigrateLayout {
    /// Move the agents and delete the old lock files (default: only report what would happen)
    #[arg(long)]
    apply: bool,
    /// Seconds to wait for a busy agent or registry lock before leaving that agent where it is (default: 10)
    #[arg(long, value_name = "SECONDS", default_value_t = 10.0, value_parser = seconds)]
    wait: f64,
}

#[derive(Args)]
struct RetireStaleRegistration {
    #[command(flatten)]
    agent: Named,
    /// Exact current registration generation: raw token or its sha256:<12 hex> marker as printed by default
    #[arg(long)]
    expected_token: String,
    /// SHA-256 of the raw agent.json bytes
    #[arg(long)]
    expected_record_sha256: String,
    /// SHA-256 of the inspected incomplete revive journal (default: refuse a pending revive)
    #[arg(long)]
    expected_revive_sha256: Option<String>,
    /// Live candidate pane to preserve when retiring an incomplete revive
    #[arg(long, requires = "replacement_session")]
    replacement_pane: Option<String>,
    /// Independently observed native session in --replacement-pane
    #[arg(long, requires = "replacement_pane")]
    replacement_session: Option<String>,
    /// Show a checked plan without archiving metadata
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct Stop {
    #[command(flatten)]
    agent: Named,
    /// Require this exact current registry generation (raw token or its sha256:<12 hex> marker as printed by default); mandatory for dead managed, adopted, or headless turn-runner recovery
    #[arg(long, value_name = "TOKEN")]
    expected_token: Option<String>,
    /// Recover an identity-less dead adopted row without changing its pane; requires --expected-token and --expected-record-sha256
    #[arg(long)]
    recover_legacy_adoption: bool,
    /// Archive a running adopted record whose pinned harness is dead, without querying Herdr; requires --expected-token and --expected-record-sha256
    #[arg(long, conflicts_with = "recover_legacy_adoption")]
    retire_dead_adoption: bool,
    /// Archive a running, stopping, or launch-failed native record whose Herdr agent is gone, without closing anything; requires --expected-token and --expected-record-sha256
    #[arg(long, conflicts_with_all = ["recover_legacy_adoption", "retire_dead_adoption"])]
    retire_dead_native: bool,
    /// Exact lowercase 64-hex SHA-256 of raw agent.json bytes; valid only with a record recovery flag
    #[arg(long, value_name = "SHA256")]
    expected_record_sha256: Option<String>,
    /// Agentcloud agents only: close the tab and archive the record WITHOUT halting or archiving
    /// the agentcloud session (use when the session no longer exists or was retired elsewhere)
    #[arg(long)]
    skip_cloud_halt: bool,
    /// Hand this registry's coordinator designation over to NEW, but only once the whole stop with these options is judged able to run (a wrong --expected-token or record digest, a blocked wrapper, a live orphan harness or a standing archive leaves the designation where it was, on the dead-record paths too); it then stays on NEW even if the stop fails on something that races it, such as a live pane's identity. Required when stopping the live designated coordinator, so team delivery keeps a live target (#721 agent-teams-coordinator-handover)
    #[arg(long, value_name = "NEW")]
    handover_to: Option<String>,
    /// Stop the live designated coordinator without handing over (prints a warning; inter-team delivery to this registry loses its target until a new coordinator is designated). Not needed when its harness is gone or on the dead-record retirement and recovery paths (--retire-dead-adoption, --retire-dead-native and the adoption-recovery flag), which warn the same way
    #[arg(long)]
    force_coordinator: bool,
    /// Discard the harness's queued UI inputs that closing the pane would drop without replay (only when the human or coordinator confirms each is stale; what was discarded is recorded in the stop report) (#2045)
    #[arg(long)]
    discard_queued_input: bool,
    /// Retire the harness and its recorded pane or wrapper while keeping its wrkslots slot untouched, awaiting a coordinator decision: wrkslots is not consulted at all (no slot-blockers judgement, no removal), so a handed-off, released, dirty, or successor-held slot does not refuse the stop; every agentctl identity, sibling-pane, and queued-input guard still applies, there is no idle check (a working lane can be closed and its undelivered prompts are stranded-cancelled as in any stop), and later wrkslots removal judges the slot by its own rules (records holding a slot only, interactive or headless) (#3000, #3328)
    #[arg(long)]
    keep_slot: bool,
}

#[derive(Args)]
struct KillPid {
    /// The single process to signal
    #[arg(value_name = "PID")]
    pid: u64,
    /// Text the process's command line (argv joined with spaces) must contain; record it from /proc/PID/cmdline before you need it
    #[arg(long, value_name = "TEXT", required = true)]
    expect_cmdline: String,
    /// The process start time in clock ticks, field 22 of /proc/PID/stat; a mismatch means the PID was reused and the kill is refused
    #[arg(long, value_name = "TIME", required = true)]
    expect_start: u64,
    /// Signal to send: TERM, KILL, INT, HUP, QUIT, USR1, USR2 or CONT
    #[arg(long, value_name = "NAME", default_value = "TERM")]
    signal: String,
}

#[derive(Args)]
struct Delivery {
    /// Seconds to wait for a submit-safe state (0 probes immediately)
    #[arg(long, default_value = "900", value_parser = seconds)]
    ready_timeout: f64,
    /// Positive seconds to wait for evidence that a submitted prompt started work
    #[arg(long, default_value = "30", value_parser = positive_seconds)]
    working_timeout: f64,
    /// Maximum known-safe submission attempts per message
    #[arg(long, default_value = "3", value_parser = clap::value_parser!(u64).range(1..=1_000_000))]
    max_attempts: u64,
    /// Also type into a Claude Code pane that is working (native, or behind a root slot relay), and let Claude Code queue the prompt behind its current turn (default: off, which waits for idle or done up to --ready-timeout). The composer must be empty first and the submission verified; a prompt Claude Code never accepts is taken back out and stays pending. Codex and Muse ordinary follow-ups are delivered while working by default (Muse: pasted into its empty editor, where Enter steers the running turn, proved by the new user turn; a prompt Muse never takes is taken back out and stays pending); unsupported harnesses still wait, and a --raw-slash command is always idle-gated (on send the two flags conflict)
    #[arg(long)]
    deliver_while_working: bool,
}
impl Delivery {
    fn options(&self) -> DrainOptions {
        DrainOptions {
            ready_timeout: Duration::from_secs_f64(self.ready_timeout),
            working_timeout: Duration::from_secs_f64(self.working_timeout),
            max_attempts: self.max_attempts,
            deliver_while_working: self.deliver_while_working,
            ..DrainOptions::default()
        }
    }
}

#[derive(Args)]
struct AttachSelf {
    #[command(flatten)]
    agent: Named,
    /// Directory recorded for the session; with no workspace configured, its base name labels the Herdr workspace
    #[arg(long, default_value = ".", value_name = "DIR")]
    cwd: PathBuf,
    /// Existing Herdr workspace ID; default: configured project workspace, else HERDR_WORKSPACE_ID, else the workspace labelled with the --cwd base name; an explicit ID must match configured policy
    #[arg(long, value_name = "ID")]
    workspace_id: Option<String>,
    /// Seconds to wait for the viewer to become the tab's foreground process, greater than zero and at most 300
    #[arg(long, default_value = "30", value_parser = startup_seconds)]
    startup_timeout: f64,
    /// Also designate the registered session as this registry's coordinator
    #[arg(long)]
    as_coordinator: bool,
}

#[derive(Args)]
struct Start {
    #[command(flatten)]
    agent: Named,
    /// Working directory for the new harness
    #[arg(long, default_value = ".", value_name = "DIR")]
    cwd: PathBuf,
    /// Owner-configured profile from CWD/.agentctl/profiles.json, or, when CWD has none, from the
    /// profiles.json beside a registry named .agentctl (so a worktree outside the project uses the
    /// project's profiles). Can combine with --resume for local interactive Claude, Codex, or
    /// Muse; other explicit launch settings conflict. The top-level required_env key of
    /// profiles.json names, per harness, variables that must be present and nonempty at launch
    /// (a profile's own required_env list adds more); any launch missing one is refused, naming
    /// the variable and a profile that sets it
    #[arg(long)]
    profile: Option<String>,
    /// Execution mode; headless workers require an installation with the worker extension
    #[arg(long, value_parser = ["interactive", "headless"])]
    mode: Option<String>,
    /// Terminal host for the new record: herdr or tmux; when given it also selects that terminal backend for this start (default: the backend selected by --term-backend, environment, or profile config)
    #[arg(long, value_parser = ["herdr", "tmux"])]
    backend: Option<String>,
    /// Herdr harness kind; Codex, Claude, and Muse have model presets; agentcloud creates an agentcloud session viewed through agentterm
    #[arg(long)]
    harness: Option<String>,
    /// agentcloud only: session driver passed to agentcloudctl create --harness (default: server default)
    #[arg(long, value_name = "KIND", value_parser = ["native", "claude-code", "codex", "muse-code", "pi"])]
    cloud_harness: Option<String>,
    /// agentcloud only: provision a fresh node for the session; the orchestrator holds its lease while the session is live and releases it once idle
    #[arg(long)]
    provision: bool,
    /// agentcloud only: envspec the provisioned node is reserved from, which decides its checkout; requires --provision
    #[arg(long, value_name = "NAME", requires = "provision")]
    envspec: Option<String>,
    /// One-line description of what the agent is for, recorded in its record at start and shown by status, list, !who and the console (default: the slot's recorded purpose, else the brief's first meaningful line); agentcloud with --provision also uses it as the provisioned node's roster label
    #[arg(long, value_name = "TEXT")]
    purpose: Option<String>,
    /// agentcloud only: absolute session working directory on the node (default: server default); may contain {cwd}, {name}, {host}, or {fqdn}
    #[arg(long, value_name = "PATH")]
    cloud_workspace: Option<String>,
    /// agentcloud only: bind this existing node at creation; conflicts with --provision; may contain {host} or {fqdn} (example: --node-id '{fqdn}')
    #[arg(long, value_name = "ID", conflicts_with = "provision")]
    node_id: Option<String>,
    /// agentcloud only: session title (default: NAME); {name} is the agent name, {host} the local host's first label, {fqdn} its full name, {cwd} the agent's directory (example: --cloud-title '{name}-{host}')
    #[arg(long, value_name = "TEMPLATE")]
    cloud_title: Option<String>,
    /// Model identifier passed unchanged to the Codex or Claude harness
    #[arg(long)]
    model: Option<String>,
    /// Structured harness reasoning effort (alias: --effort); per-harness levels — Claude Code: low, medium, high, xhigh, max; Muse: none, minimal, low, medium, high, xhigh, max, ultra; Codex: minimal, low, medium, high, xhigh, max, ultra (default: the profile's reasoning_effort, else the harness default)
    #[arg(long, alias = "effort")]
    reasoning_effort: Option<String>,
    /// Owner-declared off-limits path to mask for this agent; repeatable. Recorded on the agent record and winning over its launch profile's masked_paths on every launch; the harness and its whole process tree run inside a namespace where each path reads as an empty read-only directory, and a launch whose mask cannot be set up is refused (default: the profile's masked_paths, else no masking)
    #[arg(long = "masked-paths", value_name = "PATH")]
    masked_paths: Vec<String>,
    /// Existing native conversation ID for local interactive Claude, Codex, or Muse; can combine
    /// with --profile (example: --profile reviewer --resume CONVERSATION_ID)
    #[arg(long, value_name = "SESSION")]
    resume: Option<String>,
    /// Extra literal harness argument; repeat or use --harness-arg=--flag
    #[arg(long = "harness-arg", value_name = "ARG")]
    harness_args: Vec<String>,
    /// Headless Muse only: transport recorded for the agent — serve (one persistent `muse serve` MSP host; default) or exec (one `muse exec` per prompt); never switched at runtime
    #[arg(long, value_name = "serve|exec")]
    transport: Option<String>,
    /// Set a literal KEY=VALUE variable in the created interactive Herdr tab; repeatable and omitted from status. A PATH set here is reordered by the pane shell's startup files (and replaced by tmux); give a team tool directory with the top-level launch_env key of profiles.json instead, which every interactive start and revive types into the pane after those files have run
    #[arg(long = "env", value_name = "KEY=VALUE", value_parser = environment_value)]
    environment: Vec<String>,
    /// Initial prompt to deliver after startup; conflicts with --file
    #[arg(long, conflicts_with = "file", value_name = "TEXT")]
    brief: Option<String>,
    /// UTF-8 file containing the initial prompt; conflicts with --brief
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
    /// Existing Herdr workspace ID; default: configured project workspace, else HERDR_WORKSPACE_ID, else the workspace of the caller's own agentcloud session registered by attach-self, else shared subagents; an explicit ID must match configured policy
    #[arg(long, value_name = "ID")]
    workspace_id: Option<String>,
    /// Box the agent to this wrkslots agent slot (plain-worktree, image-backed, or Eden), with per-slot slice limits and, except with cgroup isolation, a confined file-system view; the agent's cwd is the slot directory, or an Eden slot's mount (its alias with --slot-checkout-alias). An interactive pane's shell is replaced by the line `wrkslots shell-command SLOT` prints before the harness starts. A headless lane (#3328) boxes only the wrapper's harness child, through `wrkslots run`, because the wrapper needs the queue, control socket and event log the box binds read-only; the slot lives in the record, so the unit, console, restore, revive and turnover all re-enter it, and each spawned harness binds as the slot's owner. A headless start also records which profile file governs the lane and refuses one inside the slot or its landing directory, and the lane carries a wrapper schema an older agentctl refuses rather than runs unboxed, so refresh the units before starting slotted lanes. A manager only the starting shell supplied is recorded on the lane, a configured one isn't, and a relaunch keeps a proved unit's environment and harness pin rather than a timer's. Wrkslots supplies the slot type from its record, and a validate slot refuses by name with the routes that stand, because a lane bound to one couldn't finish its lifecycle. Root isolation refuses an Eden slot and a headless lane. Needs a wrkslots executable: AGENTCTL_WRKSLOTS_BIN, profiles.json "wrkslots", or the team folder's bin/wrkslots (PATH is never consulted, so the variable needs a path with a slash in it; a relative one is judged from where the command stands, after any -C, rather than in the project directory the manager runs in)
    #[arg(long, value_name = "SLOT")]
    slot: Option<String>,
    /// With --slot: userns = limits plus the file-system view in a user namespace; root = the same view built through sudo -n, for harness launchers that need a setuid step (interactive claude, codex and muse only: the boxed harness runs behind sudo's terminal relay, so agentctl launches it itself and reads its state from Herdr's screen rules; prompts go through screen verification for claude and codex, while a relayed muse can't receive send yet, and goals are unavailable); cgroup = limits only. A headless lane refuses root, since sudo would stay the wrapper's child with the harness below a monitor, and headless claude refuses userns too, since its binary can't enter one — cgroup is its form, while muse gets the full view through its runtime (default: the project's configuration.sandbox.isolation, else userns)
    #[arg(long, value_name = "MODE", value_parser = ["userns", "cgroup", "root"], requires = "slot")]
    slot_isolation: Option<String>,
    /// With --slot: wrkslots project root (default: the nearest .wrkslots.yml root holding the slot, discovered upward from the slot directory; the slot directory itself is refused)
    #[arg(long, value_name = "DIR", requires = "slot")]
    slot_project: Option<PathBuf>,
    /// With --slot on an Eden slot: bind its checkout at this existing empty host directory inside the box, and work there (userns only; cgroup has no file-system view and works at the mount, and a /tmp alias isn't supported for a lane). Recorded, so revive, restart and restore replay it
    #[arg(long, value_name = "DIR", requires = "slot")]
    slot_checkout_alias: Option<PathBuf>,
    /// Interactive only (a headless start refuses it by name): run the agent as a (sub)coordinator in a wrkslots coordinator box (`wrkslots shell-command --box`): the same limits and file-system view as --slot, but with no slot, starting in --cwd, with every slot, the wrkslots registry, the slots' Git directories, and the agentctl registry in --cwd writable (or the whole project root with --box-writable project), so it can create slots and launch its own subagents into them. Interactive subagents it launches start outside its box, because Herdr starts their panes, and box themselves into their own slot. A headless slotted lane reaches the same place only through its systemd user unit: nothing can leave a mount view from inside it, so a detached wrapper, a wrapper run by hand and a takeover holder all refuse by name inside one and point at the unit. Conflicts with --slot. Needs a wrkslots executable: AGENTCTL_WRKSLOTS_BIN, profiles.json "wrkslots", or the team folder's bin/wrkslots (PATH is never consulted)
    #[arg(long, conflicts_with = "slot")]
    project_box: bool,
    /// With --project-box: worktrees = the managed worktrees directory and the slots' Git directories; project = the whole project root (default: the project's configuration.sandbox.coordinator_writable, else worktrees)
    #[arg(long, value_name = "SCOPE", value_parser = ["worktrees", "project"], requires = "project_box")]
    box_writable: Option<String>,
    /// With --project-box: userns, root, or cgroup, as for --slot-isolation; root supports claude, codex and muse only, and a relayed muse can't receive send yet (default: the project's configuration.sandbox.isolation, else userns)
    #[arg(long, value_name = "MODE", value_parser = ["userns", "cgroup", "root"], requires = "project_box")]
    box_isolation: Option<String>,
    /// With --project-box: wrkslots project root (default: --cwd, searched upward for .wrkslots.yml)
    #[arg(long, value_name = "DIR", requires = "project_box")]
    box_project: Option<PathBuf>,
    /// With --project-box: box name, which names its slice and its persistent private $HOME layer (default: the agent name)
    #[arg(long, value_name = "NAME", requires = "project_box")]
    box_name: Option<String>,
    /// Record no created_by or managed_by edge naming the calling agent (default: record them when the caller is a registered agent of this registry; a profile's "record_edges": false does the same)
    #[arg(long, conflicts_with = "managed_by")]
    no_edges: bool,
    /// Record this registered agent as managed_by, with proof assigned, as `agentctl manage NAME --by MANAGER` would; created_by still records only a caller proved by process ancestry, and the result warns (managed_by_warning) when ancestry disagrees or proves no caller. An unauthenticated environment name is never proof. Conflicts with --no-edges, and wins over a profile's "record_edges": false (default: the ancestry-proved caller, when one can be proved)
    #[arg(long, value_name = "MANAGER")]
    managed_by: Option<String>,
    /// Start a sub-coordinator that takes these comma-separated reports (A,B,C): at least two counted live effective direct reports of the new agent's effective manager, validated as `delegate` validates before launch, with both managers inside direct_report_cap after the move, so a coordinator already over the cap can create the exit. Requires --file: the brief file's content identifies the roster message and its path is named in the finishing delegate command if the move fails, and the roster message does not repeat the start brief. A launch failure moves nothing (default: the plain cap applies)
    #[arg(long, value_name = "A,B,C")]
    takes_reports: Option<String>,
    /// Record the agent as pinned, a persistent lane (default: the profile's "pinned", else unpinned) (#917 chat-bang-commands)
    #[arg(long)]
    pinned: bool,
    /// Seconds to wait for harness startup, greater than zero and at most 300; also bounds the wait for the new tab's shell when Herdr refuses the launch as agent_pane_busy. When Herdr's own wait for a Codex harness times out, agentctl keeps checking the pane for an idle composer for up to the same time again (at most 15 seconds more); a start that still fails reports Herdr's agent kind and status, whether the name was applied, and the last screen rows
    #[arg(long, default_value = "30", value_parser = startup_seconds)]
    startup_timeout: f64,
    /// With --mode headless: register the agent without starting its wrapper, for a supervisor
    /// that runs `agentctl run-headless NAME` (see install-units --headless)
    #[arg(long)]
    no_launch: bool,
    /// With --mode headless: launch the wrapper as a detached setsid process instead of
    /// under its own systemd user unit (the default; the unit is never parented to Herdr). A slotted lane refuses this from inside a mount view, as a wrapper run by hand there does, since nothing can leave a user namespace from inside it
    #[arg(long)]
    detached: bool,
    #[command(flatten)]
    delivery: Delivery,
}

#[derive(Args)]
struct Profiles {
    /// Project directory containing .agentctl/profiles.json; when it has none, the profiles.json
    /// beside a registry named .agentctl is listed
    #[arg(long, default_value = ".", value_name = "DIR")]
    cwd: PathBuf,
    /// Print one JSON document carrying "schema": "agentctl-profiles-listing/v1" (the default
    /// is the same document without that field; a failure then prints an agentctl-error/v1
    /// document on standard output beside the message on standard error)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Skill {
    #[command(subcommand)]
    command: SkillCommand,
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Install for Codex, Claude, and Muse
    Install(SkillInstall),
}

#[derive(Args)]
struct SkillInstall {
    /// Target harness; repeat; omission installs all supported harnesses
    #[arg(long, value_parser = ["codex", "claude", "muse", "agy", "pi"])]
    harness: Vec<String>,
    /// Replace divergent regular content; symlinks are always refused
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct Adopt {
    /// New local registry name to register the existing agent under (1-32 lowercase letters, digits, and hyphens, starting with a letter); adoption renames nothing in the backend
    name: String,
    /// Exact live pane containing the agent, in the selected backend's spelling (required)
    #[arg(long, value_name = "ID")]
    pane: String,
    /// Expected live workspace (tmux session) label; a mismatch is refused (required)
    #[arg(long, value_name = "LABEL")]
    workspace: String,
    /// Expected live agent working directory; compared canonically (required)
    #[arg(long, value_name = "DIR")]
    cwd: PathBuf,
    /// Expected live harness kind, such as codex, claude, or muse; `unknown` adopts any other TUI in best-effort mode, driven by generic screen rules (required)
    #[arg(long, value_name = "KIND")]
    harness: String,
    /// Stable native conversation ID already reported by this exact pane
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Launch profile to attach at adoption: the profile must exist and name the adopted harness kind, or adoption is refused. `bind-profile` attaches one later instead
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
    /// Record no managed_by edge naming the calling agent (default: the adopting agent manages the adopted one, when it is a registered agent of this registry)
    #[arg(long)]
    no_edges: bool,
    /// Also designate the adopted agent as this registry's coordinator
    #[arg(long)]
    as_coordinator: bool,
}

#[derive(Args)]
struct Prompt {
    /// Prompt text; use --file for a multiline or large prompt. An interactive agent takes at most 120 KiB, the sender header included (one Herdr call carries the whole prompt); over 16 KiB, send warns that harnesses show the paste collapsed
    #[arg(conflicts_with = "file")]
    text: Option<String>,
    /// UTF-8 file containing prompt text
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
}
impl Prompt {
    fn read(&self) -> Result<Option<String>, String> {
        let text = self.file.as_ref().map_or_else(
            || Ok(self.text.clone()),
            |path| {
                fs::read_to_string(path)
                    .map(Some)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))
            },
        )?;
        if text.as_deref().is_some_and(|text| text.trim().is_empty()) {
            return Err("instruction must not be empty".to_owned());
        }
        Ok(text)
    }

    fn read_bounded(&self, maximum: usize, label: &str) -> Result<Option<String>, String> {
        let text = match self.file.as_ref() {
            Some(path) => {
                let file = fs::File::open(path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
                let limit = u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1);
                let mut bytes = Vec::with_capacity(maximum.saturating_add(1));
                file.take(limit)
                    .read_to_end(&mut bytes)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
                if bytes.len() > maximum {
                    return Err(format!("{label} exceeds {maximum} UTF-8 bytes"));
                }
                Some(
                    String::from_utf8(bytes)
                        .map_err(|_| format!("{} does not contain valid UTF-8", path.display()))?,
                )
            }
            None => self.text.clone(),
        };
        if text.as_deref().is_some_and(|text| text.trim().is_empty()) {
            return Err(format!("{label} must not be empty"));
        }
        if text.as_ref().is_some_and(|text| text.len() > maximum) {
            return Err(format!("{label} exceeds {maximum} UTF-8 bytes"));
        }
        Ok(text)
    }
}

/// Resolved `send` recipients (#1904): (target, extra sender-header fields, per-target message ID).
type SendTargets = Vec<(String, Vec<(String, String)>, Option<String>)>;

#[derive(Args)]
struct Send {
    /// Registered agent name (1-32 lowercase letters, digits, and hyphens); with --to-manager or --to-children this positional is the prompt text instead, and no recipient is named
    #[arg(value_name = "NAME")]
    name: Option<String>,
    /// Send to the calling agent's recorded manager (managed_by), proved by process ancestry as `agentctl manage` proves its caller; with no manager, to the designated coordinator, said so in the delivered header (#1904 agentctl-send-to-manager-and-children)
    #[arg(long)]
    to_manager: bool,
    /// Send one copy to each live agent whose managed_by is the proved calling agent; the result summary names who got it (#1904)
    #[arg(long, conflicts_with = "to_manager")]
    to_children: bool,
    #[command(flatten)]
    prompt: Prompt,
    /// Stable caller-supplied ID; an ID already present in any delivery state is refused
    #[arg(long, value_name = "ID")]
    message_id: Option<String>,
    /// Model override for a headless turn (requires an installation with the worker extension)
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    /// Seconds after which no drain types the prompt; an expired prompt is set aside in the queue's cancelled/ untyped. The prompt goes to the queue's inbox.v2/, which older agentctl binaries and the other edition never type (default: no expiry; interactive agents only)
    #[arg(long, value_name = "SECONDS", value_parser = positive_seconds, conflicts_with = "urgent")]
    ttl: Option<f64>,
    /// Key naming what this prompt is the latest word on, within the target's queue: queueing it sets aside every still-pending prompt with the same key untyped (kept in cancelled/ as superseded, named in the output's superseded list), so only the newest copy of a periodic notice is typed. The prompt goes to inbox.v2/ like --ttl (default: no key; interactive and headless agents only)
    #[arg(long, value_name = "KEY", conflicts_with = "urgent")]
    supersede_key: Option<String>,
    /// Deliver now: type the prompt even while the agent works, wait up to --boundary-wait for its harness to take it at a tool boundary, and if it is still queued, interrupt the turn (Escape) and submit the queued input (Enter), so nobody drives those keys by hand. Codex holds follow-ups until its turn ends, Claude Code until a tool boundary, and Muse steers the running turn at once. The JSON gains an `urgent` object saying whether a turn was interrupted (default: off; interactive agents only)
    #[arg(long)]
    urgent: bool,
    /// Seconds --urgent waits for the harness to take the prompt before it interrupts the turn (default: 60)
    #[arg(long, default_value = "60", value_parser = seconds, value_name = "SECONDS", requires = "urgent")]
    boundary_wait: f64,
    /// Hard wall-clock limit in seconds for the whole send, counted from its start: waits for the agent's lock, the queue and pane locks, and readiness all end by then, and a send that has not typed its prompt gives up with exit 75, leaving the prompt pending (safe to retry) and every lock released. A prompt being typed is finished first (bounded by --working-timeout). Interactive agents only (default: send_deadline_seconds in the registry's settings.json, else 600)
    #[arg(long, value_name = "SECONDS", value_parser = positive_seconds)]
    deadline: Option<f64>,
    /// Queue the prompt and return at once with outcome pending, without waiting for the agent's pane: for messages that must never block on a mid-turn agent, such as a coordinator's or a restore's. The prompt is durable in the queue; the running `agentctl watch` types it on its next pass (at once when idle, at the next tool boundary for a working Muse or Claude Code agent), as does any later send or `agentctl drain`. The JSON names the recipient (`agent`, `pane`) and `receipt`, the `agentctl receipt NAME ID` command that says where the prompt ended; the running watch-agents tells a registered sender once if it is filed failed. Interactive agents only (headless and cloud sends already return once journaled)
    #[arg(long, conflicts_with_all = ["urgent", "deadline"])]
    queue_only: bool,
    /// Pacing tier for the watcher drain: an update waits 45 seconds after the recipient last took a prompt, a blocker 15 and needs --pacing-reason; owner directives proved by bridge or console provenance never wait, and no flag claims that standing. Spacing delays rather than coalesces, and a synchronous send is not paced. Interactive agents only
    #[arg(long, value_parser = ["update", "blocker"])]
    tier: Option<String>,
    /// Why a blocker is time-sensitive
    #[arg(long, requires = "tier")]
    pacing_reason: Option<String>,
    /// Deliver the prompt as one harness slash command, bare, with no sender header (#2838 agentctl-model-failure-idle): the text must trim to a single slash line (a --file trailing newline is fine; anything else is refused and queues nothing), and the sender must be positively proved — the designated coordinator, a manager of the target at any depth, or an agent with a live direct report (live is the record's lifecycle, running or starting), proved by process ancestry or the host relay, or the owner at a console terminal. The environment and the text never prove anyone, and a proved agent without that standing is refused rather than falling through to the owner. A Muse, Claude Code or Codex pane only (headless, cloud, agy, unknown-harness and root-slot-relay targets are refused before anything is queued); delivery is idle-gated and proved taken by a new harness answer row (an error, unknown-command or intermediate row counts, so delivered never means the command succeeded or completed; the row is recorded as slash_answer), the delivering drain's --working-timeout (default 30 seconds) bounds the typing and answer wait except a /goal with an argument, which keeps the goal flow's fixed wait, and a command that proves nothing is filed possibly-submitted and never typed again. The provenance (sender, proof, and a proved agent's token) is recorded on the queue document. --ttl, --supersede-key, --message-id, --queue-only and --deadline still apply; every target is authorized before any copy is queued and again inside its delivery lock as each copy is sent (an ambiguous caller or an unreadable registry record refuses; authorization is at enqueue only, so a queued command is not reauthorized when a drain types it), and --to-manager/--to-children resolve as usual but carry no header fields (default: off, which delivers slash-shaped text as attributed ordinary text under the sender header)
    #[arg(long, conflicts_with_all = ["urgent", "deliver_while_working"])]
    raw_slash: bool,
    #[command(flatten)]
    delivery: Delivery,
}
#[derive(Args)]
struct Drain {
    #[command(flatten)]
    agent: Named,
    /// Hard wall-clock limit in seconds for the drain, counted from its start: it starts no further prompt after it, waits for locks and readiness end by then, and the prompts not typed stay pending (exit 75); a prompt being typed is not interrupted (default: send_deadline_seconds in the registry's settings.json, else 600)
    #[arg(long, value_name = "SECONDS", value_parser = positive_seconds)]
    deadline: Option<f64>,
    /// Seconds to wait for the queue's delivery lock and the host-wide target lock before giving up with exit 75 and nothing typed (default: wait until free)
    #[arg(long, value_name = "SECONDS", value_parser = positive_seconds)]
    lock_timeout: Option<f64>,
    /// Most prompts to type in this drain; the rest stay pending (default: no limit)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_items: Option<u64>,
    #[command(flatten)]
    delivery: Delivery,
}
#[derive(Args)]
struct Failed {
    #[command(subcommand)]
    action: FailedAction,
}

#[derive(Subcommand)]
enum FailedAction {
    /// Show the agent's failed queue entries
    List(Named),
    /// Archive failed entries so they stop appearing in status, requests and digests
    Ack(FailedAck),
}

#[derive(Args)]
struct FailedAck {
    #[command(flatten)]
    agent: Named,
    /// Acknowledge every failed entry for this agent
    #[arg(long)]
    all: bool,
    /// Failed message identifiers to acknowledge
    #[arg(value_name = "MESSAGE_ID")]
    ids: Vec<String>,
}

#[derive(Args)]
struct Queue {
    #[command(subcommand)]
    action: QueueAction,
}

#[derive(Subcommand)]
enum QueueAction {
    /// Move pending entries to cancelled/ so no drain types them
    Retire(QueueRetire),
}

#[derive(Args)]
struct QueueRetire {
    #[command(flatten)]
    agent: Named,
    /// Pending message ID to retire; repeatable
    #[arg(long = "entry", value_name = "MESSAGE_ID")]
    entries: Vec<String>,
    /// Retire every pending entry for this agent
    #[arg(long)]
    all_pending: bool,
    /// Why, recorded in the tombstone and the cancelled item (required unless --dry-run)
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
    /// List what would be retired and move nothing
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct Cancel {
    #[command(flatten)]
    agent: Named,
    /// Queue message ID to cancel
    #[arg(value_name = "MESSAGE_ID")]
    message_id: String,
    /// Why, recorded in the tombstone and in the cancelled item (default: cancelled)
    #[arg(long, default_value = "cancelled", value_name = "TEXT")]
    reason: String,
}
#[derive(Args)]
struct Receipt {
    #[command(flatten)]
    agent: Named,
    /// Queue message ID the send printed (its message_id), or the --message-id it was given
    #[arg(value_name = "MESSAGE_ID")]
    message_id: String,
    /// Print one JSON document carrying "schema": "agentctl-receipt/v1" (the default is the
    /// same document without that field, and the exit status still says how the prompt ended;
    /// a failure then prints an agentctl-error/v1 document on standard output beside the
    /// message on standard error)
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
struct Read {
    #[command(flatten)]
    agent: Named,
    /// Maximum terminal lines to read
    #[arg(long, default_value = "500", value_parser = clap::value_parser!(u32).range(1..=1_000_000))]
    lines: u32,
    /// Output boundary; last reads an agentcloud agent's final reply or a headless transcript; since_turn requires headless transcripts
    #[arg(long, default_value = "tail", value_parser = ["tail", "all", "last", "since_turn"])]
    output: String,
    /// First included headless turn; requires the worker extension and --output since_turn
    #[arg(long, value_name = "NUMBER")]
    since_turn: Option<u64>,
    /// Print one JSON document, {"schema": "agentctl-read/v1", "name": NAME, "output": OUTPUT,
    /// "text": ...}, where the text is what the default prints except that token-shaped strings
    /// in it are masked, as record tokens are in every JSON document — a message id sitting in
    /// pane text has that shape and the document carries no id of its own to protect it, so it
    /// masks too, unless --show-tokens is given (a failure then prints an agentctl-error/v1
    /// document on standard output beside the message on standard error)
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
struct Wait {
    #[command(flatten)]
    agent: Named,
    /// Seconds to wait for readiness (0 probes immediately)
    #[arg(long, default_value = "900", value_parser = seconds)]
    timeout: f64,
}
#[derive(Args)]
struct Goal {
    #[command(flatten)]
    agent: Named,
    #[command(flatten)]
    prompt: Prompt,
    /// JSON argv array for a native Codex goal-reader command
    #[arg(long, value_name = "JSON", value_parser = command_json)]
    goal_command_json: Option<GoalCommand>,
    /// Hard wall-clock limit in seconds for setting the goal, counted from its start: the wait for the agent's lock (held, for example, by a stop, an archive or another send), the queue and pane locks, and readiness all end by then, and a goal still untyped then gives up with exit 75, leaving its prompt pending. A prompt being typed is finished first (bounded by --working-timeout). Interactive agents only (default: send_deadline_seconds in the registry's settings.json, else 600)
    #[arg(long, value_name = "SECONDS", value_parser = positive_seconds)]
    deadline: Option<f64>,
    #[command(flatten)]
    delivery: Delivery,
}
#[derive(Args)]
struct BindSession {
    #[command(flatten)]
    agent: Named,
    /// Native conversation ID verified by the operator
    session: String,
    /// JSON argv array for a native Codex goal-reader command
    #[arg(long, value_name = "JSON", value_parser = command_json)]
    goal_command_json: Option<GoalCommand>,
}

#[derive(Args)]
struct BindProfile {
    #[command(flatten)]
    agent: Named,
    /// Launch profile name to attach: the profile must exist and name this agent's harness kind
    #[arg(long, value_name = "NAME")]
    profile: String,
    /// The record's exact current generation (raw token or its sha256:<12 hex> marker as printed by default); binding refuses unless it still matches
    #[arg(long, value_name = "TOKEN")]
    expected_token: String,
}

#[derive(Args)]
struct Migrate {
    #[command(flatten)]
    agent: Named,
    /// Destination terminal host for the idle turn-runner worker: herdr or tmux (required; no default)
    #[arg(long, required = true, value_parser = ["herdr", "tmux"])]
    backend: String,
    /// Destination execution mode: interactive converts a headless Codex worker to its Herdr TUI and requires --backend herdr (default: retain the current mode)
    #[arg(long, value_parser = ["interactive", "headless"])]
    mode: Option<String>,
}

const DEREGISTER_HELP: &str = r#"Examples:
  agentctl --registry ~/project/.agentctl chat deregister --bridge old-coord
  agentctl --registry ~/project/.agentctl chat deregister --bridge-state /path/STATE --successor-state /path/NEW
  agentctl --registry ~/project/.agentctl chat deregister --apply --bridge-state /path/STATE --archive-to /path/ARCHIVE --expected-bridge-id ID --expected-state DEVICE:INODE --expected-plan-sha256 SHA256 --reason 'replaced'

Silently archive one readable, stopped, discovered bridge on the same
filesystem. Nothing is posted, no owner reply is stored, and no provider,
helper, plugin, terminal backend, service manager, or child process is
contacted. Stop and remove the bridge's unit first; there is no unit proof.
There is no --force and no undo. The destination is the final archive
directory, by default REGISTRY/archive/bridges/BRIDGE-ID. An explicit parent
must already stand private; only absent default archive parents are made.

A dry run creates nothing and proves the whole plan and its SHA-256 digest:
claims, open-work counts with evidence hashes, open requests and planned
queue rows, discovery evidence, restore units, and alert opt-out words.
Apply takes the canonical state, destination, and every pin, re-proves the
plan under the runner lease, exclusive mutation gate, and state lock, then
journals before any queue write. It tombstones only unprotected queue IDs,
renames with no replacement, and removes only the recorded claims. Every
ambiguous queue refuses. Rerun the same apply command to resume a crash;
once the claims are gone there is no watcher row, and `chat status
--bridge-state DESTINATION` is how the archive is seen.

Limits: readable stopped discovered state only, same filesystem, no force
and no undo, and no unit proof. Arbitrary units, scripts, and other
registries are not searched, and this command edits no unit, restore,
or alert settings. The plan names the restore unit names and alert
opt-out words it can see, and a stale opt-out word may be reported
unknown afterwards. A later `chat run` at the old place fails on absent
state, but `init` or `launch` there would make a new bridge, so stop
and remove the bridge's unit first. There is no proof about a same-key
owner out of scope, with the index off, or unregistered, so such an
owner's queue ID can be tombstoned. A window stands between the
ownership scan and a queue write. A tombstone holds only where every
drainer is agentctl 53bcc1a5e or newer, the oldest tombstone-honouring
drainer. An old build does not honour the journal fence and may
re-register or run an archived state if pointed at it, so upgrade every
agentctl and drainer that can touch the registry first. Across
filesystems this refuses with the manual remedy `chat migrate-state`
also prints: stop the bridge, copy the directory with its permissions
(cp -a), and check it with `agentctl chat status --bridge-state NEW`; a
manual copy makes no journal and removes no claim. The Python edition
refuses deregister but honours the journal fence at its state doors.

One JSON report (agentctl-chat-deregister/v1). Exit 0 for a proved dry run
or a complete archive, 1 for a refusal before the journal or a contended
lease or gate, 2 for usage with no JSON, and 75 once a journal stands
incomplete or blocked."#;

#[derive(Args)]
#[command(disable_help_subcommand = true)]
struct Chat {
    #[command(subcommand)]
    command: ChatCommand,
}

#[derive(Subcommand)]
enum ChatCommand {
    /// Print the shortest safe setup for the event-driven chat bridge
    Quickstart,
    /// Print the chat bridge configuration and operations guide
    Userguide,
    /// Validate plugin, target, helper, and config authority, then create state
    #[command(
        after_help = "Example: agentctl chat init --bridge-state DIR --config bridge.json --from OLD-DIR\n\n--from OLD-DIR carries the previous state's event sinks (event-sinks.json and each sink's token file) into the new state, so a bridge re-initialised after its state was moved aside keeps pushing to its sinks; the report lists what was copied and any token the old state did not hold. Without --from nothing is carried."
    )]
    Init(ChatInit),
    /// Inspect durable bridge state without contacting Herdr or a provider
    #[command(
        after_help = "Example:\n  agentctl --registry ~/project/.agentctl chat status --bridge-state ~/.local/state/agentctl/chat\n\nBesides the bridge's own records, delivery_alarm.agent_lock says who holds the bridged agent's\nlifecycle lock in --registry (from /proc/locks) and which senders are waiting for it, longest first,\nand each stalled request that has not reached the agent's queue gets waiting_on, one sentence\nnaming the holder and the waiters. Every managed send holds that lock until its delivery is\nconfirmed, so a request can wait behind other agents' messages; the bridge's own sends wait at\nurgent rank, ahead of watcher waiters and ordinary waiters in either edition once\nregistered on every gate of its set, across a layout migration too (a waiter that\ndeferred 300 s tries anyway, and older or plain flock users stay outside). Each waiter names its rank.\nPass the registry the bridge runs with."
    )]
    Status(ChatState),
    /// Grant explicit senders temporary permission to message the bridge
    #[command(
        after_help = "Examples:\n  agentctl chat grant --bridge-state DIR U0GUEST001 --for 12h --note 'project discussion'\n  agentctl chat grant --bridge-state DIR member@example.org --for 7d\n  agentctl chat grant --bridge-state DIR --all-members --for 30m\n\nEvery grant needs a positive duration. The default configurable maximum is 30 days.\nNames need an outbound helper supporting resolve_sender; raw provider IDs work without it.\n--all-members enumerates every configured channel now, lists each saved ID, and never grants\na wildcard or future members. A running bridge refreshes its sender list after the current\nprovider item or heartbeat; expiry and revocation are checked again for each batch."
    )]
    Grant(ChatGrant),
    /// List permanent owners and active or expired grants, with time remaining
    #[command(
        after_help = "Example: agentctl chat grants --bridge-state DIR\n\nRead-only; never contacts Herdr or the provider. Expired grants stay listed until revoked or\nrenewed. Times in --json are Unix milliseconds and remaining_seconds is zero when expired."
    )]
    Grants(ChatGrants),
    /// Revoke temporary sender grants; permanent owners cannot be removed
    #[command(
        after_help = "Example: agentctl chat revoke --bridge-state DIR U0GUEST001\n\nUse provider IDs or names resolved by the configured helper. Revocation applies to new\nmessages immediately at admission, including on an already open provider subscription."
    )]
    Revoke(ChatRevoke),
    /// Change max_grant_seconds in the existing bridge config without re-initializing it
    #[command(
        after_help = "Example: agentctl chat grant-limit --bridge-state DIR --for 30d\n\nThe default maximum is 30 days. This sets the limit for future grants and renewals; already\nissued grants keep their recorded expiry. The service does not need to restart."
    )]
    GrantLimit(ChatGrantLimit),
    /// Approve one unchanged checkpoint-only gap retry while the service is stopped
    RetryCheckpointGap(ChatRetryGap),
    /// Approve an exact committed-boundary replay, including messages, with the runner stopped
    #[command(
        after_help = "Example: agentctl chat retry-boundary-gap --bridge-state /home/me/chat-state --expected-gap-sha256 <SHA256> --expected-checkpoint-sha256 <SHA256> --expected-configuration-sha256 <SHA256> --keep-cursor <CURSOR> --evidence-file /home/me/private/evidence.json --evidence-sha256 <SHA256>\n\nThis preserves the cursor and unresolved gap. Recovery requires a newer exact provider commit; changed message payloads or a replacement checkpoint are refused."
    )]
    RetryBoundaryGap(ChatRetryGap),
    /// Accept a provider checkpoint in place of a saved boundary whose messages are all stored
    #[command(
        after_help = "Example: agentctl chat accept-checkpoint-boundary --bridge-state /home/me/chat-state --keep-cursor <CURSOR> --expected-checkpoint-sha256 <SHA256> --expected-configuration-sha256 <SHA256>\n\nUse it when `chat status` reports a boundary_mismatch whose offered batch is a checkpoint only: the provider can resume at the saved inclusive cursor only as a checkpoint, while the saved boundary there also carried messages. The command refuses unless the service is stopped, the pins match, the cursor is the current one, no gap is unresolved, the boundary's provider commit is confirmed, and every saved boundary message is a stored request that is acknowledged and was delivered or replied to (or a retired request). It writes one audit under boundary-acceptances/ and removes boundary-mismatch.json; start the service afterwards. The cursor never moves backwards or skips: the provider's checkpoint at this cursor is admitted once and delivery resumes after it."
    )]
    AcceptCheckpointBoundary(ChatAcceptCheckpointBoundary),
    /// Point a running bridge at another agent without restarting it
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat repoint --bridge-state ~/.local/state/agentctl/chat --agent coordinator\n  agentctl --registry ~/project/.agentctl chat repoint --bridge-state DIR --agent coord2 --pane w1:p4\n\nThe target is checked first: it must be registered in --registry, and either be a pane agent whose\npane is alive with a harness Herdr recognizes (in --pane when given), or a headless agent whose\nwrapper answers. The request is then recorded in the state directory's target.json, with who asked\nand when, and the running `chat run` is woken through its .wake.sock; it applies the request\nafter its current pass, without a restart, while its chat subscription stays up. With no service\nrunning, this command applies it itself. Applying it settles every request whose prompt has not\nreached the previous agent: one never queued moves to the new agent; one still waiting in that\nagent's queue (pane or headless) is taken back out and moves too; one the queue already typed\nstays delivered there; one that may have reached it, or whose queue cannot be read, is marked\nuncertain and listed, never typed twice and never dropped. A service applies a waiting request\neven when the previous agent's pane is gone, before each pass and at startup.\nRequests delivered to the previous agent and not answered are listed: that agent can still answer\nthem with `agentctl chat reply`. agent_name in bridge.json is rewritten, so a restart keeps the\nnew target, and a notice is posted in the bridge's first channel.\n\nAny local agent of the same user may run it: the state directory's permissions are the authority.\nPrints one JSON object: request, service_running, service_woken, applied, and outcome (moved,\ndelivered_to_previous, awaiting_reply_from_previous, uncertain, pane_id) and summary once applied.\nExit status: 0 once applied; 1 when the target was refused or a newer repoint superseded this one;\n75 when the running service has not applied it within --wait (the request stays recorded; the\ncommand applies it itself if the service exits during the wait)."
    )]
    Repoint(ChatRepoint),
    /// Say in one line whether a bridge works, then why: service, channels, event stream, target
    /// agent, last activity, stuck or uncertain requests and reply retry loops
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat health --bridge-state ~/.local/state/agentctl/chat\n  agentctl --registry ~/project/.agentctl chat health --bridge-state DIR --json\n\nThe first line is the verdict: `chat health: OK: ...`, DEREGISTERED for a complete archive, or DEGRADED or DOWN followed by every\nproblem found. DOWN: no chat run holds the state (its runner lock, read from /proc/locks), another\nbridge holds one of its channels, the event stream stopped on a gap mixed with other events or a boundary mismatch, or the\ntarget agent is not registered, its pane is not alive, or Herdr detects no harness there.\nDEGRADED: the event stream delivered nothing (no batch, no heartbeat) for --stale-after, the subscription or send path is down,\na provider gap's window is still being reconciled from history (the bridge kept running past it), the owner loop is failing, requests are stalled untyped or have uncertain delivery, a reply was\nretried 20 or more times or will never be sent, a captured reply is unsent after 10 minutes, a\nreply has been paced more than 30 s or a thread's replies look like a loop, or a repoint is not applied yet. STALLED: the service runs but its owner loop has not turned\nfor its --stall-restart-after bound (from owner-loop-alive in the state directory); chat run then stops itself to be restarted. The lines after it give the service\nprocess, each channel's lock holder, the event stream's last item and checkpoint write, the target's pane, harness and\nstatus, the last admitted, delivered and replied times (UTC and age), request counts, each\nuncertain request's reason, each retry loop, and the last repoint. --json prints the whole report\n(schema agentctl-chat-health/v1). The target is looked up in the registry the bridge runs with: its running\nservice's --registry, else the one `chat run` recorded in the bridge index, else --registry; a differing\nregistry is named on its own line, and one that cannot be read turns a missing target into a DEGRADED\nregistry mismatch, never DOWN. A state holding a deregistration journal is judged from that journal alone, with no target, terminal backend, plugin, channel or request probed: a valid complete archive is DEREGISTERED at exit 0, so automation repairs nothing, and an incomplete, corrupt, future or mismatched journal is DOWN at exit 1, naming the stage where one is known. Otherwise it reads the state, /proc/locks, the registry and Herdr; it\nwrites nothing and never contacts the chat provider. Exit status: 0 OK or DEREGISTERED, 3 DEGRADED, 1 DOWN or STALLED."
    )]
    Health(ChatHealth),
    /// Report each request's time from posted to admitted, acknowledged, delivered and first reply,
    /// with percentiles, from the bridge's own records
    #[command(
        after_help = "Examples:\n  agentctl chat latency --bridge-state ~/.local/state/agentctl/chat\n  agentctl chat latency --bridge-state DIR --since 2h\n  agentctl chat latency --bridge-state DIR --since 2026-10-29T12:00:00Z --json\n\nStages, for each request the bridge retains: posted (the provider's message time) -> admitted\n(stored as a request); admitted -> acknowledged (the first reaction confirmed added); admitted ->\ndelivered (the prompt verified typed, or a headless model started it: when the second reaction is\nqueued); delivered -> first reply sent; and posted -> first reply sent. Ingestion is labelled per\npath (#1313): a terminal target's ingestion is admitted -> delivered (typed), while a headless\ntarget's splits as admitted -> accepted (its queue accepted the prompt) and accepted -> turn\nstart (the queue wait, as accepted -> delivered); records from before accepted was recorded,\nand terminal requests, leave those two stages out, never zero. Chat providers such as\nSlack record no time on a reaction, so these come from the bridge's records; a request that has\nnot reached a stage is left out of that stage. The table gives the count, p50, p90, p99 and max\nin seconds (nearest rank), then the newest --last requests. --json prints one document (schema\nagentctl-chat-latency/v1) with every request and times in Unix milliseconds. Read-only; never\ncontacts Herdr or the provider.\n\nStamps (#897): at delivery each request records what it was delivered to: target agent, launch\nprofile, harness, model, effort, adapter, role and protocol, from the agent record, its profile in\nprofiles.json (whose optional role and protocol keys say what the record cannot) and the registry's\ncoordinator designation; a value no source gives is `unknown`. Where the target's transcript is\nfollowed, the first reply is split into thinking (delivered -> first tool call) and tools (first\ntool call -> first reply); elsewhere the split is unavailable. --by groups the folded day summaries\nby any of profile (model, effort and adapter), model, effort, adapter, harness, launch-profile,\nrole, protocol and coordinator, comma-separated. Jams: the bridge records a jam window in\nlatency-jams.jsonl when errors said a delivery was blocked (a stranded paste or draft, the pane's\nlock, a held or paused queue, a refusal retried, a target down) for 5 minutes or more, never for an\nagent that was only busy; `chat jam` records one by hand. --exclude-jams leaves out requests\nadmitted inside one (for --by, those folded as jammed). The service writes last week's export to\nlatency-exports/<ISO week>.json and prunes latency stats, stamped rows (latency-records/) and\njams after 90 days; request records are never pruned by it. --export writes last week's export now."
    )]
    Latency(ChatLatency),
    /// Record a period in which the bridge could not deliver (a jam), so `chat latency
    /// --exclude-jams` leaves out the requests admitted in it
    #[command(
        after_help = "Examples:\n  agentctl chat jam --bridge-state DIR --start 2026-11-03T20:06:00-05:00 --end 2026-11-04T10:21:00-05:00 --cause composer-blocked --note \"stranded composer, #825\"\n  agentctl chat jam --bridge-state DIR --start 45m --cause bridge-restart\n\nThe window is appended to latency-jams.jsonl in the bridge state (source `operator`) beside the\nwindows the bridge records itself. Requests folded into day summaries before the window was\nrecorded keep their summary; the request listing and the stamped rows read windows when asked.\nWindows are pruned after 90 days. Prints the window as JSON."
    )]
    Jam(ChatJam),
    /// Inspect one exact active retained request without writes or external access
    Inspect(ChatInspect),
    /// List the requests a bridge holds untyped past a bound, each with what the agent registry
    /// says about the agent it is for; read-only, so it is safe on any team's bridge state
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat stranded --bridge-state ~/.local/state/agentctl/chat\n  agentctl --registry ~/project/.agentctl chat stranded --bridge NAME --all --json\n\nA request is stranded when its prompt still waits to be typed (pending or submitting, and not\nsettled), it was admitted --older-than ago or longer (default 30m), and its last attempt does not\nsay it waits only because its agent is busy. Each one is listed with its key, reply id and message\nnumber, thread, phase and age, and the agent it is for: a bound thread's agent with its generation\ntoken, or the bridge's own target. Then come what the registry says about that agent (same;\nrenamed to NEW; revived as NEW; name-reused, by another generation; gone; ambiguous; journal-wait,\nfor an incomplete rename or revive; or untracked, when no generation was recorded), the entries for\nits prompt in the registered and archived queues that may hold it, its last delivery error, and\nthe start of the message. --all also lists the waiting requests that are not stranded, and the\nuncertain ones not settled.\n\nIt only reads. It does not open the bridge state the way the bridge does, uses no agent lock or\nalias lookup, takes no lock, and reads request records field by field. So it works on another\nteam's bridge state, written by another agentctl build, while that bridge runs; the listing is a\nsnapshot that may be a moment out of date. Agents are looked up in --registry (the nearest\n.agentctl when absent); for a state under REGISTRY/bridges/NAME given with another registry, it\nsays which registry to pass. --json prints one document (schema agentctl-chat-stranded/v1).\nA record it cannot judge makes the listing INCOMPLETE, named in its first lines: one it cannot\nread (or larger than 8 MiB), one with a phase it does not know, or a waiting one with no\nadmission time; so does a --registry that does not exist. Text taken from records and the\nregistry is printed on one line, with control and direction characters written as \\u{hex}.\nExit status: 0 when nothing is stranded, 3 when something is, 1 when the requests cannot be\nlisted or the listing is incomplete, 2 for a usage error."
    )]
    Stranded(ChatStranded),
    /// Settle one delivery_uncertain request as delivered or abandoned, with a durable record
    #[command(
        after_help = "Example: agentctl chat settle R7 --bridge-state DIR --as delivered --reason \"the prompt is on the agent's screen\"\n\nKEY is the request key or its reply alias (as printed in the request prompt). The bridge must be stopped. A settled request is final: health and status stop counting it as uncertain, and the settlement (who, when, why) stays on the request for `chat inspect`."
    )]
    Settle(ChatSettle),
    /// Write off one waiting request (pending or submitting) with a durable note and tell the
    /// owner, never typing it; the bridge must be stopped
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat retire KEY --bridge-state DIR --reason \"the owner asked again in a new message\"\n  agentctl chat retire R7 --bridge NAME --reason \"stale after the rename\" --by ops\n\nKEY is the request key (64 lowercase hex) or its reply ID as the request prompt printed it;\n`agentctl chat stranded` lists the candidates. The bridge must be stopped: the command takes\nthe bridge's runner lease and holds it throughout, so no delivery pass runs between its checks\nand its write, and it refuses while a `chat run` holds the lease. The bridge's owner stops it,\nretires, and starts it again; messages that arrive meanwhile are admitted when it starts.\n\nIt looks at every registered queue that could still type the prompt: the agent the request\nresolves to in --registry by its generation token (through a rename or a revive, or every\ncandidate when that is ambiguous), and the agent the bridge would deliver to today by the\nrecorded name or a live alias of it; the archived queues of that generation and its revive\nchain are read too. It reads them all before it writes anything. A prompt already typed refuses.\nA prompt that only a queue tombstone could keep from being typed refuses unless --force: a copy\nin flight, an archived copy a revive may still carry, a queue it cannot read, or an agent that is\nheadless or an agentcloud session, whose input this command does not read (and where --force\nwrites no tombstone). With no queue to read, a --registry the state does not live under refuses\nthe same way. An incomplete rename or revive, a --registry that does not exist, a state under\nanother registry's bridges/, or an owner notice that could not be stored (replies closed, or a\n--reason the reply checks refuse) refuses too. Each of these refusals changes nothing.\n\nOnly then does it write a queue tombstone, which every drain at agentctl 53bcc1a5e or newer\nchecks before it types, in each readable queue, setting a waiting copy aside untyped. A drain\nthat takes a queue between the read and the tombstone makes the retirement go ahead as \"may have\nbeen delivered\". If the registry or the request changes meanwhile, it refuses after that point\nand says so: what it wrote to the queues stays, and the request is marked delivery_uncertain at\nonce with the bridge's report to the owner stored, sent when the bridge starts; decide it later\nwith `agentctl chat settle`.\n\nThe request becomes delivery_uncertain with an abandoned settlement (who, when, why), the\nevidence in its delivery error, and its uncertain report time set, a record every bridge\nrelease accepts and none types again. The owner is told once, in the request's thread, by a\nbridge reply opening \"[agentctl chat bridge] WARNING: Not delivered: ...\", or \"[agentctl chat bridge] WARNING: May have been\ndelivered: ...\" when --force was needed or a queue shows it possibly submitted; the bridge\nsends it when it starts. Running the command again on a retired request only completes that\nreply. Prints one JSON object: retired, the evidence per queue, what changed in the queues, the\nsettlement and how the owner was told, or refused with the reason and what changed. Exit\nstatus: 0 retired (with the owner told, or outbound chat off for the bridge), 75 retired but the\nowner's notice could not be stored (run the same command again), 1 refused or failed, 2 for a\nusage error."
    )]
    Retire(ChatRetire),
    /// Explain how to answer a chat request: the reply markers, and the commands for when they
    /// cannot do the job; with a chat subcommand's name, print that subcommand's help
    #[command(
        after_help = "Examples:\n  agentctl chat help 007\n  agentctl chat help\n  agentctl chat help reply\n\nEvery request prompt ends with `If you have trouble, run: agentctl chat help ID`. With a reply\nID the page names that request's bridge, its markers and the exact commands for it (found as\nfor `chat reply`), and ends with the explicit command, state directory and request key\nincluded, for when lookup cannot find the bridge. Without one it explains the same in general\nterms. A chat subcommand's name (`reply`, `thread`, ...) prints that subcommand's --help, as the\nhelp subcommand did. Read-only; never contacts Herdr or a provider. Exit status 0, also when\nthe bridge cannot be found (the page then says why)."
    )]
    Help(ChatHelp),
    /// Print one thread's retained messages as quoted text, oldest first, without writes
    #[command(
        after_help = "Examples:\n  agentctl chat thread 007\n  agentctl chat thread --bridge-state ~/.local/state/agentctl/chat \\\n    --thread spaces/example/threads/one --last 20\n\nWith a reply ID it prints the thread of the request that gave it, finding the bridge as\n`chat reply` does. A request prompt for a reply in an existing thread prints this command, with\nthe reply ID when agents find the bridge by caller lookup, else with the service's own\nexecutable, its exact state directory, and the thread. The output lists the thread's retained requests and the replies captured\nfor them, each with its UTC time and age. It drops the line breaks at the end of each request or\nreply and prefixes every line of message text with `> `, or an empty line with `>` alone.\nThe bridge retains only requests it admitted from allowed senders that have not been retired, so\nthe provider's own thread remains the complete record. For a request that was retired it prints\nthat the request was retired and when, and exits 69. It reads under the shared state lock\nand never writes state or contacts Herdr, a helper, or a provider."
    )]
    Thread(ChatThread),
    /// List the replies the bridge holds, newest first: what was sent, when, and as which message
    #[command(
        after_help = "Examples:\n  agentctl chat sent 007\n  agentctl chat sent\n  agentctl chat sent --bridge-state ~/.local/state/agentctl/chat --request <KEY> --json\n\nWith a reply ID it lists that request's replies. Without --bridge-state or --bridge it finds the\nbridge as `chat reply` does.\n\nEach reply shows when it was sent (or captured, while unsent, or for a record kept before send\ntimes were recorded, which it says) in UTC and how long ago, its\nnumber within its request, the request key, the chat message and thread it answers, and its\noutcome: `sent as <provider message ID>` once the chat provider accepted it, `captured, not yet\nsent`, or `send in progress or outcome unknown`, which the service retries with the same\noperation ID so it is never posted twice. The first 300 characters of each reply follow, every\nline prefixed with `> `. --json prints one document (schema agentctl-chat-sent/v1) with the\nsame fields, times as Unix milliseconds, and each reply's whole text.\n\nThe bridge holds only the replies of requests that are not retired, so the chat thread itself\nis the complete record. For a request that was retired it prints that the request was retired\nand when, and exits 69. It reads under the shared state lock and never writes state or\ncontacts Herdr, a helper, or a provider."
    )]
    Sent(ChatSent),
    /// List late continuation blocks of answered threads, which are warned about
    /// and never posted (#2205), oldest first, without writes
    #[command(
        name = "late-blocks",
        after_help = "Examples:\n  agentctl chat late-blocks\n  agentctl chat late-blocks 007\n\nRead-only: lists each late continuation block (written before the bridge last started, under a continuation number, for a thread that already holds a reply) with its agent, request, assigned and printed reply IDs, written time, and text. The target's transcript and each bound agent's are read, each scoped to its own requests. Nothing is posted or changed."
    )]
    LateBlocks(ChatSent),
    /// List the replies a restarted bridge holds back as stale, or send or drop one
    #[command(
        after_help = "Examples:\n  agentctl chat held\n  agentctl chat held --bridge-state ~/.local/state/agentctl/chat --send <KEY>/2\n  agentctl chat held --drop <KEY>/2\n\n`chat run` no longer holds a reply back for its age: a late one goes out with a late tag (#2420), and\nreplies an older build held (#781) are released when it starts. Without --send or --drop this\nlists them, oldest first: each as KEY/ORDINAL, when it was captured, why it is held, and its first 300\ncharacters; --json prints one document (schema agentctl-chat-held/v1) with each reply's whole text.\n--send KEY/ORDINAL takes the hold off, so the service sends the reply as it is; --drop KEY/ORDINAL\nmarks it never to be sent, so the request's later replies go out. To change a held reply, drop it and\nsend the new text with `chat reply`. Either prints one JSON object (reply, outcome released or\ndropped, service_woken) and wakes a service running on the state, as `chat reply` does. Without\n--bridge-state or --bridge it finds the bridge as `chat reply` does. Exit status: 0 on success; 1\nwhen the state cannot be read or written or KEY/ORDINAL names no held reply; 2 for a usage error."
    )]
    Held(ChatHeld),
    /// Show, acknowledge or snooze the warning a bridge repeats while your messages do not reach
    /// its agent
    #[command(
        after_help = "Examples:\n  agentctl chat alarm\n  agentctl chat alarm ack\n  agentctl chat alarm snooze 2h --bridge-state ~/.local/state/agentctl/chat\n  agentctl chat alarm clear\n\nWhile messages wait undelivered for --owner-alarm-after (default 5m), chat run posts an\n[agentctl chat bridge] WARNING: notice in italics (#830 chat-bridge-warning-backoff). The first warning of an episode is a\ntop-level post; each repeat rewrites that one message in place (#981\nchat-bridge-alarm-coalesce), after 1, 3, 6 and 12 times --owner-alarm-after, then every 36\ntimes it (5, 15, 30, 60 min, then every 3 h by default), and delivery resuming rewrites it to a\nshort resolved line. A helper that cannot edit deletes and reposts; one that can do neither\nkeeps the repeats as replies in the warning's thread. The backoff starts again when the held\nmessages or the kind of reason change; after delivery resumes and fails again, a new top-level\nwarning starts a new episode.\n\nstatus (the default) shows the saved in-bridge warning episode when one stands: how many messages it says are held and since when, the warnings\nposted, and when the next is due. No episode saved says nothing about requests or messages held in bridge state, because a stopped bridge may save no episode; check chat health or chat status for those. A full request store hold saved beside it is named separately and is not an episode. --json prints one document (schema agentctl-chat-alarm/v1) with episode, episode_state (present, absent or unreadable), capacity_episode, silence and silence_state; a corrupt or undecodable record is unreadable, never absent, and snooze or clear never overwrites a corrupt silence record.\nack silences speech only, until the held messages or the reason change. ack --bridge-down acknowledges the watcher's bridge-down episode (#3059), with no in-bridge episode needed; plain ack and snooze silence no watcher notice, clear removes that stamp too, and the bridge row still says down. The per-bridge bridge_alerts_opt_out is a different thing again: it ends the watcher's check for a live bridge (never for one holding a deregistration journal), while the bridge stays in lookup, health and team verification. Neither removes a bridge; chat deregister is the lifecycle command that silently archives a stale stopped duplicate. snooze DURATION silences speech\nfor that long (units s, m or h, from 1m to 168h). clear takes both off. None of them touches a\nrequest: the held messages stay queued and are delivered when they can be, and a running chat run\nreads the change at its next scan. ack, snooze and clear print one JSON object with the outcome.\nWithout --bridge-state or --bridge it finds the bridge as chat reply does. Exit status: 0 on\nsuccess; 1 for status or ack when an episode or silence record is unreadable, for snooze or clear only when the silence record is unreadable (a corrupt episode alone stops neither), when the state cannot be read or written, or for ack when no episode is saved; 2 for a\nusage error."
    )]
    Alarm(ChatAlarm),
    /// Publish one explicit message through the configured helper: a new root message,
    /// or with --thread-id a reply in an existing thread
    #[command(
        after_help = "Examples:\n  agentctl chat publish --bridge-state ~/.local/state/agentctl/chat \\\n    --channel-id spaces/example --request-id \"$(uuidgen | tr A-F a-f)\" --file status.md\n  agentctl chat publish --bridge-state ~/.local/state/agentctl/chat \\\n    --channel-id spaces/example --thread-id spaces/example/threads/one \\\n    --request-id \"$(uuidgen | tr A-F a-f)\" --file check.md\n\nWithout --thread-id the message starts a new thread. With it, the message is a reply in that\nthread, which must be named under the channel (<channel>/threads/<id>); it may be a thread\nthe operator started with an earlier publish. Use the provider's thread name for the root\nmessage: in Slack the thread of <channel>/messages/<ts> is <channel>/threads/<ts>.\n\nOn success it prints one JSON object: version, id (the request UUID), action (send), ok, and\nreceipt.message_id, the provider's name for the posted message; a threaded publish adds\nthread_id. Retry an uncertain outcome only with the identical UUID, channel, thread and text.\nEach accepted post is recorded in the state's publishes.json: the same UUID answers from that record and posts nothing again, and a new UUID matching a post in the same channel and thread from the last 30 minutes is refused unless --allow-duplicates is given. With --file the file is removed once the post is accepted (--keep-file keeps it; --file - reads standard input). It creates no reply route.\n\nAuthorship (#3060 chat-authorship-events): an event sink stamps the caller proved in the registry this command resolved: checked ancestry first, else exactly one matching cloud session record, over every record, with that record's generation marker; no relay proof names a chat caller; a proved owner terminal as operator; an unreadable record, ambiguous pin, consulted duplicate session, or anything else unknown. Gathering proof contacts no Herdr, helper, or provider and never refuses the command. Nothing verifies --registry is the bridge's registry, so a wrong registry can yield unknown or a name proved only there. The cloud session word is not a cryptographic claim. --reply-to stays provider metadata only, and the first caller stands only where a same-UUID retry is answered from a standing ledger entry; a lost response, failed ledger write, or pruned entry stamps the retrying caller."
    )]
    Publish(ChatPublish),
    /// Open a new thread bound to a sub-agent (#1334 chat-thread-bind): the
    /// coordinator-side equivalent of the owner's `!@NAME <message>`
    #[command(
        after_help = "Examples:\n  agentctl chat open-thread --bridge-state ~/.local/state/agentctl/chat --agent museli-lt --text \"please check the gate\"\n  agentctl chat open-thread --bridge-state DIR --agent NAME --file ask.md\n\nPosts the text as a root message in the bridge's first configured channel (or --channel-id), binds the thread it opens to the agent exactly as the owner's !@NAME does, and admits the text as that agent's first request, in the owner's own words. Later owner messages in the thread go to the agent only, its replies post into the thread, and the bridge tells the agent's parent exactly once, as for a !@ thread. Prints one JSON object (schema agentctl-chat-open-thread/v1): agent, channel_id, thread_id, root_message_id, request, replaced_threads and service_woken.\n\nBind guard (#2839 agentctl-bind-guard): unless the caller is positively proved to be the owner at a terminal (both standard streams terminals in the foreground of the controlling terminal, AGENTCTL_AGENT unset, no harness ancestor, no proved agent caller), the command refuses when the agent already has an active binding. The refusal lists each binding and its exact `agentctl chat unbind` command, and posts and writes nothing. End a binding only if the user has asked you to end it, then run open-thread again. Check first with `agentctl chat bindings NAME`. The owner's own paths (!@NAME and a proved owner terminal) are unrestricted and replace the agent's other direct threads, one live thread per agent.\n\nExit status: 0 on success; 1 when the agent is unknown or not running (the error prints the exact !@NAME line the owner can paste), the bind guard refuses, the channel is outside the bridge's authority, or the state cannot be read or written; 2 for a usage error.\n\nAuthorship (#3060 chat-authorship-events): an event sink stamps the root with that same caller proof in the registry this command resolved, never the agent it binds: checked ancestry first, else exactly one matching cloud session record, over every record, with that record's generation marker; no relay proof names a chat caller; a proved owner terminal as operator; an unreadable record, ambiguous pin, consulted duplicate session, or anything else unknown. Gathering never refuses the command by itself, though the bind guard above may refuse a restricted caller. Nothing verifies --registry is the bridge's registry, so a wrong registry can yield unknown or a name proved only there. The cloud session word is not a cryptographic claim."
    )]
    OpenThread(ChatOpenThread),
    /// List one agent's chat thread bindings, read-only (#2839 agentctl-bind-guard)
    #[command(
        after_help = "Examples:\n  agentctl chat bindings museli-lt\n  agentctl chat bindings museli-lt --bridge-state ~/.local/state/agentctl/chat\n  agentctl chat bindings museli-lt --all --json\n\nLists the agent's active bindings, oldest first: thread, agent, when the binding opened (UTC), who opened it (`not recorded` for bindings written before openers were recorded), the bridge state directory, and the binding state. --all adds ended bindings with their ended reasons. With --bridge-state DIR or --bridge NAME it covers that one bridge; without either it covers every bridge registered for discovery in the registry, so an agent can check everywhere before it binds anywhere. Damaged, crowded or conflicting discovery evidence, a registered bridge discovery cannot inspect, and any bridge holding a deregistration journal (a complete archive a claim still names included) are named unchecked (#3049, #3085). --json prints one document (schema agentctl-chat-bindings/v1) with the same fields, times also as Unix milliseconds, and generation tokens redacted unless --show-tokens is given. A bridge whose bindings cannot be read fails the command naming its path. Read-only; never contacts Herdr or the provider. Exit status: 0 on success (including no bindings); 1 when a bindings file cannot be read or no bridge is registered for discovery; 2 for a usage error."
    )]
    Bindings(ChatBindings),
    /// End one thread's chat binding (#2839 agentctl-bind-guard)
    #[command(
        after_help = "Examples:\n  agentctl chat unbind --bridge-state ~/.local/state/agentctl/chat --thread spaces/example/threads/abc\n  agentctl chat unbind --bridge-state DIR --thread THREAD --reason \"the user asked to move this conversation\"\n\nEnds the one active binding naming --thread: the binding's state becomes ended durably, the reason records who ended it (cli-end:owner-terminal, cli-end:agent:NAME or cli-end:unproved-caller, plus --reason words when given), and one [agentctl chat bridge] notice posts in the thread saying later messages there go to the coordinator. Prints one JSON object (schema agentctl-chat-unbind/v1): thread_id, agent, ended, reason and notice_posted (whether the notice was posted at once rather than left for the running service).\n\nEnd a binding only if the user has asked you to end it. `agentctl chat open-thread` refuses while the agent has an active binding and prints this command for each one; run it when the user asked for the rebind, then open the new thread. Check bindings first with `agentctl chat bindings NAME`. Exit status: 0 when the binding ended; 1 when the thread has no active binding or the state cannot be read or written; 2 for a usage error."
    )]
    Unbind(ChatUnbind),
    /// Move one existing thread to a live agent safely (#3058 chat-rebind-thread)
    #[command(
        after_help = "Examples:\n  agentctl chat rebind-thread --bridge-state ~/.local/state/agentctl/chat --thread spaces/example/threads/abc --agent lane --dry-run\n  agentctl chat rebind-thread --bridge-state DIR --thread THREAD --agent NAME\n  agentctl --registry ~/project/.agentctl chat rebind-thread --bridge coord --thread THREAD --agent NAME --channel-id spaces/example --root-message-id spaces/example/messages/abc\n\nRepair one existing thread whose bound agent is missing, stopped, renamed, name-only, ended, or never bound, without moving the bridge. Use `chat repoint` instead when the bridge target or every unbound request must move. Start with `chat binding-health`, then a dry run, then the apply, then fresh binding health. A dry run writes no logical bridge or queue state, withdraws, wakes, and posts nothing; its request classes are predictions when read, and a queued prompt is would_try_to_move, never moved. An apply rechecks every fact, so a dry plan is never authority.\n\nThe thread must be in a configured non-relay channel with outbound enabled; no helper is required, because the thread notice is durable and stays pending until one can post it. Without --channel-id, one unique row, retained request, or configured <channel>/threads/ match must name it. A thread with no row needs a retained request as bridge evidence: an operator may not assert an unproved canonical thread. Its root is the canonical <channel>/messages/<id>, or --root-message-id naming that root or a retained message in the thread. An existing row keeps its exact root. Duplicate active or duplicated rows, an unknown row state, a pending repoint or conflicting rebind, a rename journal, and a partial or unavailable registry refuse or defer with no flip.\n\nThe new agent follows open-thread rules: registered and record-running or starting, not pane-proved, so a dead pane under a running record can be bound. This thread's own row never blocks. A caller not proved to be the owner at a terminal refuses beside the agent's other active thread in this bridge; a proved owner terminal replaces those rows with notices, one live direct thread per agent. Rebinding to the same agent is a real rebind and settles fallback work. The old active row ends with reason rebound and a new row is appended; no row is mutated into the new agent. One durable thread notice and one parent notice for the new binding are queued. The chat command moves no tab; tab pinning may repin at its next pass.\n\nOne durable operation is recorded in rebind.json and the running service is woken; it applies between passes, at startup, or in a tick, and with no service this command applies under the runner lease. The same arguments join a pending operation, and a crash rerun finishes the same journal with no second notice. Only that thread's retained permanent-owner requests settle, across every historical queue, raw and /goal work included: never-queued work moves, queued work moves only when taken back provably, work already in the new queue is adopted, typed work stays delivered there, and uncertain or unreadable work stays uncertain and is listed. Granted-sender, settled, answered, and closed work stays. Uncertain work keeps the bridge's existing 30-minute resolver, which may later return a still-queued prompt to its old queue. Nothing typed or uncertain is typed again or dropped by the rebind.\n\nPrints one JSON object (schema agentctl-chat-rebind-thread/v1): status, operation, channel, thread, root, old stored and current agents and resolution, new agent and row, replaced threads, true counts and bounded entries per request class, notice states, and service wake. No token, message text, or sender appears. Exit status: 0 for a valid dry plan or an applied rebind; 1 for a refusal or unreadable durable state; 75 while the recorded operation stays pending within --wait; 2 for a usage error."
    )]
    RebindThread(ChatRebindThread),
    /// Show one bridge's binding health without tokens, read-only (#3056 chat-binding-health)
    #[command(
        after_help = "Examples:\n  agentctl chat binding-health --bridge-state ~/.local/state/agentctl/chat\n  agentctl --registry ~/project/.agentctl chat binding-health --bridge coord --json\n\nComputes one bridge's binding truth fresh and writes nothing. A running bridge publishes the same document atomically as binding-health.json in its state directory: its owner loop recomputes every 10 seconds of loop progress, writes when the revision changed, and rewrites at the first check 30 seconds or more after its last write, only trying the state lock, so a file that stops advancing is itself a stall signal. The registry read is --registry (or the nearest .agentctl above the working directory when that default is absent), as for `chat bindings`; pass it when reading another project's bridge. --json prints one document (schema agentctl-chat-binding-health/v1); without it, the same facts as text. Times are Unix milliseconds.\n\nThe document carries as_of_millis, a revision hash of every other published fact (it excludes as_of_millis itself, so a heartbeat with the same facts keeps it, and a request crossing the stalled bound changes it), channel ids, registry status (ok, partial or unavailable; an absent registry is unavailable, never an empty fleet), the bridge target's record health and lifecycle, pending and last actual repoint agents and time, and request counts with the oldest undelivered admission. Undelivered is not delivered and not settled; stalled follows `chat health` (undelivered, not uncertain, admitted 60 seconds ago or more); uncertain is unsettled delivery_uncertain at any age. Rows are one current row per channel and thread, active first, else the last ended row in file order. Duplicate active rows and unknown states are stable-coded anomalies with no row; a duplicate identity tuple suppresses only a duplicated current row. The route is the permanent-owner case: outbound off routes no binding, and an unconfigured or relay channel routes unknown. Row request counts need not sum to the bridge count, because unbound and anomalous threads hold requests too.\n\nA nonempty generation token resolves only by current or former token, never by a reused name. Missing needs a complete registry read; partial or unavailable state leaves a token row unknown. An empty-token row needs no registry: it is name-only and, while active, unconfirmed even when the registry is unavailable, with no holder or lifecycle claimed then, and routes by its stored name as admission does; an active token a complete empty registry cannot answer also keeps the stored name. A configured bridge target that is not a registered name follows its live rename alias read-only, at as_of_millis and under the same chain bound chat run and chat health resolve: one generation token, ending at a readable record whose current token it is, so target health and lifecycle are that record's while target.agent_name and every route stay the configured name. A registered target is never followed, readable or not. An expired or broken alias is not pruned and keeps missing on a complete registry read and unknown on a partial or unavailable one; a partial read that can read the alias's end record still proves it. Health is durable record state, not proved pane liveness: running means the record says running or starting. Thread-pinned under #2950 agentctl-tab-ordering-policy is not a synonym for healthy, and this command changes no routing or tab order. No raw token appears even with --show-tokens, and no path, request key, message text, error, actor or free-form ended reason appears at all; generation is the sha256 marker or null. Read-only; never contacts Herdr or the provider. Exit status: 0 whenever a document is produced, broken bindings included; 1 when the bridge, bindings file, repoint or a request record cannot be read; 2 for a usage error."
    )]
    BindingHealth(ChatBindingHealth),
    /// Run one bounded delivery, terminal-capture, and outbound recovery pass; its sends wait for
    /// the agent's lifecycle lock at urgent rank, ahead of watcher waiters and ordinary
    /// waiters in either edition once registered on every gate of its set, across a layout
    /// migration too, apart from the 300 s deference cap
    Tick(ChatOperate),
    /// Run event-driven provider and Herdr subscriptions until SIGINT or SIGTERM; the bridge's
    /// sends wait for the agent's lifecycle lock at urgent rank, ahead of watcher waiters
    /// and ordinary waiters in either edition once registered on every gate of its set,
    /// across a layout migration too, apart from the 300 s deference cap
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat run --bridge-state ~/.local/state/agentctl/chat\n  agentctl --registry ~/project/.agentctl chat run --bridge-state ~/.local/state/agentctl/chat --command-only-replies\n\nOnly one bridge may serve a channel: chat run holds a lock for each configured channel while it\nruns, and refuses to start, naming the live bridge, when another chat run on this host already\nholds one. The locks live in /run/user/UID/agentctl/chat-channels/ (or\n/tmp/agentctl-UID/chat-channels/ without a user runtime directory); AGENTCTL_CHAT_CHANNEL_LOCK_DIR\nnames another directory.\n\n--command-only-replies restarts the bridge safely while transcript capture is distrusted: prompts\ngive only the `agentctl chat reply` command and nothing is captured from the transcript or screen,\nincluding at startup; replies sent with `chat reply` still post. It does not stop replies already\nstored and waiting to send, which still go out: quarantine stored duplicates first (`chat status`,\n`chat inspect`, `chat held`). The bridge configuration key `command_only_replies: true` forces\nthe same mode for every run, and a repoint keeps the forced mode.\n\nExit status: 0 on a clean stop; 78 for a permanent startup configuration failure, when the\nHerdr binary an interactive target needs is proved absent or not executable by this\nuser, or the configured target's record directory is absent under a registry that\nlists (a dead alias included), after a waiting rebind and repoint apply; 1 for every\nother failure (#3094 bridge-herdr-path). The target checks run before the outbound\ntransports and the plugin preflight, so a later refusal never masks one.\nBridge units refuse to restart on 78 and the watch\nnever repairs one, because restarting the same unit cannot heal it: fix the cause the log\nnames, then run systemctl --user reset-failed UNIT and systemctl --user start UNIT. A down\nserver, a timeout, a gone pane, a corrupt record, a pending rename, an uninspectable\nbinary or registry, a registry or agents directory that is absent or cannot be read,\nand a directory holding a queue but no record yet stay 1, since boot recovery can heal\nthem and a mount that is not up yet looks that way. A binary that vanishes while\nthe bridge runs still retries in process\nwith backoff, so a swap during an upgrade does not strand it, and a headless or cloud target\ngains no new hard Herdr requirement at startup. Run the bridge under systemd only with an\nabsolute --herdr-bin, which install-units --bridge now pins for you."
    )]
    Run(ChatRun),
    /// Store one reply for an open request from a file, and wake a running service to send it.
    /// Normally an agent replies between the prompt's two marker lines instead
    #[command(
        after_help = "Examples:\n  agentctl chat reply 001 --file reply.md\n  agentctl chat reply --bridge-state ~/.local/state/agentctl/chat \\\n    --request <KEY> --reply-id 001 --file reply.md\n\nFinding the bridge (#707 chat-prompt-anatomy): --bridge-state DIR, or --bridge NAME for\nREGISTRY/bridges/NAME, when given; else $AGENTCTL_CHAT_BRIDGE; else every bridge registered for\ndiscovery (REGISTRY/bridges/ and the per-user index $XDG_STATE_HOME/agentctl/chat-bridges/, which\n`chat run` writes at start and reads back). Damaged, crowded or conflicting discovery evidence\nthat could target you refuses rather than prove a partial pool (#3049); repair it or pass\n--bridge-state. Of the proved bridges it keeps those whose target agent is you (the registered\nagent whose harness runs this command, over every record asked, else $AGENTCTL_AGENT in the\nworking registry), and asks the reply ID first, so a stopped bridge that gave it outranks a\nrunning one and a corrupt alias record is its own error; the ID also names the request, so\n--request is needed only with an explicit state. REGISTRY is --registry, or when that is the\nbare default .agentctl and absent here, the nearest .agentctl above the working directory\n(./.agentctl is this directory's own). None or several fitting is an error naming the bridges\nconsidered.\n\nUse this command only as the worst fallback, when the two marker lines cannot do the job, or\nwhen an operator-forced command-only prompt gives it as the only way to reply. Bound-thread\nagents are harvested like the target, each from its own transcript, screen, event log or\nsession history, so their prompts give marker lines too; a bound fallback needs the explicit\nform, because caller lookup names the target. A reply printed between\nthe request's two marker lines is the normal way: it reaches the user in the chat and also stays\nin the agent's terminal, where the owner may be reading. Use the command to send a reply before\nthe agent's turn ends, such as a progress update during long work, or to send again a reply that\nwas written between the lines but did not reach the chat: one reported as not sent, or one that\n`agentctl chat sent` does not list, as when the screen was redrawn before the service read it.\nSend each reply one way only. A copy printed in the terminal without the marker lines sends\nnothing, so it is a safe way to show a reply sent by the command.\n\nA marker prompt never names this command. When `chat run` has --offer-reply-command, a reply\nreminder and a mid-turn notice print the exact command, only as a fallback for a reply the\nbridge did not capture or one that must land before the turn ends; `agentctl chat help ID`\nalways gives it too, with the explicit form last, and `agentctl chat help ID --bridge-state\nDIR` prints that form when caller lookup cannot find the bridge.\n\nThe command stores the file's text as a reply of that request, as if the service had read it\nbetween the reply ID's two marker lines on the agent's screen, and the service sends it like\nany reply it reads. Line breaks at the end of the file are dropped. A text the request already\nholds is not stored again, so running the command twice sends it once, and neither is a text\nthat reads the same as a held reply once drawn on the screen, so a reply sent this way and also\nread from the screen is sent once. A text matching a post in the same channel and thread from the\nlast 30 minutes at 99% or more is refused with the earlier post's ET time and id, unless\n--allow-duplicates is given; a text the request already holds is never refused. Once stored,\nthe file is removed and its removal printed (--keep-file keeps it; --file - reads standard\ninput; a symlink or another uid's file is refused before anything is stored). It then asks a service\nrunning on the same state directory to send the reply at once; a service that cannot listen\nsends it at its next reconciliation, when the agent goes idle, or when it starts.\n\nOn success it prints one JSON object: request, reply_id, outcome (stored or already_stored),\nordinal, phase, and service_woken, which says whether the wake was sent to a socket of the\ncurrent user in the state directory; nothing confirms that a service received it. Exit\nstatus: 0 when the request holds the reply; 1 when the reply is refused, with the reason on\nstandard error and nothing stored, as for an empty or blank text or one over 30,000 bytes;\n1 also when the state cannot be read or written, or when the result cannot be printed after\nthe reply was stored; 75 when nothing was stored but the same command can succeed later; 2\nfor a usage error, which includes a file that cannot be read or is not UTF-8. It never\ncontacts Herdr, a helper, or a provider.\n\nAuthorship (#3060 chat-authorship-events): an event sink stamps the caller proved in the\nregistry this command resolved, never the routed target: checked ancestry first, else exactly one\nmatching cloud session record, over every record, with that record's generation marker; no\nrelay proof names a chat caller; a proved owner terminal as operator; an unreadable record,\nambiguous pin, consulted duplicate session, or anything else unknown. Gathering contacts no\nHerdr, helper, or provider and never refuses the reply. Nothing verifies --registry is the\nbridge's registry, so a wrong registry can yield unknown or a name proved only there. The cloud session word is not a cryptographic claim. A text the request already\nholds restamps nothing."
    )]
    Reply(ChatReply),
    /// Stop accepting fenced replies for one exact retained request
    Close(ChatClose),
    /// Read every retained reply body for one request (explicit deep audit; cost is linear in its history)
    #[command(
        after_help = "Example: agentctl chat history --bridge-state ~/.local/state/agentctl/chat --request <KEY-OR-PREFIX>"
    )]
    History(ChatHistory),
    /// Read one page of prior thread messages for a saved request through the configured adapter
    #[command(
        after_help = "Example: agentctl chat context --bridge-state ~/.local/state/agentctl/chat --request <KEY-OR-PREFIX> --limit 10"
    )]
    Context(ChatContext),
    /// Move a bridge's state directory into the registry, REGISTRY/bridges/NAME, leaving a link
    /// at the old path (a dry run unless --apply)
    #[command(
        after_help = "Examples:\n  agentctl --registry ~/project/.agentctl chat migrate-state --bridge-state ~/.local/state/agentctl/chat\n  agentctl --registry ~/project/.agentctl chat migrate-state --bridge-state ~/.local/state/agentctl/chat --name coord --apply\n\nBridge state lives with the project it serves (#707 chat-prompt-anatomy), like .git: one\ndirectory per bridge under REGISTRY/bridges/. This moves an existing state there with one\nno-replace rename and leaves an absolute canonical link at the old path, so a relative\nregistry, a systemd unit, a services snapshot, an older prompt's command and --bridge-state\nOLD keep working unchanged (chat commands follow a link\nthe current user owns); --bridge NAME names the new place directly. NAME defaults to the agent\nthe bridge targets.\n\nWithout --apply it prints the plan, creates nothing, and proves the same private real\nbridges/, target, filesystem and stopped runner the move will (#3049). It is refused while a\n`chat run` holds the state (stop the service first; an applied move holds the runner lock\nthrough the index update), when REGISTRY/bridges/NAME exists, when the registry does not\nexist, or when the move would cross filesystems (the refusal gives the copy steps). After the\nmove the per-user bridge index names the new place, or the report says it is off; an index\nfailure exits 1 and says where the state stands.\nUpgrade every agentctl that reads the registry (watchers, the team bin, a shared PATH build)\nfirst: a build without `bridges` among the registry's reserved names would list REGISTRY/bridges\nas an agent with no record.\n\nPrints one JSON object (schema agentctl-chat-migrate-state/v1): state, target, agent,\napplied, steps and next, or refused with the reason, a partial move's standing place, or\nalready_migrated for an inspected bridge under a valid name, by link or in place. Exit\nstatus: 0 for a proved plan, a move, or one already made; 1 when refused or partial."
    )]
    MigrateState(ChatMigrateState),
    /// Silently archive one stopped bridge (a dry run unless --apply)
    #[command(after_help = DEREGISTER_HELP)]
    Deregister(ChatDeregister),
    /// Launch a coordinator in this Herdr pane and bridge it to Chat for its lifetime
    #[command(
        after_help = "Example:\n  agentctl chat launch --config chat.json --model gpt-6-astra\n\nRun from a Herdr shell pane: launch pins the current pane, starts the native harness there, registers it under the config's agent_name, creates (or reopens) the bridge state, and runs the bridge for the coordinator's lifetime. A Python-format chat config or Python polling bridge state is refused, never converted: create fresh Rust state with 'agentctl chat init' instead."
    )]
    Launch(ChatLaunch),
    /// Internal systemd ExecStop helper for one inode-bound main-process pidfd
    #[command(hide = true)]
    GracefulStopMain(ChatGracefulStopMain),
}

/// The deregistration fence class of every chat subcommand (#3085).
/// Exhaustive on purpose: a new subcommand does not compile until
/// it is classified, and a mutation goes through
/// `BridgeState::begin_mutation` for its whole operation.
/// `GracefulStopMain` is a mutation with no state argument -- it
/// signals one pidfd -- fenced transitively through the runner it
/// signals, which holds the runner lease and the gate, and an
/// archive has no runner to stop.
fn chat_command_class(command: &ChatCommand) -> &'static str {
    match command {
        ChatCommand::Quickstart | ChatCommand::Userguide => "no_state",
        ChatCommand::Deregister(_) => "deregister_exempt",
        ChatCommand::Status(_)
        | ChatCommand::Grants(_)
        | ChatCommand::Health(_)
        | ChatCommand::Inspect(_)
        | ChatCommand::Stranded(_)
        | ChatCommand::Help(_)
        | ChatCommand::Thread(_)
        | ChatCommand::Sent(_)
        | ChatCommand::LateBlocks(_)
        | ChatCommand::Bindings(_)
        | ChatCommand::History(_)
        | ChatCommand::BindingHealth(_)
        | ChatCommand::Context(_) => "read_only",
        ChatCommand::Latency(value) if !value.export && !value.backfill => "read_only",
        ChatCommand::Held(value) if value.send.is_none() && value.drop.is_none() => "read_only",
        ChatCommand::Alarm(value) if value.action == AlarmVerb::Status => "read_only",
        ChatCommand::Init(_)
        | ChatCommand::Grant(_)
        | ChatCommand::Revoke(_)
        | ChatCommand::GrantLimit(_)
        | ChatCommand::RetryCheckpointGap(_)
        | ChatCommand::RetryBoundaryGap(_)
        | ChatCommand::AcceptCheckpointBoundary(_)
        | ChatCommand::Repoint(_)
        | ChatCommand::Latency(_)
        | ChatCommand::Jam(_)
        | ChatCommand::Settle(_)
        | ChatCommand::Retire(_)
        | ChatCommand::Held(_)
        | ChatCommand::Alarm(_)
        | ChatCommand::Publish(_)
        | ChatCommand::OpenThread(_)
        | ChatCommand::Unbind(_)
        | ChatCommand::RebindThread(_)
        | ChatCommand::Tick(_)
        | ChatCommand::Run(_)
        | ChatCommand::Reply(_)
        | ChatCommand::Close(_)
        | ChatCommand::MigrateState(_)
        | ChatCommand::Launch(_)
        | ChatCommand::GracefulStopMain(_) => "mutation",
    }
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("bridge_location").required(true).args(["bridge_state", "bridge"])))]
struct ChatState {
    /// Private durable bridge state directory; a link that the current user owns is followed
    #[arg(long, value_name = "DIR", value_parser = bridge_state_path)]
    bridge_state: Option<PathBuf>,
    /// The bridge whose state is REGISTRY/bridges/NAME, in place of --bridge-state (REGISTRY is
    /// --registry, or the nearest .agentctl above the working directory when that default is
    /// absent)
    #[arg(long, value_name = "NAME", value_parser = bridge_name, conflicts_with = "bridge_state")]
    bridge: Option<String>,
}

impl ChatState {
    /// The state directory: --bridge-state, or REGISTRY/bridges/NAME for --bridge NAME.
    fn dir(&self, registry: &Path) -> PathBuf {
        match (&self.bridge_state, &self.bridge) {
            (Some(state), _) => state.clone(),
            (None, Some(name)) => crate::chat_lookup::named_state(registry, name),
            (None, None) => unreachable!("clap requires --bridge-state or --bridge"),
        }
    }
}

/// `--bridge-state`: a link that the current user owns is followed, so a state directory moved
/// by `chat migrate-state` is still found at its old path; anything else is taken as given.
fn bridge_state_path(value: &str) -> Result<PathBuf, String> {
    Ok(crate::chat_lookup::follow_own_link(Path::new(value)))
}

/// `--bridge`: one entry of REGISTRY/bridges, `[a-z0-9][a-z0-9-]{0,63}`.
fn bridge_name(value: &str) -> Result<String, String> {
    if crate::chat_lookup::is_bridge_name(value) {
        Ok(value.to_owned())
    } else {
        Err(
            "a bridge name is a lowercase letter or digit, then up to 63 lowercase letters, \
             digits or hyphens"
                .to_owned(),
        )
    }
}

/// Which bridge an agent-facing `chat` command reads: see `chat reply --help`.
#[derive(Args)]
struct ChatTarget {
    /// Bridge state directory (default: the bridge that serves you, found by caller lookup); a
    /// link that the current user owns is followed
    #[arg(long, value_name = "DIR", conflicts_with = "bridge", value_parser = bridge_state_path)]
    bridge_state: Option<PathBuf>,
    /// The bridge REGISTRY/bridges/NAME
    #[arg(long, value_name = "NAME", value_parser = bridge_name)]
    bridge: Option<String>,
}

#[derive(Args)]
struct ChatMigrateState {
    /// The bridge state directory to move (followed as given, not through a link)
    #[arg(long, value_name = "DIR")]
    bridge_state: PathBuf,
    /// Entry name under REGISTRY/bridges (default: the agent the bridge targets)
    #[arg(long, value_name = "NAME", value_parser = bridge_name)]
    name: Option<String>,
    /// Move it; without this, only print the plan
    #[arg(long)]
    apply: bool,
}

#[derive(Args)]
struct ChatDeregister {
    /// Dry run only: the bridge REGISTRY/bridges/NAME (exactly one selector)
    #[arg(long, value_name = "NAME", value_parser = bridge_name)]
    bridge: Option<String>,
    /// The bridge state directory; apply takes the canonical place the dry run printed
    #[arg(long, value_name = "DIR")]
    bridge_state: Option<PathBuf>,
    /// A distinct discovered successor whose answered or open same-key requests cover this bridge's
    #[arg(long, value_name = "DIR")]
    successor_state: Option<PathBuf>,
    /// The final archive directory itself (default: REGISTRY/archive/bridges/BRIDGE-ID; required with --apply)
    #[arg(long, value_name = "DIR")]
    archive_to: Option<PathBuf>,
    /// Archive it; without this, only prove and print the plan
    #[arg(long)]
    apply: bool,
    /// Apply only: the dry run's 16-hex bridge ID
    #[arg(long, value_name = "ID")]
    expected_bridge_id: Option<String>,
    /// Apply only: the dry run's state DEVICE:INODE
    #[arg(long, value_name = "DEVICE:INODE")]
    expected_state: Option<String>,
    /// Apply only: the dry run's 64-hex plan digest
    #[arg(long, value_name = "SHA256")]
    expected_plan_sha256: Option<String>,
    /// Apply only: why, kept in the private journal and posted nowhere (up to 2000 characters)
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
    /// Apply only: who archives it (default: the current agent identity, else `operator`; up to 200 characters, one line)
    #[arg(long, value_name = "NAME")]
    by: Option<String>,
    /// Apply only: write off the reviewed open work the plan names
    #[arg(long)]
    write_off_open_work: bool,
}

#[derive(Args)]
struct ChatHelp {
    #[command(flatten)]
    target: ChatTarget,
    /// A request's reply ID, as its prompt gives it, or a chat subcommand's name
    #[arg(value_name = "REPLY_ID|COMMAND", allow_hyphen_values = true)]
    topic: Option<String>,
}

#[derive(Args)]
struct ChatGrant {
    #[command(flatten)]
    state: ChatState,
    /// Provider sender IDs, or names/emails resolved by the configured helper
    #[arg(value_name = "SENDER", required_unless_present = "all_members", conflicts_with = "all_members", num_args = 1..)]
    senders: Vec<String>,
    /// Enumerate and grant the current members of all configured channels explicitly
    #[arg(long)]
    all_members: bool,
    /// Required lifetime: positive whole number with s, m, h, d or w (30m, 12h, 7d)
    #[arg(long = "for", value_name = "DURATION", value_parser = crate::chat_runtime::parse_grant_duration)]
    duration: Duration,
    /// Optional reason retained with each grant (at most 2000 UTF-8 bytes)
    #[arg(long, value_name = "TEXT")]
    note: Option<String>,
}

#[derive(Args)]
struct ChatGrants {
    #[command(flatten)]
    state: ChatState,
    /// Print one JSON document instead of the text listing
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatRevoke {
    #[command(flatten)]
    state: ChatState,
    /// Provider sender IDs, or names/emails resolved by the configured helper
    #[arg(value_name = "SENDER", required = true, num_args = 1..)]
    senders: Vec<String>,
}

#[derive(Args)]
struct ChatGrantLimit {
    #[command(flatten)]
    state: ChatState,
    /// Maximum lifetime for future grants: positive whole number with s, m, h, d or w
    #[arg(long = "for", value_name = "DURATION", value_parser = crate::chat_runtime::parse_grant_duration)]
    duration: Duration,
}

#[derive(Args)]
struct ChatSent {
    #[command(flatten)]
    target: ChatTarget,
    /// Only the replies of the request whose prompt gave this reply ID
    #[arg(
        value_name = "REPLY_ID",
        conflicts_with = "request",
        allow_hyphen_values = true
    )]
    reply_id: Option<String>,
    /// Only this request's replies: its exact 64-character lowercase hexadecimal key
    #[arg(long, value_name = "KEY")]
    request: Option<String>,
    /// Print this many of the most recent replies, newest first (1-100)
    #[arg(
        long,
        value_name = "N",
        default_value_t = crate::chat_runtime::DEFAULT_THREAD_HISTORY_MESSAGES,
        value_parser = clap::value_parser!(u32)
            .range(1..=i64::from(crate::chat_runtime::MAX_THREAD_HISTORY_MESSAGES))
    )]
    last: u32,
    /// Print one JSON document with each reply's whole text instead of the text listing
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatAlarm {
    #[command(flatten)]
    target: ChatTarget,
    /// What to do: status (show the warning's episode), ack, snooze or clear
    #[arg(value_enum, default_value = "status")]
    action: AlarmVerb,
    /// For snooze: how long, such as 2h (units s, m or h, from 1m to 168h)
    #[arg(value_name = "DURATION", required_if_eq("action", "snooze"))]
    duration: Option<String>,
    /// Print the status as one JSON document
    #[arg(long)]
    json: bool,
    /// With ack: acknowledge the watcher's bridge-down episode (#3059) instead of the in-bridge warning, succeeding with no in-bridge episode. Plain ack and snooze silence no watcher notice; clear removes this stamp too. The row still says down and the pass still fails
    #[arg(long)]
    bridge_down: bool,
}

/// `chat alarm`'s ACTION.
#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
enum AlarmVerb {
    Status,
    Ack,
    Snooze,
    Clear,
}

#[derive(Args)]
struct ChatHeld {
    #[command(flatten)]
    target: ChatTarget,
    /// Take the hold off this reply, KEY/ORDINAL as the listing names it, so the service sends it
    #[arg(long, value_name = "KEY/ORDINAL", conflicts_with = "drop")]
    send: Option<String>,
    /// Drop this reply, KEY/ORDINAL as the listing names it: it is never sent
    #[arg(long, value_name = "KEY/ORDINAL")]
    drop: Option<String>,
    /// Print the listing as one JSON document with each reply's whole text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatInit {
    #[command(flatten)]
    state: ChatState,
    /// Private owner-only JSON bridge configuration (maximum 1 MiB)
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Previous bridge state directory to carry the event sinks from: its
    /// event-sinks.json and each sink's token file are copied into the new state
    /// (never replacing a configuration the new state already has), so a bridge
    /// re-initialised after its state was moved aside keeps pushing to its sinks
    #[arg(long, value_name = "DIR")]
    from: Option<PathBuf>,
}

#[derive(Args)]
struct ChatHealth {
    #[command(flatten)]
    state: ChatState,
    /// Time since the event stream last delivered anything, a heartbeat included, past which it
    /// counts as stale: a whole number with s, m, h, d or w (default: 5m; the Slack provider sends
    /// a heartbeat every 30 seconds while idle)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = crate::chat_runtime::parse_grant_duration)]
    stale_after: Duration,
    /// Print the whole report as one JSON document instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatLatency {
    #[command(flatten)]
    state: ChatState,
    /// Only requests admitted since T: a duration back from now (30m, 2h, 7d) or an RFC 3339 time
    /// (default: every retained request)
    #[arg(long, value_name = "T", value_parser = latency_since)]
    since: Option<u64>,
    /// Requests the text listing shows, newest first, 0-1000 (default: 20)
    #[arg(long, value_name = "N", default_value_t = 20, value_parser = clap::value_parser!(u16).range(0..=1000))]
    last: u16,
    /// Print one JSON document instead of the text report
    #[arg(long)]
    json: bool,
    /// Show the folded day summaries grouped by these dimensions instead of the request listing:
    /// a comma-separated list of profile (model, effort and adapter together), model, effort,
    /// adapter, harness, launch-profile, role, protocol and coordinator
    #[arg(long, value_name = "DIMENSIONS")]
    by: Option<String>,
    /// Leave out requests admitted inside a jam window (with --by: summaries folded as jammed)
    #[arg(long)]
    exclude_jams: bool,
    /// Write last week's export (latency-exports/<ISO week>.json) now, replacing one already
    /// written, and print its path
    #[arg(long)]
    export: bool,
    /// With --by: first ET day, YYYY-MM-DD (default: every folded day)
    #[arg(long, value_name = "DAY")]
    since_day: Option<String>,
    /// With --by: last ET day, YYYY-MM-DD (default: today)
    #[arg(long, value_name = "DAY")]
    until: Option<String>,
    /// With --by: fold existing bridge records once (idempotent)
    #[arg(long)]
    backfill: bool,
}

#[derive(Args)]
struct ChatJam {
    #[command(flatten)]
    state: ChatState,
    /// Start of the window: a duration back from now (30m, 2h, 7d) or an RFC 3339 time
    #[arg(long, value_name = "T", value_parser = latency_since)]
    start: u64,
    /// End of the window, in the same forms (default: now)
    #[arg(long, value_name = "T", value_parser = latency_since)]
    end: Option<u64>,
    /// Why delivery was blocked: composer-blocked, pane-lock, queue-held, refused-retry,
    /// target-down, bridge-restart, provider-gap or other
    #[arg(long, value_name = "CAUSE")]
    cause: String,
    /// What happened, recorded with the window (default: none)
    #[arg(long, value_name = "TEXT")]
    note: Option<String>,
}

/// `chat latency --since`: Unix milliseconds of a duration back from now, or of an RFC 3339 time.
fn latency_since(value: &str) -> Result<u64, String> {
    if let Some(at) = crate::chat_runtime::parse_rfc3339_millis(value) {
        return Ok(at);
    }
    let back = crate::chat_runtime::parse_grant_duration(value).map_err(|_| {
        "expected a duration such as 30m, 2h or 7d, or an RFC 3339 time such as \
         2026-10-29T12:00:00Z"
            .to_owned()
    })?;
    let back = u64::try_from(back.as_millis()).unwrap_or(u64::MAX);
    Ok(crate::chat_runtime::unix_millis().saturating_sub(back))
}

#[derive(Args)]
struct ChatRepoint {
    #[command(flatten)]
    state: ChatState,
    /// Registered agent the bridge should type into from now on
    #[arg(long, value_name = "NAME")]
    agent: String,
    /// Herdr pane the agent must be in; refused if the registry places it elsewhere (default: the
    /// pane the registry records)
    #[arg(long, value_name = "ID")]
    pane: Option<String>,
    /// Seconds to wait for a running service to apply the request, 1-600 (default: 30)
    #[arg(long, value_name = "SECONDS", default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..=600))]
    wait: u16,
}

#[derive(Args)]
struct ChatInspect {
    #[command(flatten)]
    state: ChatState,
    /// Exact 64-character lowercase hexadecimal request key
    #[arg(long)]
    request: String,
}

#[derive(Args)]
struct ChatStranded {
    #[command(flatten)]
    state: ChatState,
    /// Age past which a request whose prompt still waits counts as stranded: a whole number with
    /// s, m, h, d or w
    #[arg(long, value_name = "DURATION", default_value = crate::chat_stranded::STRANDED_AFTER_ARGUMENT, value_parser = crate::chat_runtime::parse_grant_duration)]
    older_than: Duration,
    /// Also list the waiting requests that are not stranded (younger, or waiting on a busy agent)
    /// and the uncertain ones not settled
    #[arg(long)]
    all: bool,
    /// Print the listing as one JSON document (schema agentctl-chat-stranded/v1) instead of text
    #[arg(long)]
    json: bool,
}

/// How a settled request counts (`chat settle --as`).
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum SettleAs {
    /// The prompt did reach the agent
    Delivered,
    /// The prompt is written off
    Abandoned,
}

#[derive(Args)]
struct ChatSettle {
    #[command(flatten)]
    state: ChatState,
    /// Request key (64 lowercase hex) or reply alias from the request prompt
    #[arg(value_name = "KEY")]
    key: String,
    /// Settle the request as delivered or abandoned
    #[arg(long, value_name = "AS", required = true)]
    settle_as: SettleAs,
    /// Why, recorded durably with the settlement (default: none recorded)
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
    /// Who is settling it, recorded durably (default: the current agent identity, else `operator`)
    #[arg(long, value_name = "NAME")]
    by: Option<String>,
}

#[derive(Args)]
struct ChatRetire {
    #[command(flatten)]
    state: ChatState,
    /// Request key (64 lowercase hex) or its reply ID from the request prompt
    #[arg(value_name = "KEY")]
    key: String,
    /// Why the request is retired, kept on it and told to the owner (up to 2000 characters)
    #[arg(long, value_name = "TEXT", required = true)]
    reason: String,
    /// Who retires it, recorded durably (default: the current agent identity, else `operator`)
    #[arg(long, value_name = "NAME")]
    by: Option<String>,
    /// Retire even where only a queue tombstone keeps the prompt from being typed; the owner is
    /// then told it may have been delivered
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("which").required(true).args(["reply_id", "thread"])))]
struct ChatThread {
    #[command(flatten)]
    target: ChatTarget,
    /// The thread of the request whose prompt gave this reply ID
    #[arg(value_name = "REPLY_ID", allow_hyphen_values = true)]
    reply_id: Option<String>,
    /// Exact provider thread ID; the command a request prompt prints already quotes it for the shell
    #[arg(long, value_name = "THREAD", allow_hyphen_values = true)]
    thread: Option<String>,
    /// Print this many of the thread's most recent retained messages, oldest first (1-100)
    #[arg(
        long,
        value_name = "N",
        default_value_t = crate::chat_runtime::DEFAULT_THREAD_HISTORY_MESSAGES,
        value_parser = clap::value_parser!(u32)
            .range(1..=i64::from(crate::chat_runtime::MAX_THREAD_HISTORY_MESSAGES))
    )]
    last: u32,
}

#[derive(Args)]
struct ChatRetryGap {
    #[command(flatten)]
    state: ChatState,
    /// SHA256 of the reviewed unresolved gap.json bytes
    #[arg(long, value_name = "SHA256")]
    expected_gap_sha256: String,
    /// SHA256 of the reviewed checkpoint.json bytes
    #[arg(long, value_name = "SHA256")]
    expected_checkpoint_sha256: String,
    /// SHA256 of the reviewed bridge.json configuration bytes
    #[arg(long, value_name = "SHA256")]
    expected_configuration_sha256: String,
    /// Exact existing opaque cursor to preserve; this command cannot advance it
    #[arg(long, value_name = "CURSOR")]
    keep_cursor: String,
    /// Private JSON object of operator-reviewed provider evidence (maximum 64 KiB)
    #[arg(long, value_name = "FILE")]
    evidence_file: PathBuf,
    /// SHA256 of the exact reviewed evidence file bytes
    #[arg(long, value_name = "SHA256")]
    evidence_sha256: String,
}

#[derive(Args)]
struct ChatAcceptCheckpointBoundary {
    #[command(flatten)]
    state: ChatState,
    /// SHA256 of the reviewed checkpoint.json bytes
    #[arg(long, value_name = "SHA256")]
    expected_checkpoint_sha256: String,
    /// SHA256 of the reviewed bridge.json configuration bytes
    #[arg(long, value_name = "SHA256")]
    expected_configuration_sha256: String,
    /// Exact current opaque cursor; this command cannot select another
    #[arg(long, value_name = "CURSOR")]
    keep_cursor: String,
}

#[derive(Args)]
struct ChatOpenThread {
    #[command(flatten)]
    state: ChatState,
    /// Registered name of the agent to bind the new thread to
    #[arg(long, value_name = "NAME")]
    agent: String,
    /// Configured provider channel (default: the bridge's first configured channel)
    #[arg(long, value_name = "CHANNEL")]
    channel_id: Option<String>,
    /// The owner's message, posted as the root and sent to the agent; use --file for multiline input
    #[arg(
        long,
        value_name = "TEXT",
        required_unless_present = "file",
        conflicts_with = "file"
    )]
    text: Option<String>,
    /// UTF-8 file containing the owner's message, read with a 30,000-byte bound
    #[arg(long, value_name = "PATH", required_unless_present = "text")]
    file: Option<PathBuf>,
}

impl ChatOpenThread {
    fn read_message(&self) -> Result<String, String> {
        Prompt {
            text: self.text.clone(),
            file: self.file.clone(),
        }
        .read_bounded(MAX_CHAT_PUBLISH_BYTES, "chat open-thread message")?
        .ok_or_else(|| "chat open-thread requires message text or --file".to_owned())
    }
}

#[derive(Args)]
struct ChatBindings {
    #[command(flatten)]
    target: ChatTarget,
    /// Registered name of the agent whose bindings are listed
    #[arg(value_name = "NAME")]
    agent: String,
    /// Also list ended bindings, with their ended reasons
    #[arg(long)]
    all: bool,
    /// Print one JSON document (schema agentctl-chat-bindings/v1) instead of the text listing
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatUnbind {
    #[command(flatten)]
    state: ChatState,
    /// Exact provider thread ID of the binding to end
    #[arg(long, value_name = "THREAD", allow_hyphen_values = true)]
    thread: String,
    /// Why the binding ends, recorded after the actor in the ended reason (default: none recorded)
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
}

#[derive(Args)]
struct ChatRebindThread {
    #[command(flatten)]
    state: ChatState,
    /// Exact provider thread ID of the existing thread to rebind
    #[arg(long, value_name = "THREAD", allow_hyphen_values = true)]
    thread: String,
    /// Registered name of the record-running or starting agent to bind it to
    #[arg(long, value_name = "NAME")]
    agent: String,
    /// Exact configured non-relay provider channel (default: the one unique channel a binding
    /// row, a retained request, or the canonical thread form names)
    #[arg(long, value_name = "CHANNEL")]
    channel_id: Option<String>,
    /// Exact checked root message ID (default: the current row's root, or the canonical root
    /// of a rowless thread with retained evidence)
    #[arg(long, value_name = "ROOT", allow_hyphen_values = true)]
    root_message_id: Option<String>,
    /// Print the checked plan and predicted request classes; write, withdraw, wake, and post
    /// nothing
    #[arg(long)]
    dry_run: bool,
    /// Seconds to wait for a running service to apply the operation, 1-600 (default: 30;
    /// ignored with --dry-run)
    #[arg(long, value_name = "SECONDS", default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..=600))]
    wait: u16,
}

#[derive(Args)]
struct ChatBindingHealth {
    #[command(flatten)]
    state: ChatState,
    /// Print one JSON document (schema agentctl-chat-binding-health/v1) instead of the text form;
    /// the same document the running bridge publishes as binding-health.json
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ChatPublish {
    #[command(flatten)]
    state: ChatState,
    /// Exact configured provider channel or space authority
    #[arg(long, value_name = "CHANNEL")]
    channel_id: String,
    /// Existing thread of the channel to reply in, as <channel>/threads/<id> (default: start a
    /// new thread with a root message)
    #[arg(long, value_name = "THREAD", allow_hyphen_values = true)]
    thread_id: Option<String>,
    /// Caller-owned lowercase RFC 4122 version-4 idempotency UUID
    #[arg(long, value_name = "UUID", value_parser = operation_uuid)]
    request_id: String,
    /// Message text; use --file for multiline input
    #[arg(required_unless_present = "file", conflicts_with = "file")]
    text: Option<String>,
    /// UTF-8 file containing the message, read with a 30,000-byte bound
    #[arg(long, value_name = "PATH", required_unless_present = "text")]
    file: Option<PathBuf>,
    /// Slack outbound format for this message: markdown (vendor conversion) or converted
    /// (the helper converts Markdown to Slack mrkdwn itself). Overrides the bridge config
    /// and AGENTCTL_SLACK_FORMAT for this publish only (Slack helper only)
    #[arg(long, value_name = "FORMAT", value_parser = slack_format_value)]
    slack_format: Option<crate::chat_runtime::SlackFormat>,
    /// Message this post answers, in the stored form (<channel>/messages/<ts> or a bare
    /// Slack ts; a snowflake id is refused): the post carries reply-to metadata naming
    /// it (#2629), as a `chat reply` post names its request's message. With
    /// --thread-id it should name a message of that thread, which the bridge cannot
    /// verify locally. Refused when it names no Slack message of --channel-id
    /// (Slack helper only). Unlike `chat reply`, a publish has no downgrade: an
    /// old helper refuses a reply-to publish visibly instead of posting plain
    #[arg(long, value_name = "MESSAGE_ID", allow_hyphen_values = true)]
    reply_to: Option<String>,
    /// Post even when the text is a near-duplicate of a recent post in the same channel
    /// and thread (without it, a match of 99% or more from the last 30 minutes is refused)
    #[arg(long)]
    allow_duplicates: bool,
    /// Keep the --file after its text is posted (without it, the file is removed once the
    /// post is accepted; --file - reads standard input and removes nothing)
    #[arg(long)]
    keep_file: bool,
}

impl ChatPublish {
    fn read_message(&self) -> Result<String, String> {
        if self.file.as_deref() == Some(Path::new("-")) {
            let bytes = read_stdin_bounded(MAX_CHAT_PUBLISH_BYTES, "chat publish message")?;
            let text = String::from_utf8(bytes)
                .map_err(|_| "standard input does not contain valid UTF-8".to_owned())?;
            if text.trim().is_empty() {
                return Err("chat publish message must not be empty".to_owned());
            }
            return Ok(text);
        }
        Prompt {
            text: self.text.clone(),
            file: self.file.clone(),
        }
        .read_bounded(MAX_CHAT_PUBLISH_BYTES, "chat publish message")?
        .ok_or_else(|| "chat publish requires message text or --file".to_owned())
    }
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("id").required(true).args(["reply_id_word", "reply_id"])))]
struct ChatReply {
    #[command(flatten)]
    target: ChatTarget,
    /// Reply ID that the request's prompt gives in its two marker lines (IDs are base64url and
    /// may start with `-`, so a hyphen-leading value is this ID, not an option)
    #[arg(value_name = "REPLY_ID", allow_hyphen_values = true)]
    reply_id_word: Option<String>,
    /// Exact 64-character lowercase hexadecimal request key (default: the request whose prompt
    /// gave the reply ID)
    #[arg(long)]
    request: Option<String>,
    /// Reply ID that the request's prompt gives in its two marker lines; the same as REPLY_ID
    #[arg(
        long,
        value_name = "ID",
        allow_hyphen_values = true,
        conflicts_with = "reply_id_word"
    )]
    reply_id: Option<String>,
    /// UTF-8 file containing the reply, read with a 30,000-byte bound; - reads standard input
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// Store even when the text is a near-duplicate of a recent post in the same channel
    /// and thread (without it, a match of 99% or more from the last 30 minutes is refused)
    #[arg(long)]
    allow_duplicates: bool,
    /// Keep the --file after its text is stored (without it, the file is removed once the
    /// reply is stored; --file - reads standard input and removes nothing)
    #[arg(long)]
    keep_file: bool,
}

impl ChatReply {
    /// The reply file's text. A file that cannot be read or is not UTF-8 is a usage error. A text
    /// over the bound is refused like any reply the service refuses, and so is an empty or blank
    /// one, which the store refuses.
    fn read_reply(&self) -> Result<String, Failure> {
        if self.file == Path::new("-") {
            let maximum = crate::chat_runtime::MAX_SUBMITTED_REPLY_BYTES;
            let bytes = read_stdin_bounded(maximum, "chat reply").map_err(Failure::Usage)?;
            if bytes.len() > maximum {
                return Err(Failure::Chat(
                    crate::chat_service::ChatServiceError::Runtime(
                        crate::chat_runtime::ChatRuntimeError::Invalid(format!(
                            "chat reply exceeds {maximum} UTF-8 bytes"
                        )),
                    ),
                ));
            }
            return String::from_utf8(bytes).map_err(|_| {
                Failure::Usage("standard input does not contain valid UTF-8".to_owned())
            });
        }
        let maximum = crate::chat_runtime::MAX_SUBMITTED_REPLY_BYTES;
        let unreadable = |error: io::Error| {
            Failure::Usage(format!("cannot read {}: {error}", self.file.display()))
        };
        let file = fs::File::open(&self.file).map_err(unreadable)?;
        let limit = u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1);
        let mut bytes = Vec::with_capacity(maximum.saturating_add(1));
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        if bytes.len() > maximum {
            return Err(Failure::Chat(
                crate::chat_service::ChatServiceError::Runtime(
                    crate::chat_runtime::ChatRuntimeError::Invalid(format!(
                        "chat reply exceeds {maximum} UTF-8 bytes"
                    )),
                ),
            ));
        }
        String::from_utf8(bytes).map_err(|_| {
            Failure::Usage(format!(
                "{} does not contain valid UTF-8",
                self.file.display()
            ))
        })
    }
}

#[derive(Args)]
struct ChatRun {
    #[command(flatten)]
    operate: ChatOperate,
    /// Ignore new messages starting with PREFIX after leading whitespace (case-sensitive; repeat up to 32 times; default: none). Prefixes must be nonempty, at most 256 UTF-8 bytes, without control characters; applies only to this run.
    #[arg(long = "ignore-text-prefix", value_name = "PREFIX", value_parser = chat_ignored_text_prefix)]
    ignored_text_prefixes: Vec<String>,
    /// Print the exact `agentctl chat reply` command in a reply reminder and a mid-turn notice, only as a fallback for a reply the bridge did not capture or one that must land before the turn ends (default: off). A request prompt never names it beside the two reply marker lines, so harvesting is the default for every target the bridge reads, known, unknown or headless, and bound-thread agents are harvested from their own source too, so a `--file` prompt is operator-forced command-only replies, apart from a state with no reader for its headless target. A reminder or notice leaves the command out, in general terms, when no file is left at this executable's path or a word of the command cannot be printed safely; `chat help` always gives it. With or without this option, a service with outbound replies enabled listens for that command's wakes on the state directory's .wake.sock, unless the socket's absolute path exceeds 107 bytes. The agent must be able to run this executable and write the state directory; applies only to this run. Example: `agentctl chat run --bridge-state ~/.local/state/agentctl/chat --offer-reply-command`
    #[arg(long)]
    offer_reply_command: bool,
    /// Force command-only replies for this run (default: off; the bridge configuration's `command_only_replies` key forces the same mode for every run, and this flag overrides it): each request prompt gives only the `agentctl chat reply` command with no reply marker lines, and no reply block is captured from any target or bound transcript, log, history or screen, including the startup recovery scan, whatever harness the target runs; a printed block the capture-miss watch finds for a request this bridge retains is warned about, never posted from the transcript, and a block for another bridge's request in the same transcript earns no warning (#3093 foreign-marker-miss). Replies sent with `agentctl chat reply` still store and post, once each, and replies already stored and waiting to send still go out, so quarantine stored duplicates before restarting. A repoint keeps the forced mode. `chat status` records the mode with the reason `commanded only by run flag`. Use it to restart a bridge safely while transcript capture is distrusted; applies only to this run. Example: `agentctl chat run --bridge-state ~/.local/state/agentctl/chat --command-only-replies`
    #[arg(long)]
    command_only_replies: bool,
    /// Post the agent's non-reply transcript text to one trace thread (#714 chat-transcript-primary): one root per day in the bridge channel, titled "<agent> main session trace, <date> ET", and trace text as replies in it (default: off). Fenced replies are unchanged. Each post carries Slack message metadata of event type agentctl_trace with payload {v, kind (root or entry), agent, team, session, day (ET date), seq, trigger}; entries are v2 and also carry sent, the pending refs of chat replies posted since the last entry (at most 8, oldest first, whole payload under 2 KB, #1907), while roots stay v1 with no sent; the prompt that started the turn is in the trigger only, never in the text (#832). Bare file names are put in inline code and relative links become "label (`path`)", so neither turns into a stray link
    #[arg(long, requires = "trace_channel")]
    trace_thread: bool,
    /// Channel for the --trace-thread root post. Required with --trace-thread; a relay channel is refused.
    #[arg(long, value_name = "CHANNEL", requires = "trace_thread")]
    trace_channel: Option<String>,
    /// Seconds trace text coalesces before posting with --trace-thread (default: 45).
    #[arg(long, value_name = "SECONDS", default_value = "45")]
    trace_window: u64,
    /// Also type a request into the coordinator's pane while Herdr reports it `working`, whichever of Claude Code, Codex or Muse runs there, and retry a request left waiting every 10 seconds while it works (default: off, which leaves Claude Code waiting for `idle` or `done` and holds every retry until then). Claude Code queues the prompt behind the current turn. Codex and Muse take a new request's prompt during a turn even without this option, as a steer of the running turn (Muse: pasted into its empty editor, where Enter steers the turn, proved by the new user turn). In every harness the composer must be empty first, and the submission must be verified: the prompt leaves the composer, with Claude Code's queued-message hint, the new user turn or the prompt shown, and an Enter the harness drops is pressed again with a doubling wait. A prompt it never accepts is taken back out of the composer and stays pending. Slash commands and unsupported harnesses still wait; applies only to this run.
    #[arg(long)]
    deliver_while_working: bool,
    /// Clear text left unsubmitted in the coordinator's composer once it has blocked a request and stayed unchanged for DURATION, such as 30m (default: off). Units: s, m or h; a bare number is seconds; at least 1m. The text is first saved with mode 0600 under the state directory's composer-backups/, then deleted with editing keys and the composer proved empty, and then posted once to the first configured channel through the outbound helper with an "[agentctl chat bridge] WARNING:" notice in italics; delivery then resumes. Any change to the text restarts the wait, nothing is cleared while the agent works, and a failed clear leaves the text and posts nothing. Requires an outbound helper; applies only to this run.
    #[arg(long, value_name = "DURATION", value_parser = stale_composer_duration)]
    stale_composer_clear_after: Option<Duration>,
    /// Warn the owner in the chat once a request has waited undelivered for DURATION, such as 10m (default: 5m; off turns it off). Units: s, m or h; a bare number is seconds; at least 1m. A request that waits only because the agent is working (its last attempt said `last status=working`) does not count. The warning, posted to the first configured channel through the outbound helper as an "[agentctl chat bridge] WARNING:" notice in italics, says how many requests wait, how long the oldest has, and the reason the last attempt gave (such as text agentctl did not type in the coordinator's input box, which it never submits or clears). Repeats back off (#830) and coalesce in place (#981): the first warning of an episode is a top-level post and each repeat rewrites that one message, after 1, 3, 6 and 12 times DURATION, then every 36 times it; the backoff starts again when the held requests or the kind of reason change, and when they are delivered the same message is rewritten to a short resolved line naming the ET time. A helper that cannot edit deletes and reposts; one that can do neither keeps the repeats as replies in the warning's thread. `chat alarm` shows, acknowledges or snoozes it. A request quarantined as a PROBABLE MISROUTE (never typed again by itself) is reported at once, with the start of the message and a request to send it again; an uncertain quarantine (the prompt cannot be attributed) instead says whether it reached the agent is unproven, points at `agentctl receipt` for the verdict, and resends only under the same id, which rechecks arrival before requeueing. Without an outbound helper the warnings are only logged; applies only to this run.
    #[arg(long, value_name = "DURATION", default_value = "5m", hide_default_value = true, value_parser = owner_alarm_duration)]
    owner_alarm_after: OwnerAlarmAfter,
    /// Deliver a chat prompt that has waited undelivered for DURATION even while the coordinator works, and alarm as wedged if it still cannot be typed (default: 10m; off turns the escalation off). Units: s, m or h; a bare number is seconds; at least 1m. Before the cap a prompt that waits only because the agent is working is left alone; at the cap the bridge retries it with the same read-before-typing checks as --deliver-while-working (empty composer, verified submission; Claude Code queues it behind the current turn), and a prompt still pending then raises the owner alarm saying the coordinator inbox is wedged by a chat prompt aged N min. Other senders read the same age from `agentctl status` (oldest_pending_chat_age_seconds) and apply their own cap instead of deferring forever; applies only to this run.
    #[arg(long, value_name = "DURATION", default_value = "10m", hide_default_value = true, value_parser = stale_prompt_cap_duration)]
    stale_prompt_cap: StalePromptCap,
    /// Remind a Claude Code coordinator, once, of each chat request whose prompt was typed and that it has not answered, once it has been idle for DURATION since that prompt was typed (default: 60s). Units: s, m or h; a bare number is seconds; at least 10s and at most 12h, and 0 turns reminders off. Idle means Herdr reports the pane idle or done, the pane shows no running turn, and `claude agents --json` reports the pane's session idle. Right before a reminder, the session's transcript (`<session>.jsonl` under the session's CLAUDE_CONFIG_DIR or ~/.claude `projects`) is read, and a request whose reply ID heads a complete reply block in the agent's ordinary text there is left out and never reminded, since that reply was printed though no read of the pane showed it. The reminder names the reply IDs it has received no reply for, says that a reply written only in thinking is not delivered, prints for each the `agentctl chat sent --request` command to check what the bridge holds before sending anything again, and mentions `agentctl chat reply`; it is recorded in reply-reminders.json before it is queued, is typed only into an idle pane and never behind another queued prompt, never through --deliver-while-working, and is taken back out of the queue if it is not typed within 10 seconds (or --ready-timeout if shorter). A reminder taken back holds off the next until the coordinator has been seen working and idle again, or for twice DURATION, doubling with each in a row, up to 60 minutes. Requests delivered before reminders first started for the state directory, or more than 24 hours ago, are never reminded, so DURATION plus the time the coordinator works after a prompt must stay under 24 hours. Needs outbound_enabled; applies only to this run.
    #[arg(long, value_name = "DURATION", default_value = "60s", hide_default_value = true, value_parser = reply_reminder_idle)]
    reply_reminder_idle: ReplyReminderIdle,
    /// Claude Code executable that `--reply-reminder-idle` runs as `PATH agents --json` to tell whether the coordinator is idle (default: claude, looked up on PATH). Each run is killed after 10 seconds, or at once when the service stops; a failed run sends no reminder and is logged. After a run that fails, lists no session in the pane, or takes longer than 3 seconds, Claude Code is not asked again for one --reply-reminder-idle DURATION, except right before a reminder.
    #[arg(
        long,
        value_name = "PATH",
        default_value = "claude",
        hide_default_value = true
    )]
    claude_bin: PathBuf,
    /// For a headless coordinator, queue one mid-turn notice of a chat request that still holds no reply after N tool calls in the turn that took it, saying that a reply written only in thinking is not delivered (default: 3; 0 turns notices off; at most 100). The latest of those tool calls must also come --reply-notice-after DURATION past the request's input start, both read from the event log's timestamps. A notice is recorded in reply-notices.json before it is queued, comes once per request, and needs reply reminders on; the turn-end reminder still follows if the turn ends with no reply. A TUI coordinator gets no notice.
    #[arg(long, value_name = "N", default_value = "3", hide_default_value = true, value_parser = reply_notice_tools)]
    reply_notice_tools: usize,
    /// How far past a request's input start, by the event log's clock, the last tool call counted by --reply-notice-tools must come before the mid-turn notice (default: 2m). Units: s, m or h; a bare number is seconds; at least 30s and at most 1h.
    #[arg(long, value_name = "DURATION", default_value = "2m", hide_default_value = true, value_parser = reply_notice_after)]
    reply_notice_after: Duration,
    /// Stop chat run with exit status 70 when its owner loop makes no round for DURATION, so that a unit with Restart=on-failure starts it again (default: 5m). Units: s, m or h; a bare number is seconds; at least 60s and at most 1h, and 0 runs no watchdog. Every blocking step of a round is bounded well below it: a delivery waits at most 5 s for the coordinator's queue and target locks and ends --ready-timeout plus 30 s after it starts, leaving the request pending for the next pass. The loop rewrites owner-loop-alive in the state directory as it turns; `chat health` reports a running service whose loop has not turned for DURATION as STALLED. The watchdog records the stall as the owner loop's failure, stops the service (cancelling the Herdr call the loop waits on), and ends the process itself if the loop has not ended 30 s later.
    #[arg(long, value_name = "DURATION", default_value = "5m", hide_default_value = true, value_parser = stall_restart_after)]
    stall_restart_after: StallRestartAfter,
    /// A reply sent DURATION or longer after it was captured goes out with a late tag, `[late reply: written ..., sent only now]`, as its own paragraph; it is never held back (default: 15m; #2420). Replies an older build held are released at start and go out tagged too; `chat held` still lists, sends or drops any held reply. Units: s, m or h, from 1m to 168h; a bare number is seconds; 0 or off never tags.
    #[arg(long, value_name = "DURATION", default_value = "15m", hide_default_value = true, value_parser = hold_replies_older_than)]
    hold_replies_older_than: HoldRepliesOlderThan,
}

#[derive(Args)]
struct ChatOperate {
    #[command(flatten)]
    state: ChatState,
    /// Seconds to wait for coordinator readiness; zero keeps daemon passes nonblocking
    #[arg(long, default_value = "0", value_parser = chat_delivery_seconds)]
    ready_timeout: f64,
    /// Positive seconds to wait for evidence a delivered prompt started work
    #[arg(long, default_value = "5", value_parser = positive_chat_delivery_seconds)]
    working_timeout: f64,
    /// Maximum safe terminal-injection attempts for one request
    #[arg(long, default_value = "1", value_parser = clap::value_parser!(u64).range(1..=1_000_000))]
    max_attempts: u64,
    /// Seconds between disk-backed recovery snapshots; provider intake remains event-driven
    #[arg(long, default_value = "300", value_parser = positive_seconds)]
    reconcile_interval: f64,
}

impl ChatOperate {
    fn options(&self) -> crate::chat_service::ServiceOptions {
        crate::chat_service::ServiceOptions {
            delivery: DrainOptions {
                ready_timeout: Duration::from_secs_f64(self.ready_timeout),
                working_timeout: Duration::from_secs_f64(self.working_timeout),
                max_attempts: self.max_attempts,
                // `chat run` sets this from its own flag.
                deliver_while_working: false,
                // One delivery never holds the loop: a lock another sender holds, or a deadline
                // reached, leaves the request pending for the next pass (#783).
                lock_timeout: Some(crate::chat_service::BRIDGE_LOCK_TIMEOUT),
                deadline: Some(
                    Duration::from_secs_f64(self.ready_timeout)
                        + crate::chat_service::BRIDGE_DELIVERY_DEADLINE,
                ),
                ..DrainOptions::default()
            },
            reconciliation_interval: Duration::from_secs_f64(self.reconcile_interval),
            timing: crate::chat_service::DeliveryTiming::default(),
            idle_poll_interval: crate::chat_service::IDLE_SATURATED_POLL_INTERVAL,
            // `chat run` sets this from its own flag.
            owner_alarm_after: None,
            // `chat run` sets this from its own flag.
            stale_prompt_cap: None,
            // `chat run` sets these from its own flags.
            trace_thread: false,
            trace_window: Duration::from_secs(45),
        }
    }
}

#[derive(Args)]
struct ChatClose {
    #[command(flatten)]
    state: ChatState,
    /// Exact 64-character lowercase hexadecimal request key
    #[arg(long)]
    request: String,
}

#[derive(Args)]
struct ChatContext {
    #[command(flatten)]
    state: ChatState,
    /// Saved request's hexadecimal key or unique prefix of at least 12 characters
    #[arg(long, value_name = "KEY_OR_PREFIX")]
    request: String,
    /// Maximum prior messages per page, 1-200 (default: 10)
    #[arg(long, value_name = "COUNT", default_value_t = 10)]
    limit: i64,
    /// Opaque cursor from the preceding context result to read older messages
    #[arg(long, value_name = "TOKEN")]
    cursor: Option<String>,
}

#[derive(Args)]
struct ChatHistory {
    #[command(flatten)]
    state: ChatState,
    /// Saved request's hexadecimal key or unique prefix of at least 12 characters
    #[arg(long, value_name = "KEY_OR_PREFIX")]
    request: String,
}

#[derive(Args)]
struct ChatLaunch {
    #[command(flatten)]
    state: ChatState,
    /// Private Rust bridge configuration (maximum 1 MiB), as for `chat init`
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Native coordinator harness to run in this pane
    #[arg(long, value_name = "KIND", default_value = "codex", value_parser = ["codex", "claude"])]
    harness: String,
    /// Native model name (default: harness configuration)
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    /// Resume an explicit native conversation instead of starting a new one
    #[arg(long, value_name = "SESSION")]
    resume: Option<String>,
    /// Literal harness argument; repeat and use = for flags
    #[arg(long = "harness-arg", value_name = "ARG")]
    harness_arg: Vec<String>,
    /// Chat reply prefix label (default: the config's agent_label)
    #[arg(long, value_name = "LABEL")]
    agent_label: Option<String>,
    /// Bridge subscription ready timeout in seconds (1..=3600; default: run default)
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(f64))]
    ready_timeout: Option<f64>,
    /// Bridge reconcile interval in seconds (1..=86400; default: run default)
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(f64))]
    reconcile_interval: Option<f64>,
}

#[derive(Args)]
struct ChatGracefulStopMain {
    /// Exact systemd MAINPID value
    #[arg(long)]
    main_pid: u32,
    /// Exact systemd MAINPIDFDID inode value
    #[arg(long)]
    main_pidfd_id: u64,
}

fn seconds(value: &str) -> Result<f64, String> {
    let value: f64 = value.parse().map_err(|_| "expected a number of seconds")?;
    if !value.is_finite() || !(0.0..=31_536_000.0).contains(&value) {
        return Err("seconds must be finite and between 0 and 31536000".to_owned());
    }
    Ok(value)
}
fn positive_seconds(value: &str) -> Result<f64, String> {
    let value = seconds(value)?;
    if value == 0.0 {
        return Err("seconds must be greater than zero".to_owned());
    }
    Ok(value)
}
fn positive_hours(value: &str) -> Result<f64, String> {
    let hours: f64 = value.parse().map_err(|_| "expected a number of hours")?;
    if !(hours.is_finite() && hours > 0.0) {
        return Err("hours must be greater than zero".to_owned());
    }
    Ok(hours)
}
fn turn_minutes(value: &str) -> Result<u64, String> {
    let value: u64 = value.parse().map_err(|_| "expected a number of minutes")?;
    if !(1..=10_080).contains(&value) {
        return Err("minutes must be between 1 and 10080 (one week)".to_owned());
    }
    Ok(value)
}
fn watch_minutes(value: &str) -> Result<u64, String> {
    let value: u64 = value.parse().map_err(|_| "expected a number of minutes")?;
    if !(1..=1440).contains(&value) {
        return Err("minutes must be between 1 and 1440".to_owned());
    }
    Ok(value)
}
fn handoff_seconds(value: &str) -> Result<u64, String> {
    let value: u64 = value
        .parse()
        .map_err(|_| "expected a whole number of seconds".to_owned())?;
    if value == 0 || value > 86_400 {
        return Err("handoff seconds must be from 1 to one day".to_owned());
    }
    Ok(value)
}
fn stale_seconds(value: &str) -> Result<f64, String> {
    let parsed: f64 = value.parse().map_err(|_| format!("not seconds: {value}"))?;
    if !parsed.is_finite() || !(10.0..=86400.0).contains(&parsed) {
        return Err("stale seconds must be between 10 and 86400".to_owned());
    }
    Ok(parsed)
}

fn bounded_u32<const MIN: u32, const MAX: u32>(value: &str) -> Result<u32, String> {
    let parsed: u32 = value.parse().map_err(|_| format!("not a count: {value}"))?;
    if parsed < MIN || parsed > MAX {
        return Err(format!("must be between {MIN} and {MAX}"));
    }
    Ok(parsed)
}

fn bounded_u64<const MIN: u64, const MAX: u64>(value: &str) -> Result<u64, String> {
    let parsed: u64 = value.parse().map_err(|_| format!("not a count: {value}"))?;
    if parsed < MIN || parsed > MAX {
        return Err(format!("must be between {MIN} and {MAX}"));
    }
    Ok(parsed)
}

fn startup_seconds(value: &str) -> Result<f64, String> {
    let value = seconds(value)?;
    if value <= 0.0 || value > 300.0 {
        return Err("startup seconds must be greater than zero and at most 300".to_owned());
    }
    Ok(value)
}
fn wait_idle_seconds(value: &str) -> Result<f64, String> {
    let value = seconds(value)?;
    if value <= 0.0 || value > 3600.0 {
        return Err("wait-idle seconds must be greater than zero and at most 3600".to_owned());
    }
    Ok(value)
}
fn chat_delivery_seconds(value: &str) -> Result<f64, String> {
    let value = seconds(value)?;
    if value > 30.0 {
        return Err("chat delivery seconds must be at most 30".to_owned());
    }
    Ok(value)
}
fn positive_chat_delivery_seconds(value: &str) -> Result<f64, String> {
    let value = chat_delivery_seconds(value)?;
    if value == 0.0 {
        return Err("chat delivery seconds must be greater than zero".to_owned());
    }
    Ok(value)
}
fn environment_value(value: &str) -> Result<String, String> {
    environment_entries(&[value.to_owned()])
        .map(|entries| entries.into_iter().next().expect("one validated entry"))
        .map_err(|error| error.to_string())
}
fn stale_composer_duration(value: &str) -> Result<Duration, String> {
    crate::stale_composer::parse_duration(value)
}
/// `chat run --stale-prompt-cap`: the cap, or `None` when the escalation is off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StalePromptCap(Option<Duration>);
fn stale_prompt_cap_duration(value: &str) -> Result<StalePromptCap, String> {
    if value.trim() == "off" {
        return Ok(StalePromptCap(None));
    }
    crate::stale_composer::parse_duration(value)
        .map(|duration| StalePromptCap(Some(duration)))
        .map_err(|error| format!("{error}, or off"))
}
/// `chat run --owner-alarm-after`: the wait, or `None` when the alarm is off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OwnerAlarmAfter(Option<Duration>);
fn owner_alarm_duration(value: &str) -> Result<OwnerAlarmAfter, String> {
    if value.trim() == "off" {
        return Ok(OwnerAlarmAfter(None));
    }
    crate::stale_composer::parse_duration(value)
        .map(|duration| OwnerAlarmAfter(Some(duration)))
        .map_err(|error| format!("{error}, or off"))
}
/// `chat run --hold-replies-older-than`: the age bound, or `None` (`off`) when nothing is held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HoldRepliesOlderThan(Option<Duration>);
fn hold_replies_older_than(value: &str) -> Result<HoldRepliesOlderThan, String> {
    match value.trim() {
        "off" => Ok(HoldRepliesOlderThan(None)),
        "0" => Ok(HoldRepliesOlderThan(Some(Duration::ZERO))),
        value => crate::stale_composer::parse_duration(value)
            .map(|bound| HoldRepliesOlderThan(Some(bound)))
            .map_err(|error| format!("{error}, 0, or off")),
    }
}
/// `chat run --stall-restart-after`: the stall bound, or `None` when no watchdog runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StallRestartAfter(Option<Duration>);
fn stall_restart_after(value: &str) -> Result<StallRestartAfter, String> {
    crate::chat_service::parse_stall_restart_after(value).map(StallRestartAfter)
}
/// `chat run --reply-reminder-idle`: the idle time, or `None` when reminders are off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReplyReminderIdle(Option<Duration>);
fn reply_reminder_idle(value: &str) -> Result<ReplyReminderIdle, String> {
    crate::chat_service::parse_reply_reminder_idle(value).map(ReplyReminderIdle)
}
/// `chat run --reply-notice-tools`: the tool calls that bring a mid-turn notice, 0 for off.
fn reply_notice_tools(value: &str) -> Result<usize, String> {
    crate::chat_service::parse_reply_notice_tools(value)
}
/// `chat run --reply-notice-after`: how far past the input start the last counted tool call comes.
fn reply_notice_after(value: &str) -> Result<Duration, String> {
    crate::chat_service::parse_reply_notice_after(value)
}
fn chat_ignored_text_prefix(value: &str) -> Result<String, String> {
    crate::chat_runtime::validate_ignored_text_prefix(value)
        .map(|()| value.to_owned())
        .map_err(|error| error.to_string())
}
fn slack_format_value(value: &str) -> Result<crate::chat_runtime::SlackFormat, String> {
    crate::chat_runtime::SlackFormat::parse(value)
        .ok_or_else(|| "slack format must be markdown or converted".to_owned())
}
fn operation_uuid(value: &str) -> Result<String, String> {
    crate::chat_runtime::validate_operation_uuid(value)
        .map(|()| value.to_owned())
        .map_err(|error| error.to_string())
}
#[derive(Clone, Debug)]
struct GoalCommand(Vec<String>);
fn command_json(value: &str) -> Result<GoalCommand, String> {
    let command: Vec<String> = serde_json::from_str(value)
        .map_err(|error| format!("expected a JSON argv array: {error}"))?;
    if command.is_empty()
        || command
            .iter()
            .any(|value| value.is_empty() || value.contains('\0'))
    {
        return Err("command must contain nonempty arguments without NUL".to_owned());
    }
    Ok(GoalCommand(command))
}

/// The parser the real command line uses: clap's own tree, with the grouped
/// root listing [`crate::cli_help`] renders from it. Every subcommand keeps
/// clap's generated help, so this differs from `Cli::command()` at the top
/// level only.
fn cli_command() -> clap::Command {
    let mut command = Cli::command();
    command.build();
    let template = crate::cli_help::root_help_template(&command);
    command.help_template(template)
}

fn parse_cli(arguments: &[OsString]) -> Result<Cli, clap::Error> {
    let matches = cli_command().try_get_matches_from(arguments.iter().cloned())?;
    Cli::from_arg_matches(&matches)
}

/// Apply every `-C` in order, each relative to the one before it, as git
/// does. The message names the directory as it was typed, because that's the
/// spelling the caller has to fix.
fn apply_chdirs(directories: &[PathBuf]) -> Result<(), String> {
    for directory in directories {
        std::env::set_current_dir(directory).map_err(|error| {
            format!(
                "cannot change directory to '{}': {}",
                directory.display(),
                strerror_text(&error)
            )
        })?;
    }
    Ok(())
}

/// Take every `-C` out of the prefix, in order, and return the rest.
///
/// The scan knows only what the root parser accepts before the command,
/// the way the other edition's does. Help, version and `--userguide`
/// don't stop it, because the directory changes before any of them
/// answers; an unknown option, a value that's missing, a `--` or the
/// command word ends it, so clap reports those itself. A `-C` after one
/// of those endings therefore never reaches a command: clap refuses it,
/// or it was never an option. Words are bytes, not text, since a
/// directory needn't be UTF-8.
fn chdir_prefix(arguments: &[OsString]) -> (Vec<OsString>, Vec<PathBuf>) {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

    // Whether the parser would read this token as an option rather than
    // a value. There's no negative-number option here, so `-1` is a
    // value the other edition accepts, and it's a directory this scan
    // has to accept too.
    fn option_like(value: &[u8]) -> bool {
        let negative = value.first() == Some(&b'-')
            && (value.get(1).is_some_and(u8::is_ascii_digit)
                || (value.get(1) == Some(&b'.') && value.get(2).is_some_and(u8::is_ascii_digit)));
        value.len() > 1 && value[0] == b'-' && !negative
    }
    let value_options: Vec<&str> = GLOBAL_VALUE_OPTIONS
        .iter()
        .copied()
        .filter(|option| *option != "--chdir")
        .collect();
    let mut cleaned = Vec::new();
    let mut directories = Vec::new();
    let mut index = 0;
    while index < arguments.len() {
        let token = arguments[index].as_os_str().as_bytes();
        let chdir = token == b"-C" || token == b"--chdir";
        if chdir
            || value_options
                .iter()
                .any(|option| option.as_bytes() == token)
        {
            match arguments.get(index + 1) {
                Some(value) if !option_like(value.as_os_str().as_bytes()) => {
                    if chdir {
                        directories.push(PathBuf::from(value));
                    } else {
                        cleaned.extend_from_slice(&arguments[index..index + 2]);
                    }
                    index += 2;
                    continue;
                }
                _ => break,
            }
        }
        let attached = token
            .strip_prefix(b"--chdir=".as_slice())
            .or_else(|| token.strip_prefix(b"-C=".as_slice()))
            .or_else(|| {
                token
                    .strip_prefix(b"-C".as_slice())
                    .filter(|rest| !rest.is_empty())
            });
        if let Some(directory) = attached {
            directories.push(PathBuf::from(OsString::from_vec(directory.to_vec())));
        } else if value_options.iter().any(|option| {
            token
                .strip_prefix(option.as_bytes())
                .is_some_and(|rest| rest.first() == Some(&b'='))
        }) || matches!(
            token,
            b"--show-tokens" | b"-h" | b"--help" | b"-V" | b"--version" | b"--userguide"
        ) {
            cleaned.push(arguments[index].clone());
        } else {
            break;
        }
        index += 1;
    }
    cleaned.extend_from_slice(&arguments[index..]);
    (cleaned, directories)
}

/// The operating system's own words for a failure, without Rust's
/// ` (os error N)` tail: the other edition prints the system's own
/// error text, and the two should refuse a bad `-C` in the same sentence.
fn strerror_text(error: &io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => text
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&text)
            .to_owned(),
        None => text,
    }
}

/// The top-level name to put in an `agentctl-error/v1` document, when the
/// command is one of the core reads and the caller asked for `--json`.
///
/// The set is these commands and no others. `--json` is per command rather
/// than global, because a global would collide with the subcommand fields
/// that already own the name, and `tail --json` is a verbatim event stream
/// rather than a document. A parse error never reaches here, so it stays
/// clap's prose with its suggestions.
fn json_read_command(command: &Commands) -> Option<&'static str> {
    let (name, json) = match command {
        Commands::Capabilities(value) => ("capabilities", value.json),
        Commands::Profiles(value) => ("profiles", value.json),
        Commands::List(value) => ("list", value.json),
        Commands::Status(value) => ("status", value.json),
        Commands::Doctor(value) => ("doctor", value.json),
        Commands::Read(value) => ("read", value.json),
        Commands::Receipt(value) => ("receipt", value.json),
        Commands::Tree(value) => ("tree", value.json),
        Commands::History(value) => ("history", value.json),
        Commands::Requests(value) => ("requests", value.json),
        _ => return None,
    };
    json.then_some(name)
}

/// The message and exit status a JSON error document carries, or `None` where
/// the failure already has a document of its own. An undelivered send prints
/// its outcome, and an output failure means standard output is what broke, so
/// neither gains a second document.
fn json_failure(failure: &Failure) -> Option<(String, i32)> {
    Some(match failure {
        Failure::Agent(error) if error.undelivered().is_some() => return None,
        Failure::Agent(error) => (error.to_string(), error.exit_code()),
        Failure::Stop(failure) => (failure.error.to_string(), failure.error.exit_code()),
        Failure::Usage(message) => (message.clone(), 2),
        Failure::Output(_) => return None,
        Failure::Chat(error) => (error.to_string(), error.exit_code()),
        Failure::Inbox(error) => (error.to_string(), error.exit_code()),
    })
}

/// `document` with its `schema` field, when the caller asked for `--json`.
/// The field replaces any schema the document already carried — a status row
/// brings its record's, and the versioned contract names the document rather
/// than the record inside it — and nothing else differs. Without the flag
/// nothing changes at all: the default documents are what scripts already
/// parse, so `--json` is the versioned contract beside them rather than a
/// change to them.
fn with_schema(mut document: Value, schema: &str, json: bool) -> Value {
    if json {
        if let Some(object) = document.as_object_mut() {
            object.insert("schema".to_owned(), json!(schema));
        }
    }
    document
}

/// An absolute spelling of `path`, with `.` dropped and nothing else
/// folded. A `..` stays, because the kernel doesn't fold it lexically
/// either: through `link -> /elsewhere/sub`, `link/../reg` is
/// `/elsewhere/reg`, and popping the link would name a registry beside
/// the caller that the manager never opened. Discovery deliberately
/// doesn't resolve a symlink, so the registry a listing names should be
/// the spelling the caller can recognise, `..` and all.
fn absolute_lexical(path: &Path) -> PathBuf {
    // A caller naming a registry gets it back as spelled, even from a
    // working directory that was deleted under this process, so that
    // case keeps the relative spelling rather than inventing a root.
    crate::units::absolute_from(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        path,
    )
}

/// Run the canonical CLI with arguments excluding the executable name.
pub fn main<I: IntoIterator<Item = OsString>>(arguments: I) -> i32 {
    main_with_environment(arguments, &|name| std::env::var(name).ok())
}

/// Run the CLI reading the agentcloud context variables through `environment`, so tests can
/// model running inside or outside an agentcloud session without mutating process state.
pub(crate) fn main_with_environment<I: IntoIterator<Item = OsString>>(
    arguments: I,
    environment: &dyn Fn(&str) -> Option<String>,
) -> i32 {
    if std::env::var_os(crate::relay::HOST_MARKER_ENV).is_some() {
        // Consume the marker: the host entry runs the send through this
        // same entry point, and must not relay a second time.
        std::env::remove_var(crate::relay::HOST_MARKER_ENV);
        return crate::relay::host_entry();
    }
    let raw_arguments: Vec<OsString> = arguments.into_iter().collect();
    if raw_arguments.first().and_then(|value| value.to_str()) == Some("--chat-launch-gate") {
        let gate_arguments: Vec<String> = raw_arguments[1..]
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        return crate::chat_launch::gate_main(&gate_arguments);
    }
    if raw_arguments.first().and_then(|value| value.to_str()) == Some("__runner") {
        // The headless runtime's presentation wrapper re-executes the
        // current binary as `__runner NAME` (#545
        // rust-primary-agentctl-chat-readers), so this binary must host
        // the runner it stages or every headless migration would roll
        // back unidentified. Not a subcommand: the runtime dispatcher
        // owns its usage and staging environment, and the wrapper
        // already carries the runtime home, so no registry is resolved
        // and no layout migration runs here.
        let runner_arguments: Vec<String> = raw_arguments
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        return crate::foreign::cli::main(&runner_arguments);
    }
    // `-C` first, before the parser, the registry or anything else
    // reads the working directory. Clap answers `--help` and `--version`
    // as errors and reports a bad later word itself, so leaving the
    // change until after a successful parse made those answers come
    // from a directory the caller didn't ask for, and the editions
    // disagreed about what "before anything else" means. It's a real
    // change, for every command: `agentctl -C /nope quickstart` says
    // the directory doesn't exist rather than printing the guide, an
    // absolute `-C` rescues a deleted working directory only if nothing
    // has read it yet, and a relayed `send` captures the working
    // directory into its frame below, so the frame names the directory
    // the caller asked for. The scan strips what it applied, so no
    // later code folds the chain in a second time.
    let (raw_arguments, directories) = chdir_prefix(&raw_arguments);
    if let Err(message) = apply_chdirs(&directories) {
        eprintln!("agentctl: {message}");
        return 2;
    }
    let arguments: Vec<OsString> = std::iter::once(OsString::from("agentctl"))
        .chain(raw_arguments)
        .collect();
    if let Some(command) = python_only_command(&arguments) {
        eprintln!(
            "agentctl: {command} is implemented only by the Python edition of agentctl; \
             run it with the Python agentctl (for example DAGRUN_ENGINE=python)"
        );
        return 2;
    }
    let mut args = match parse_cli(&arguments) {
        Ok(args) => args,
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            if code != 0 {
                if let Some(context) = partial_stop_context(&arguments, environment) {
                    print_stop_recovery(&context, &RecoveryAction::Doctor);
                }
            }
            return code;
        }
    };
    // The prefix scan stripped every `-C` it applied, so this is empty
    // on any command line clap accepts. It stays so a shape the scan
    // couldn't place can never run from the wrong directory quietly.
    if let Err(message) = apply_chdirs(&args.chdir) {
        eprintln!("agentctl: {message}");
        return 2;
    }
    set_tokens_shown(args.show_tokens);
    // One registry resolution for every command (#1169 slot-registry-discovery): explicit
    // --registry, then AGENTCTL_REGISTRY, then the nearest ancestor .agentctl. A few commands
    // keep the raw value: skill install and codex-goal refuse --registry outright (their guard
    // compares against the default), restore-teams deliberately has no discovery — a bare
    // .agentctl there must stay "no filter", never the enclosing team's registry — and
    // services team-pin never guesses the team it deploys (#3109), so its bare default stays
    // bare for run_services to refuse by name.
    if !matches!(
        args.command,
        Some(Commands::Skill(_) | Commands::CodexGoal(_) | Commands::RestoreTeams(_))
    ) && !matches!(
        &args.command,
        Some(Commands::Services(services)) if matches!(services.command, ServicesCommand::TeamPin(_))
    ) {
        args.registry = crate::chat_lookup::resolve_registry(&args.registry, environment);
    }
    if let Some(Commands::Send(send)) = &args.command {
        if crate::relay::box_kind() == Some(crate::relay::BoxKind::Slot) {
            if args.herdr_bin != Path::new("herdr") {
                eprintln!(
                    "agentctl send: refused: relay does not carry a caller-chosen --herdr-bin; \
                     the host resolves Herdr itself"
                );
                eprintln!("remedy: drop --herdr-bin or run the send outside the slot box");
                return 3;
            }
            let text = if send.to_manager || send.to_children {
                match send.prompt.read() {
                    Ok(Some(text)) => text,
                    Ok(None) => match &send.name {
                        Some(text) if !text.trim().is_empty() => text.clone(),
                        _ => {
                            eprintln!("agentctl: send --to-manager/--to-children requires prompt text or --file");
                            return 2;
                        }
                    },
                    Err(message) => {
                        eprintln!("agentctl: {message}");
                        return 2;
                    }
                }
            } else {
                match send.prompt.read() {
                    Ok(Some(text)) => text,
                    Ok(None) => {
                        eprintln!("agentctl: send requires prompt text or --file");
                        return 2;
                    }
                    Err(message) => {
                        eprintln!("agentctl: {message}");
                        return 2;
                    }
                }
            };
            let target = if send.to_manager {
                crate::relay::SendTarget::ToManager
            } else if send.to_children {
                crate::relay::SendTarget::ToChildren
            } else {
                match &send.name {
                    Some(name) => crate::relay::SendTarget::Name { name: name.clone() },
                    None => {
                        eprintln!("agentctl: send requires a NAME, --to-manager, or --to-children");
                        return 2;
                    }
                }
            };
            let frame = crate::relay::SendFrame {
                v: 1,
                verb: "send".to_owned(),
                cwd: std::env::current_dir()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                registry: args.registry.to_string_lossy().into_owned(),
                agentctl_agent_env: environment("AGENTCTL_AGENT"),
                target,
                text,
                message_id: send.message_id.clone(),
                supersede_key: send.supersede_key.clone(),
                model: send.model.clone(),
                queue_only: send.queue_only,
                urgent: send.urgent,
                boundary_wait: send.boundary_wait,
                ttl: send.ttl,
                deadline: send.deadline,
                ready_timeout: send.delivery.ready_timeout,
                working_timeout: send.delivery.working_timeout,
                max_attempts: send.delivery.max_attempts,
                deliver_while_working: send.delivery.deliver_while_working,
                // The file was read here, in the box; the host
                // revalidates the line and authorizes the sender its
                // relay proof names.
                raw_slash: send.raw_slash,
            };
            return crate::relay::shim(&frame);
        }
    }
    // `StopContext` makes the registry and a Herdr path with a directory
    // in it absolute against the directory the command runs in, so the
    // recovery stays exact for a caller still standing where they typed
    // `-C`. Every printed command goes through there.
    let stop_context = matches!(&args.command, Some(Commands::Stop(_)))
        .then(|| StopContext::new(&args.registry, &args.herdr_bin));
    let service_log = args.writes_service_log();
    // Lifecycle commands extend the agents' session lineage (#686 agent-turnover).
    let lineage = args
        .command
        .as_ref()
        .and_then(lineage_action)
        .map(|action| crate::lineage::Observation::before(&args.registry, action));
    let json_command = args.command.as_ref().and_then(json_read_command);
    let outcome = run(args, environment);
    if let Some(observation) = lineage {
        for warning in observation.after(matches!(outcome, Ok(0))) {
            eprintln!("{warning}");
        }
    }
    // A core read asked for JSON answers a runtime failure with one
    // document on standard output, so a script never has to scrape prose to
    // learn what went wrong. The message still goes to standard error and
    // the exit status doesn't move, because a human in a terminal shouldn't
    // have to read JSON either. This keys off `Err`, never off the exit
    // status: a doctor that isn't clean, an incomplete listing, a receipt
    // and the rest already print their own document and return `Ok(code)`,
    // and an error envelope would destroy that answer.
    if let (Err(failure), Some(command)) = (&outcome, json_command) {
        if let Some((message, code)) = json_failure(failure) {
            print_failure(service_log, format_args!("{message}"));
            if let Err(output) = write_json(&json!({
                "schema": "agentctl-error/v1",
                "command": command,
                "error": message,
                "exit_code": code,
            })) {
                print_failure(service_log, format_args!("cannot write output: {output}"));
                return 1;
            }
            return code;
        }
    }
    match outcome {
        Ok(code) => code,
        Err(Failure::Agent(error)) => emit_agent_failure(
            service_log,
            &error,
            stop_context.as_ref(),
            &RecoveryAction::Doctor,
        ),
        Err(Failure::Stop(failure)) => emit_agent_failure(
            service_log,
            &failure.error,
            stop_context.as_ref(),
            &failure.recovery,
        ),
        Err(Failure::Usage(error)) => {
            if let Some(context) = &stop_context {
                print_failure(service_log, format_args!("{}", stop_reason(&error)));
                print_stop_recovery(context, &RecoveryAction::Doctor);
            } else {
                print_failure(service_log, format_args!("{error}"));
            }
            2
        }
        Err(Failure::Output(error)) => {
            print_failure(service_log, format_args!("cannot write output: {error}"));
            if let Some(context) = &stop_context {
                print_stop_recovery(context, &RecoveryAction::Doctor);
            }
            1
        }
        Err(Failure::Chat(error)) => {
            print_failure(service_log, format_args!("{error}"));
            if let Some(context) = &stop_context {
                print_stop_recovery(context, &RecoveryAction::Doctor);
            }
            // 78 for a permanent chat run startup configuration
            // failure, 1 otherwise (#3094 bridge-herdr-path).
            error.exit_code()
        }
        Err(Failure::Inbox(error)) => {
            print_failure(service_log, format_args!("{error}"));
            if let Some(context) = &stop_context {
                print_stop_recovery(context, &RecoveryAction::Doctor);
            }
            error.exit_code()
        }
    }
}

// Commands only the Python edition implements. This edition refuses them
// with exit status 2 and names the Python opt-in, instead of Clap's
// unrecognised-subcommand error. None remain (#545
// rust-primary-agentctl-chat-readers); the lists stay because the editions
// check parses them against validation/editions.json.
const PYTHON_ONLY_COMMANDS: [&str; 0] = [];
const PYTHON_ONLY_CHAT_COMMANDS: [&str; 0] = [];
// Options before a command whose value is the following argument. `-C` is
// the odd one: it isn't global, so the scan takes `--chdir` and every short
// spelling only at the top level, where clap takes them.
const GLOBAL_VALUE_OPTIONS: [&str; 11] = [
    "--chdir",
    "--registry",
    "--state",
    "--herdr-bin",
    "--term-backend",
    "--tmux-bin",
    "--tmux-socket",
    "--agentcloudctl-bin",
    "--agentterm-bin",
    "--agentcloud-url",
    "--from-session",
];

// The display name of the Python-only command in `arguments` (program name first), if any.
// Anything the scan does not recognise is left for Clap to judge.
fn python_only_command(arguments: &[OsString]) -> Option<String> {
    python_only_command_in(arguments, &PYTHON_ONLY_COMMANDS, &PYTHON_ONLY_CHAT_COMMANDS)
}

// [`python_only_command`] over lists a test can fill, since the real ones are
// empty and an empty list can't show that an option doesn't hide a command.
fn python_only_command_in(
    arguments: &[OsString],
    commands: &[&str],
    chat_commands: &[&str],
) -> Option<String> {
    fn next_command(
        arguments: &[OsString],
        mut index: usize,
        top_level: bool,
    ) -> Option<(&str, usize)> {
        while index < arguments.len() {
            let token = arguments[index].to_str()?;
            if token == "--" {
                // Clap reads the next word in the (sub)command position.
                index += 1;
                return arguments
                    .get(index)
                    .and_then(|word| word.to_str())
                    .map(|word| (word, index));
            }
            if top_level && token == "-C" {
                index += 2;
                continue;
            }
            if top_level && token.starts_with("-C") && token.len() > 2 {
                // `-CDIR` and `-C=DIR` carry the directory in the token.
                index += 1;
                continue;
            }
            if let Some(option) = token.strip_prefix("--") {
                if matches!(option, "help" | "version") {
                    // Clap answers these itself and never reaches a subcommand.
                    return None;
                }
                if !top_level && (option == "chdir" || option.starts_with("chdir=")) {
                    // Clap refuses `-C` after the command, so the scan leaves
                    // that shape to clap rather than looking past it.
                    return None;
                }
                if option.contains('=') || matches!(option, "userguide" | "show-tokens") {
                    index += 1;
                } else if GLOBAL_VALUE_OPTIONS.contains(&token) {
                    index += 2;
                } else {
                    return None;
                }
            } else if token.starts_with('-') && token != "-" {
                return None;
            } else {
                return Some((token, index));
            }
        }
        None
    }

    let (command, index) = next_command(arguments, 1, true)?;
    if command == "help" {
        // `agentctl help <command>`: the word after `help` names the command.
        let (target, target_index) = next_command(arguments, index + 1, false)?;
        if commands.contains(&target) {
            return Some(target.to_owned());
        }
        if target == "chat" {
            let (subcommand, _) = next_command(arguments, target_index + 1, false)?;
            if chat_commands.contains(&subcommand) {
                return Some(format!("chat {subcommand}"));
            }
        }
        return None;
    }
    if commands.contains(&command) {
        return Some(command.to_owned());
    }
    if command == "chat" {
        let (subcommand, subcommand_index) = next_command(arguments, index + 1, false)?;
        if chat_commands.contains(&subcommand) {
            return Some(format!("chat {subcommand}"));
        }
        if subcommand == "help" {
            let (target, _) = next_command(arguments, subcommand_index + 1, false)?;
            if chat_commands.contains(&target) {
                return Some(format!("chat {target}"));
            }
        }
    }
    None
}

fn partial_stop_context(
    arguments: &[OsString],
    environment: &dyn Fn(&str) -> Option<String>,
) -> Option<StopContext> {
    let matches = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(arguments.iter().cloned())
        .ok()?;
    if matches.subcommand_name() != Some("stop") {
        return None;
    }
    // The prefix scan applied and stripped every `-C` it could place,
    // so the working directory already is where the command runs. One
    // still standing here sat behind a word the scan couldn't place,
    // and folding it in by hand would guess at a directory the kernel
    // never entered: the recovery promises an exact command or none.
    if matches
        .get_many::<PathBuf>("chdir")
        .is_some_and(|mut values| values.next().is_some())
    {
        return None;
    }
    let registry = matches
        .get_one::<PathBuf>("registry")
        .map_or(Path::new(".agentctl"), PathBuf::as_path);
    let herdr_bin = matches
        .get_one::<PathBuf>("herdr_bin")
        .map_or(Path::new("herdr"), PathBuf::as_path);
    // The real entry point's resolution, not the bare default joined
    // onto the working directory. Without the environment and the
    // upward walk, a nested start would name a `.agentctl` discovery
    // never chose, and the same command without the bad word opens the
    // project's registry instead.
    let registry = crate::chat_lookup::resolve_registry(registry, environment);
    Some(StopContext::new(&registry, herdr_bin))
}

fn print_stop_recovery(context: &StopContext, recovery: &RecoveryAction) {
    eprintln!("Recovery command: {}", context.command(recovery));
}

fn emit_agent_failure(
    service_log: bool,
    error: &AgentError,
    stop_context: Option<&StopContext>,
    recovery: &RecoveryAction,
) -> i32 {
    if let Some(message) = error.undelivered() {
        if let Err(output) = write_json(
            &json!({"outcome": error.outcome().map(QueueOutcome::as_str), "message_id": message.message_id, "artifact": message.artifact, "error": error.to_string(), "safe_to_retry": error.safe_to_retry(), "still_queued": error.still_queued(), "resend": error.resend()}),
        ) {
            print_failure(service_log, format_args!("{output}"));
            if let Some(context) = stop_context {
                print_stop_recovery(context, recovery);
            }
            return 1;
        }
    }
    if let Some(context) = stop_context {
        print_failure(service_log, format_args!("{}", stop_reason(error)));
        print_stop_recovery(context, recovery);
    } else if error.undelivered().is_none() {
        print_failure(service_log, format_args!("{error}"));
    }
    error.exit_code()
}

impl Cli {
    /// Whether standard error is the chat bridge service log: `chat run` and its stop helper.
    fn writes_service_log(&self) -> bool {
        matches!(
            &self.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::Run(_) | ChatCommand::GracefulStopMain(_),
            }))
        )
    }
}

/// Print the final error line. In the service log it starts with the UTC time, like every other
/// service log line, so the log shows when the service stopped as well as why.
fn print_failure(service_log: bool, message: std::fmt::Arguments<'_>) {
    if service_log {
        crate::chat_service::service_log(format_args!("agentctl: {message}"));
    } else {
        eprintln!("agentctl: {message}");
    }
}

/// One-line text of a [`Failure`], for a per-child delivery summary (#1904).
fn failure_message(error: &Failure) -> String {
    match error {
        Failure::Agent(error) => error.to_string(),
        Failure::Stop(error) => error.to_string(),
        Failure::Usage(message) => message.clone(),
        Failure::Output(error) => error.to_string(),
        Failure::Chat(error) => error.to_string(),
        Failure::Inbox(error) => error.to_string(),
    }
}

enum Failure {
    Agent(AgentError),
    Stop(StopFailure),
    Usage(String),
    Output(io::Error),
    Chat(crate::chat_service::ChatServiceError),
    Inbox(crate::inbox::InboxError),
}
impl From<AgentError> for Failure {
    fn from(error: AgentError) -> Self {
        Self::Agent(error)
    }
}
impl From<StopFailure> for Failure {
    fn from(error: StopFailure) -> Self {
        Self::Stop(error)
    }
}
/// Resolve the Herdr binary without PATH alone (#742): an explicit path wins, then the
/// `herdr` key of profiles.json, then the team folder's `bin/herdr`.
fn resolve_herdr_bin(registry: &Path, given: &Path) -> PathBuf {
    if given.components().count() > 1 {
        return given.to_path_buf();
    }
    if let Ok(Some(configured)) = crate::profiles::herdr_for_registry(registry) {
        return PathBuf::from(configured);
    }
    if let Some(team) = registry.parent().map(|root| root.join("bin").join("herdr")) {
        if team.is_file() {
            return team;
        }
    }
    given.to_path_buf()
}

static SHOW_TOKENS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn tokens_shown() -> bool {
    SHOW_TOKENS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn set_tokens_shown(shown: bool) {
    SHOW_TOKENS.store(shown, std::sync::atomic::Ordering::Relaxed);
}

/// Replace every record-token value in a printed JSON tree with its marker,
/// classifying by meaning: token keys and token lists (the takeover nonce
/// included), stored error text, archive paths, and any collected token
/// embedded in another string such as a runtime home under an archive.
pub(crate) fn redact_token_value_tree(value: &mut Value) {
    // Classification is by meaning, not by an enumerated key list
    // (#2743 r6): a key whose normalized form ends in `token` holds a
    // token, one ending in `tokens` holds a token list, a revive
    // `chain` list holds generation tokens, and any other key naming
    // a token holds one when its value has the loader-valid token
    // charset. The takeover nonce is a token value like any other:
    // nothing needs it printed.
    fn normalized(key: &str) -> String {
        key.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }
    fn loader_valid(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 80
            && !value.starts_with("sha256:")
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }
    // A value already in marker form (#2874 recipient stamps, receipts) is public by
    // construction: collecting it as a token would mark the marker itself.
    fn is_marker(value: &str) -> bool {
        value.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 12
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    }
    fn is_token_key(key: &str) -> bool {
        normalized(key).ends_with("token")
    }
    fn is_token_list_key(key: &str) -> bool {
        normalized(key).ends_with("tokens")
    }
    fn is_stored_error_key(key: &str) -> bool {
        matches!(
            key,
            "error"
                | "detail"
                | "message"
                | "delivery_error"
                | "last_error"
                | "reason"
                | "warning"
                | "startup_warning"
        )
    }
    fn collect(value: &Value, _parent: &str, tokens: &mut Vec<String>, ids: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if is_token_key(key) {
                        if let Some(token) =
                            item.as_str().filter(|t| !t.is_empty() && !is_marker(t))
                        {
                            tokens.push(token.to_owned());
                        }
                    } else if is_token_list_key(key) {
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| !is_marker(t)) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    } else if key == "chain" {
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    } else if normalized(key).contains("token") {
                        if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                            tokens.push(token.to_owned());
                        }
                        if let Some(items) = item.as_array() {
                            for item in items {
                                if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                                    tokens.push(token.to_owned());
                                }
                            }
                        }
                    }
                    if matches!(
                        key.as_str(),
                        "message_id" | "session" | "session_id" | "request_id" | "goal_message_id"
                    ) {
                        if let Some(id) = item.as_str().filter(|v| v.len() >= 8) {
                            ids.push(id.to_owned());
                        }
                    }
                    collect(item, key, tokens, ids);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, _parent, tokens, ids);
                }
            }
            _ => {}
        }
    }
    // Replace every boundary-delimited occurrence of a known token
    // with its marker, whatever its length (#2743 r7): a short
    // generation like 200-2 is a token when the document carries it.
    // Boundaries keep substring collisions (x200-2) readable.
    fn replace_known(text: &str, token: &str) -> String {
        if token.is_empty() || !text.contains(token) {
            return text.to_owned();
        }
        // '-' delimits (worker-<token> replaces); alphanumerics do not.
        let boundary =
            |c: Option<char>| !matches!(c, Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit());
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(token) {
            let before = rest[..at].chars().next_back();
            let after = rest[at + token.len()..].chars().next();
            out.push_str(&rest[..at]);
            if boundary(before) && boundary(after) {
                out.push_str(&crate::subagents::token_marker(token));
            } else {
                out.push_str(token);
            }
            rest = &rest[at + token.len()..];
        }
        out.push_str(rest);
        out
    }
    fn scrub_string(text: &str, tokens: &[String], name: Option<&str>) -> String {
        let mut out = text.to_owned();
        for token in tokens {
            out = replace_known(&out, token);
        }
        // An archive component NAME-<token> in archive context (a path
        // through archive/, a registry-relative archive/ row, or an
        // "archived as" evidence entry): the segment after the agent's
        // own name is a token by construction and masks regardless of
        // shape, except NAME-stale-<record sha256>, which holds a
        // digest and stays readable.
        if let Some(name) = name {
            if !name.is_empty() {
                let prefix = format!("{name}-");
                let mut rebuilt = String::with_capacity(out.len());
                let mut rest = out.as_str();
                while let Some(at) = rest.find(&prefix) {
                    let after = &rest[at + prefix.len()..];
                    let token_len = after
                        .find(|c: char| {
                            c.is_whitespace() || matches!(c, '/' | ')' | ']' | '"' | '\'')
                        })
                        .unwrap_or(after.len());
                    let candidate = &after[..token_len];
                    let archive_context = &rest[..at] == "archive/"
                        || rest[..at].ends_with("/archive/")
                        || rest[..at].ends_with("archived as ");
                    let stale_digest = candidate.strip_prefix("stale-").is_some_and(|digest| {
                        digest.len() == 64
                            && digest
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    });
                    let (token, suffix) = match candidate.strip_suffix("-adopt-failed") {
                        Some(token) => (token, "-adopt-failed"),
                        None => (candidate, ""),
                    };
                    if archive_context
                        && !stale_digest
                        && !token.is_empty()
                        && !token.starts_with("sha256:")
                    {
                        rebuilt.push_str(&rest[..at + prefix.len()]);
                        rebuilt.push_str(&crate::subagents::token_marker(token));
                        rebuilt.push_str(suffix);
                        rest = &after[token_len..];
                    } else {
                        rebuilt.push_str(&rest[..at + prefix.len()]);
                        rest = after;
                    }
                }
                rebuilt.push_str(rest);
                out = rebuilt;
            }
        }
        // Token-bearing path contexts anywhere in the string (stored
        // error text naming .revives/<token>/new, journal paths, and
        // the like) mask fail-closed through the shared scan.
        if [
            ".revives/",
            ".renames/",
            ".abandoned/",
            "archive/",
            "archived as ",
        ]
        .iter()
        .any(|needle| out.contains(needle))
        {
            out = crate::subagents::display_token_shapes(&out);
        }
        out
    }
    // Prose can embed a token value, so the shared scan masks
    // token-shaped runs there. Identifier values from the same document
    // stay exact: a message id is not a token, whatever its shape.
    fn shape_scanned(scrubbed: String, ids: &[String]) -> String {
        let mut protected = scrubbed;
        for (index, id) in ids.iter().enumerate() {
            protected = protected.replace(id.as_str(), &format!("\u{e000}{index}\u{e001}"));
        }
        let mut scanned = crate::subagents::display_token_shapes(&protected);
        for (index, id) in ids.iter().enumerate() {
            scanned = scanned.replace(&format!("\u{e000}{index}\u{e001}"), id.as_str());
        }
        scanned
    }
    fn walk(
        value: &mut Value,
        parent: &str,
        name: Option<String>,
        tokens: &[String],
        ids: &[String],
    ) {
        match value {
            Value::Object(map) => {
                let read_document =
                    map.get("schema").and_then(Value::as_str) == Some("agentctl-read/v1");
                let own = map
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| map.get("agent").and_then(Value::as_str).map(str::to_owned))
                    .or(name);
                for (key, item) in map.iter_mut() {
                    if is_token_key(key) {
                        if let Some(token) =
                            item.as_str().filter(|t| !t.is_empty() && !is_marker(t))
                        {
                            *item = Value::String(crate::subagents::token_marker(token));
                            continue;
                        }
                    }
                    if is_token_list_key(key) || key == "chain" || normalized(key).contains("token")
                    {
                        if let Some(items) = item.as_array_mut() {
                            for entry in items.iter_mut() {
                                if let Some(token) = entry.as_str().filter(|t| {
                                    !is_marker(t) && (is_token_list_key(key) || loader_valid(t))
                                }) {
                                    *entry = Value::String(crate::subagents::token_marker(token));
                                } else {
                                    walk(entry, key, own.clone(), tokens, ids);
                                }
                            }
                            continue;
                        }
                    }
                    if normalized(key).contains("token") {
                        if let Some(token) = item.as_str().filter(|t| loader_valid(t)) {
                            *item = Value::String(crate::subagents::token_marker(token));
                            continue;
                        }
                    }
                    if read_document && key == "text" {
                        // A read document carries no token key for the
                        // collector to learn from, and plain terminal
                        // text is exactly where a token sits in prose.
                        // Only this document's text is shape-scanned: an
                        // MCP result carries a whole rendered document
                        // under `text`, and a message id inside it isn't
                        // a token.
                        if let Some(text) = item.as_str() {
                            *item = Value::String(shape_scanned(
                                scrub_string(text, tokens, own.as_deref()),
                                ids,
                            ));
                            continue;
                        }
                    }
                    walk(item, key, own.clone(), tokens, ids);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, parent, name.clone(), tokens, ids);
                }
            }
            // Identifier fields are keyed by name, never by value shape:
            // a message or session ID stays exact even if it resembles
            // a token.
            Value::String(text)
                if !matches!(
                    parent,
                    "message_id" | "session" | "session_id" | "request_id" | "goal_message_id"
                ) =>
            {
                let scrubbed = scrub_string(text, tokens, name.as_deref());
                *text = if is_stored_error_key(parent) {
                    shape_scanned(scrubbed, ids)
                } else {
                    scrubbed
                };
            }
            Value::String(_) => {}
            _ => {}
        }
    }
    let mut tokens = Vec::new();
    let mut ids = Vec::new();
    collect(value, "", &mut tokens, &mut ids);
    tokens.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    tokens.dedup();
    ids.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    ids.dedup();
    walk(value, "", None, &tokens, &ids);
}

/// The first file named `name` in a directory of `path`, as an absolute
/// path judged from `cwd`.
///
/// A relative PATH entry — `bin`, or the empty entry that means the
/// current directory — names a file only from where this command
/// stands, so the candidate is made absolute before it's even looked
/// at. A unit that carried `bin/herdr` would otherwise run whatever
/// that spelling meant beside the user manager, and `unit_path` would
/// refuse it first anyway.
fn executable_on_path(name: &Path, path: &std::ffi::OsStr, cwd: &Path) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|directory| crate::units::absolute_from(cwd, &directory.join(name)))
        .find(|candidate| candidate.is_file())
}

/// The Herdr executable a unit runs: a bare name looked up on PATH,
/// else the path made absolute (the `install-units` rule, shared with
/// `tabs enable`).
fn unit_herdr_path(given: &Path) -> Result<PathBuf, Failure> {
    if given.components().count() == 1 {
        let cwd = std::env::current_dir().map_err(|error| Failure::Usage(error.to_string()))?;
        std::env::var_os("PATH")
            .and_then(|path| executable_on_path(given, &path, &cwd))
            .ok_or_else(|| {
                Failure::Usage(format!(
                    "{} is not on PATH; pass --herdr-bin with an absolute path",
                    given.display()
                ))
            })
    } else {
        std::path::absolute(given).map_err(|error| Failure::Usage(error.to_string()))
    }
}

/// The harness binary a manual headless unit pins (#3328 review):
/// the recorded harness's own binary as the installer's PATH finds
/// it, or nothing when no headless record stands yet. Pinning
/// whatever `claude` stood there gave Muse and Pi units a
/// `--claude-bin` naming Claude Code, which `run-headless` then ran
/// boxed under the wrong adapter; a name with no record keeps the
/// installer's PATH in the unit and guesses no binary at all.
fn headless_unit_binary(harness: Option<&str>, path: Option<&str>, cwd: &Path) -> Option<PathBuf> {
    let binary = crate::headless::adapter::adapter_for(harness?)?.default_binary();
    executable_on_path(Path::new(binary), std::ffi::OsStr::new(path?), cwd)
}

/// Where `tabs enable` writes units without `--dest`.
fn default_unit_dest() -> Result<PathBuf, Failure> {
    unit_dest_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

/// The unit destination from the XDG and home values: a relative
/// `XDG_CONFIG_HOME` is ignored (the XDG specification requires
/// absolute paths), so the destination never silently becomes a
/// misleading relative directory.
fn unit_dest_from(
    xdg_config_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, Failure> {
    if let Some(config) = xdg_config_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(config.join("systemd/user"));
    }
    let home = home
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Failure::Usage("HOME is not set; pass --dest DIR".to_owned()))?;
    Ok(PathBuf::from(home).join(".config/systemd/user"))
}

/// The watch health file a tabs command reads: `--state-dir` names the
/// watch state directory itself, as `watch --state-dir` does.
fn tabs_health_path(state_dir: Option<&Path>) -> Option<PathBuf> {
    match state_dir {
        Some(dir) => Some(dir.join("health.json")),
        None => crate::restore::default_watch_health_path(),
    }
}

/// Name journal-bearing bridges unchecked in a tabs check (#3085).
/// Their targets and bindings ranked nobody, so the order cannot
/// prove clean while one stands, a complete archive a claim still
/// names included.
pub(crate) fn note_unchecked_journals_in_tabs_check(
    report: &mut crate::tab_gardening::CheckReport,
    registry: &Path,
) {
    let unchecked = crate::tab_order::journal_unchecked_for_registry(registry);
    report.document["unchecked_bridges"] = json!(unchecked);
    if unchecked.is_empty() {
        return;
    }
    let evidence = format!(
        "deregistration journals stand, so bridge targets and bindings there are \
         unchecked: {}",
        unchecked.join("; ")
    );
    let fix = "finish or repair the deregistration, or remove the claim naming a complete \
               archive, then rerun agentctl tabs check";
    if let Some(unproven) = report.document["unproven"].as_array_mut() {
        unproven.push(json!({
            "name": "bridge-journal-unchecked", "evidence": evidence, "fix": fix,
        }));
    }
    if report.exit_code == 0 {
        report.exit_code = 2;
    }
    report.document["ok"] = json!(false);
    let mut lines: Vec<String> = report.text.lines().map(str::to_owned).collect();
    lines.pop();
    lines.push(format!(
        "unproven bridge-journal-unchecked: {evidence} (fix: {fix})"
    ));
    lines.push(format!(
        "agentctl tabs check: {} (own workspace {}, runner {})",
        if report.exit_code == 1 {
            "violations found"
        } else {
            "cannot prove the workspace clean"
        },
        report.document["own_workspace"]
            .as_str()
            .unwrap_or("unresolved"),
        report.document["runner"]["via"].as_str().unwrap_or("none")
    ));
    report.text = lines.join("\n");
}

/// One JSON document as the CLI prints it: pretty, with generation
/// tokens redacted unless `--show-tokens` was given. Every `--json`
/// command routes through here, so none can leak a token by rendering
/// its own text.
pub(crate) fn render_json(value: &impl Serialize, show_tokens: bool) -> io::Result<String> {
    if show_tokens {
        Ok(format!("{}\n", serde_json::to_string_pretty(value)?))
    } else {
        let mut tree = serde_json::to_value(value)?;
        redact_token_value_tree(&mut tree);
        Ok(format!("{}\n", serde_json::to_string_pretty(&tree)?))
    }
}

fn write_json(value: &impl Serialize) -> io::Result<()> {
    let mut output = io::stdout().lock();
    output.write_all(render_json(value, tokens_shown())?.as_bytes())
}

fn write_text(text: &str) -> io::Result<()> {
    let mut output = io::stdout().lock();
    output.write_all(text.as_bytes())?;
    output.flush()
}

/// Read standard input with the byte bound of a `--file` input (#1240 chat-file-delete):
/// `--file -` reads stdin, for `chat reply` and `chat publish`.
fn read_stdin_bounded(maximum: usize, label: &str) -> Result<Vec<u8>, String> {
    let limit = u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1);
    let mut bytes = Vec::with_capacity(maximum.saturating_add(1));
    io::stdin()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read standard input: {error}"))?;
    if bytes.len() > maximum {
        return Err(format!("{label} exceeds {maximum} UTF-8 bytes"));
    }
    Ok(bytes)
}

/// The `--file` a successful `chat reply` or `chat publish` removes once its text is
/// durably stored (#1240): `None` for `--keep-file` and for stdin (`--file -`). Only a
/// regular file the caller owns may be removed: a symlink, another kind of file, or a
/// file of another uid refuses the command before anything is stored, file kept.
fn removable_chat_file(file: &Path, keep_file: bool) -> Result<Option<PathBuf>, Failure> {
    if keep_file || file == Path::new("-") {
        return Ok(None);
    }
    let refused = |reason: &str| {
        Failure::Usage(format!(
            "chat message file {} {reason}; it was kept (use --keep-file to keep any file)",
            file.display()
        ))
    };
    let metadata = fs::symlink_metadata(file)
        .map_err(|error| Failure::Usage(format!("cannot read {}: {error}", file.display())))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(refused("is not a regular file"));
    }
    // SAFETY: geteuid takes no arguments and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(refused("is not owned by the caller"));
    }
    Ok(Some(file.to_path_buf()))
}

/// Remove a stored message file (#1240) and say so; a removal that fails is named on
/// standard error without failing a command whose text is already stored.
fn remove_chat_file(file: &Path) {
    match fs::remove_file(file) {
        Ok(()) => eprintln!("removed {}", file.display()),
        Err(error) => eprintln!(
            "agentctl: could not remove {} after storing its text: {error}",
            file.display()
        ),
    }
}

/// The lineage action of a lifecycle command; `None` for everything else, dry runs included.
fn lineage_action(command: &Commands) -> Option<crate::lineage::Action> {
    use crate::lineage::Action;
    Some(match command {
        Commands::Start(value) => Action::Start(value.agent.name.clone()),
        Commands::Adopt(value) => Action::Adopt(value.name.clone()),
        Commands::AttachSelf(value) => Action::Adopt(value.agent.name.clone()),
        Commands::RetireStaleRegistration(value) if !value.dry_run => {
            Action::Retire(value.agent.name.clone())
        }
        Commands::Stop(value) => Action::Stop(value.agent.name.clone()),
        Commands::Revive(value) if !value.dry_run => Action::Revive(value.name.clone()),
        Commands::Rename(value) => Action::Rename(value.agent.name.clone(), value.new_name.clone()),
        Commands::Restore(value) if !value.dry_run => Action::Restore,
        Commands::Takeover(value) => Action::Takeover(value.agent.name.clone()),
        Commands::Handback(value) => Action::Handback(value.agent.name.clone()),
        Commands::BindSession(value) => Action::Bind(value.agent.name.clone()),
        Commands::BindProfile(value) => Action::Bind(value.agent.name.clone()),
        Commands::RebindSlot(value) => Action::Bind(value.name.clone()),
        Commands::Anchor(value) => Action::Bind(value.agent.name.clone()),
        Commands::Replace(value) if !value.dry_run => {
            Action::Replace(value.name.clone(), value.new_name.clone())
        }
        _ => return None,
    })
}

/// How long a send to a headless agent waits for the model to start the input: `--queue-only`
/// returns once the input is journaled and the wrapper woken (#2330), anything else waits up to
/// `--ready-timeout`.
fn headless_send_wait(queue_only: bool, ready_timeout: Duration) -> Duration {
    if queue_only {
        Duration::ZERO
    } else {
        ready_timeout
    }
}

/// The exit status a headless send's outcome earns (#3091), the same
/// codes `agentctl receipt` uses: 0 delivered, 75 pending, 76
/// possibly submitted, 65 cancelled, 1 unknown. `--queue-only` asks
/// only for a durable enqueue, so its pending is the success it
/// asked for; a quarantine, a cancellation or a vanished item is
/// not, queue-only or not.
fn headless_send_exit(outcome: crate::agent::QueueOutcome, queue_only: bool) -> i32 {
    use crate::agent::QueueOutcome;
    match outcome {
        QueueOutcome::Delivered => 0,
        QueueOutcome::Pending if queue_only => 0,
        QueueOutcome::Pending => 75,
        QueueOutcome::PossiblySubmitted => 76,
        QueueOutcome::Cancelled => 65,
        QueueOutcome::Unknown => 1,
    }
}

/// One exit status for a send that reached several agents: the worst
/// outcome wins, where unknown outranks a quarantine, which outranks
/// a cancellation, which outranks a wait.
fn worst_send_exit(codes: &[i32]) -> i32 {
    let rank = |code: i32| match code {
        1 => 4,
        76 => 3,
        65 => 2,
        75 => 1,
        _ => 0,
    };
    codes
        .iter()
        .copied()
        .max_by_key(|code| rank(*code))
        .unwrap_or(0)
}

/// A drain's exit (#3091 review). A headless drain exits by the
/// outcome its settle computed, as a send does: a cancelled-only
/// drain used to exit 0, and one holding both a quarantine and a
/// remainder exited 75, because `blocked` was read first. An
/// interactive drain keeps its codes, with a quarantine outranking
/// a remainder there too.
fn drain_exit(headless: bool, result: &crate::agent::QueueResult) -> i32 {
    if headless {
        return headless_send_exit(result.outcome, false);
    }
    if !result.unknown.is_empty() {
        1
    } else if !result.quarantined.is_empty() {
        76
    } else if result.blocked.is_some() {
        75
    } else if !result.cancelled.is_empty() && result.delivered.is_empty() {
        65
    } else {
        0
    }
}

/// Largest hook input read from stdin, in bytes.
const LEAN_HOOK_INPUT_LIMIT: u64 = 4 * 1024 * 1024;

/// `agentctl lean-hook` (#2322): decide one PreToolUse call of a coordinator-lean agent. A deny
/// prints the PreToolUse decision; a pass prints nothing; an input it cannot read fails, which
/// the settings' `|| exit 2` turns into a blocked call.
fn read_hook_input(name: &str) -> Result<Value, Failure> {
    use std::io::Read as _;
    let failed = |message: String| Failure::Agent(AgentError::Delivery(message));
    let mut text = String::new();
    std::io::stdin()
        .take(LEAN_HOOK_INPUT_LIMIT)
        .read_to_string(&mut text)
        .map_err(|error| failed(format!("{name}: cannot read the hook input: {error}")))?;
    serde_json::from_str(&text)
        .map_err(|error| failed(format!("{name}: the hook input is not JSON: {error}")))
}

/// `agentctl command-guard-hook` (#2994): decide one PreToolUse call of a
/// guarded agent. The registry is read only to name the lane coordinator
/// in a refusal; an unreadable registry still refuses, unnamed.
fn run_command_guard_hook(
    registry: &Path,
    herdr_bin: &Path,
    value: &CommandGuardHook,
) -> Result<i32, Failure> {
    let failed = |message: String| Failure::Agent(AgentError::Delivery(message));
    let input = read_hook_input("command-guard-hook")?;
    let roots = crate::command_guard::Roots::new(
        &value.protected_roots,
        &value.allowed_roots,
        value.own_folder.as_deref(),
    );
    let decision = crate::command_guard::decide(&input, None, &roots)
        .map_err(|error| failed(format!("command-guard-hook: {error}")))?;
    // Only a refusal reads the registry, to name the coordinator.
    let decision = if matches!(decision, crate::lean::Decision::Deny(_)) {
        let client = HerdrClient::with_executable("direct", herdr_bin).ok();
        let coordinator = client
            .as_ref()
            .and_then(|client| ManagedAgents::new(client, registry).ok())
            .and_then(|manager| manager.manager_target(&value.agent).ok())
            .map(|(name, _)| name);
        crate::command_guard::decide(&input, coordinator.as_deref(), &roots)
            .map_err(|error| failed(format!("command-guard-hook: {error}")))?
    } else {
        decision
    };
    if let Some(output) = decision.output() {
        write_json(&output).map_err(Failure::Output)?;
    }
    Ok(0)
}

fn run_lean_hook(registry: &Path, herdr_bin: &Path, value: &LeanHook) -> Result<i32, Failure> {
    let failed = |message: String| Failure::Agent(AgentError::Delivery(message));
    let input = read_hook_input("lean-hook")?;
    let policy = crate::lean::HookPolicy {
        agent: value.agent.clone(),
        registry: registry.display().to_string(),
        bash_timeout_seconds: value.bash_timeout,
        lanes: value.lanes.clone(),
        extra_commands: value
            .extra_commands
            .iter()
            .map(|command| command.split_whitespace().map(str::to_owned).collect())
            .collect(),
    };
    let own_lane = |target: &str| -> bool {
        HerdrClient::with_executable("direct", herdr_bin)
            .ok()
            .and_then(|client| {
                ManagedAgents::new(&client, registry)
                    .ok()
                    .map(|manager| manager.manages(&value.agent, target))
            })
            .unwrap_or(false)
    };
    let decision = crate::lean::decide(&input, &policy, &own_lane)
        .map_err(|error| failed(format!("lean-hook: {error}")))?;
    if let Some(output) = decision.output() {
        write_json(&output).map_err(Failure::Output)?;
    }
    Ok(0)
}

fn run_pacing(registry: &Path, value: &Pacing) -> Result<i32, Failure> {
    let state_dir = crate::agent_watch::watch_agents_state_dir(&value.state_dir)
        .ok_or_else(|| {
            Failure::Usage(
                "pacing needs --state-dir: neither $XDG_STATE_HOME nor $HOME names a state directory"
                    .to_owned(),
            )
        })?;
    let report = crate::pacing::report(
        registry,
        &state_dir,
        value.days,
        agent_queue::queue::unix_seconds(),
    )
    .map_err(Failure::Usage)?;
    write_json(&report).map_err(Failure::Output)?;
    Ok(0)
}

fn run_history(registry: &Path, value: &History) -> Result<i32, Failure> {
    if let Some(session) = &value.session {
        let owners = crate::lineage::session_owners(registry, session).map_err(Failure::Usage)?;
        let found = owners["owners"]
            .as_array()
            .is_some_and(|list| !list.is_empty());
        if value.json {
            write_json(&with_schema(
                owners.clone(),
                "agentctl-history-session/v1",
                true,
            ))
            .map_err(Failure::Output)?;
        } else if found {
            for owner in owners["owners"].as_array().into_iter().flatten() {
                println!(
                    "{}  token {}  ({})",
                    owner["name"].as_str().unwrap_or("?"),
                    if tokens_shown() {
                        owner["token"].as_str().unwrap_or("?").to_owned()
                    } else {
                        crate::subagents::token_marker(owner["token"].as_str().unwrap_or("?"))
                    },
                    owner["source"].as_str().unwrap_or("?")
                );
            }
        } else {
            eprintln!(
                "agentctl history: no agent in {} ran session {session}",
                registry.display()
            );
        }
        return Ok(i32::from(!found));
    }
    let name = value
        .name
        .as_deref()
        .expect("clap requires NAME or --session");
    let history = crate::lineage::history(registry, name, value.all).map_err(Failure::Usage)?;
    let found = history["entries"]
        .as_array()
        .is_some_and(|list| !list.is_empty());
    if value.json {
        write_json(&with_schema(history, "agentctl-history/v1", true)).map_err(Failure::Output)?;
    } else {
        print!(
            "{}",
            crate::lineage::render_showing(&history, tokens_shown())
        );
    }
    Ok(i32::from(!found))
}

/// Whether an agent's record says it is headless, so an event log can still
/// appear. Anything else — an interactive mode, a foreign adoption, or a
/// record that cannot be read — will never write one.
fn tail_record_is_headless(directory: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(directory.join("agent.json")) else {
        return false;
    };
    let Ok(record) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    record["adapter"].as_str() == Some(crate::headless::ADAPTER)
        && record["mode"].as_str() != Some("interactive")
}

/// `agentctl tail NAME`: read the agent's event log without touching the agent.
/// The real option tables for reading a service unit's agentctl arguments: the long options that
/// take a value at each subcommand path, global options included.
struct CliOptionTables;

impl crate::services::discover::OptionTables for CliOptionTables {
    fn canonical(&self, name: &str) -> String {
        let command = Cli::command();
        let canonical = command
            .get_arguments()
            .find(|argument| {
                argument
                    .get_all_aliases()
                    .is_some_and(|aliases| aliases.contains(&name))
            })
            .and_then(|argument| argument.get_long())
            .unwrap_or(name)
            .to_owned();
        canonical
    }

    fn value_options(&self, path: &[&str]) -> std::collections::HashSet<String> {
        let mut command = Cli::command();
        command.build();
        let mut current = &command;
        for name in path {
            match current.find_subcommand(name) {
                Some(subcommand) => current = subcommand,
                None => return std::collections::HashSet::new(),
            }
        }
        current
            .get_arguments()
            .filter(|argument| argument.get_action().takes_values())
            .flat_map(|argument| {
                argument
                    .get_long()
                    .into_iter()
                    .chain(argument.get_all_aliases().unwrap_or_default())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

/// The first file named `name` in a directory of PATH, as an absolute
/// path: the builds that run it don't run where this command stands.
fn on_path(name: &str) -> Option<PathBuf> {
    executable_on_path(
        Path::new(name),
        &std::env::var_os("PATH")?,
        &std::env::current_dir().ok()?,
    )
}

/// A team pin names its team (#3109): the bare `.agentctl` global
/// default is not a team, and neither the environment nor an
/// ancestor directory may choose one for a deployer. A registry in
/// the current directory is spelled `./.agentctl`.
fn team_pin_named_registry(registry: &Path) -> Result<(), Failure> {
    if registry == Path::new(".agentctl") {
        return Err(Failure::Usage(
            "services team-pin needs --registry DIR: a team pin never guesses its team from the environment or an ancestor directory (spell a registry here ./.agentctl)".to_owned(),
        ));
    }
    Ok(())
}

fn run_services(registry: &Path, value: Services) -> Result<i32, Failure> {
    if matches!(value.command, ServicesCommand::TeamPin(_)) {
        team_pin_named_registry(registry)?;
    }
    let failed = |message: String| Failure::Agent(AgentError::Delivery(message));
    let absolute =
        |path: &Path| std::path::absolute(path).map_err(|error| Failure::Usage(error.to_string()));
    let root = match &value.root {
        Some(root) => absolute(root)?,
        None => crate::services::default_root().ok_or_else(|| {
            Failure::Usage("neither XDG_STATE_HOME nor HOME is set; pass --root".to_owned())
        })?,
    };
    let host = crate::services::host::SystemHost {
        systemctl: value.systemctl,
        systemd_run: value.systemd_run,
    };
    let registry = absolute(registry)?;
    match value.command {
        ServicesCommand::TurnoverNotify(notify) => {
            crate::services::turnover::run_turnover_notify(notify.to.as_deref(), &notify.agent)
                .map_err(failed)
        }
        ServicesCommand::Userguide => {
            print!("{}", crate::SERVICES_USER_GUIDE);
            Ok(0)
        }
        ServicesCommand::Transients(transients) => {
            use crate::services::transients as tr;
            if let Some(path) = &transients.check {
                let saved = tr::load(&absolute(path)?).map_err(failed)?;
                let report = tr::check(&host, &transients.cgroup_root, &saved).map_err(failed)?;
                if transients.json {
                    write_json(&report.document).map_err(Failure::Output)?;
                } else {
                    write_text(&report.text).map_err(Failure::Output)?;
                }
                return Ok(report.exit_code);
            }
            let units = tr::collect(&host, &transients.cgroup_root).map_err(failed)?;
            let document = tr::record(&units, tr::now_seconds(&host));
            let mut text = tr::listing(&units);
            if let Some(path) = &transients.save {
                let path = absolute(path)?;
                tr::save(&path, &document).map_err(failed)?;
                text.push_str(&format!("saved to {}\n", path.display()));
            }
            if transients.json {
                write_json(&document).map_err(Failure::Output)?;
            } else {
                write_text(&text).map_err(Failure::Output)?;
            }
            Ok(0)
        }
        ServicesCommand::List(list) => {
            let (document, text) =
                crate::services::list(&host, &CliOptionTables, &registry, &root).map_err(failed)?;
            if list.json {
                write_json(&document).map_err(Failure::Output)?;
            } else {
                write_text(&text).map_err(Failure::Output)?;
            }
            Ok(0)
        }
        ServicesCommand::Build(build) => {
            let checkout = match build.from {
                Some(checkout) => absolute(&checkout)?,
                None => match std::env::var_os(crate::build_info::CHECKOUT_ENV)
                    .filter(|value| !value.is_empty())
                {
                    Some(checkout) => PathBuf::from(checkout),
                    None => {
                        let output = std::process::Command::new("git")
                            .args(["rev-parse", "--show-toplevel"])
                            .output()
                            .map_err(|error| failed(format!("cannot run git: {error}")))?;
                        if !output.status.success() {
                            return Err(Failure::Usage(
                                "not inside a Git checkout; pass --from CHECKOUT".to_owned(),
                            ));
                        }
                        PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
                    }
                },
            };
            let cargo = match build.cargo {
                Some(cargo) => cargo,
                None => on_path("cargo")
                    .or_else(|| {
                        std::env::var_os("HOME")
                            .map(|home| PathBuf::from(home).join(".cargo/bin/cargo"))
                            .filter(|cargo| cargo.is_file())
                    })
                    .ok_or_else(|| {
                        Failure::Usage(
                            "cargo is not on PATH or in ~/.cargo/bin; pass --cargo".to_owned(),
                        )
                    })?,
            };
            let work_dir = match build.work_dir {
                Some(directory) => absolute(&directory)?,
                None => std::env::temp_dir(),
            };
            let document = crate::services::build(
                &host,
                &crate::services::snapshot::BuildOptions {
                    root,
                    checkout,
                    revision: build.revision,
                    cargo,
                    work_dir,
                    keep_work: build.keep_work,
                },
            )
            .map_err(failed)?;
            write_json(&document).map_err(Failure::Output)?;
            Ok(0)
        }
        ServicesCommand::Refresh(refresh) => {
            let snapshot = crate::services::snapshot::select(&root, refresh.snapshot.as_deref())
                .map_err(failed)?;
            let drop_in_dir = match refresh.drop_in_dir {
                Some(directory) => absolute(&directory)?,
                None => crate::services::default_drop_in_dir().ok_or_else(|| {
                    Failure::Usage(
                        "neither XDG_CONFIG_HOME nor HOME is set; pass --drop-in-dir".to_owned(),
                    )
                })?,
            };
            let options = crate::services::refresh::RefreshOptions {
                snapshot,
                only: refresh.only,
                dry_run: refresh.dry_run,
                force: refresh.force,
                health_timeout: Duration::from_secs(refresh.health_timeout),
                health_timeouts: parse_health_timeouts(&refresh.health_timeout_for)?,
                continue_after_rollback: false,
                headless_wait: Duration::from_secs(refresh.headless_wait),
                refreshes_dir: root.join("refreshes"),
                links_dir: crate::services::snapshot::links_dir(&root),
                drop_in_dir,
                interrupted: None,
                pin_check: None,
                defer_check: None,
                allow_reload: refresh.allow_reload,
                // A plain refresh leaves bridge.json alone (#3109).
                outbound_moves: std::collections::BTreeMap::new(),
            };
            // From here an interrupt, a hangup or a termination request no longer kills the
            // command between stopping a service and starting or restoring it: the service in
            // hand is finished (or rolled back) and the rest are not attempted.
            let mut options = options;
            if !options.dry_run {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                for signal in [
                    signal_hook::consts::SIGINT,
                    signal_hook::consts::SIGTERM,
                    signal_hook::consts::SIGHUP,
                ] {
                    signal_hook::flag::register(signal, std::sync::Arc::clone(&flag)).map_err(
                        |error| failed(format!("cannot handle signal {signal}: {error}")),
                    )?;
                }
                options.interrupted = Some(flag);
            }
            let report =
                crate::services::refresh(&host, &CliOptionTables, &registry, &root, &options)
                    .map_err(failed)?;
            if refresh.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code)
        }
        ServicesCommand::Prune(prune) => {
            let global_binary = match prune.global_binary {
                Some(path) if path.is_empty() => None,
                Some(path) => Some(absolute(Path::new(&path))?),
                None => std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local/bin/agentctl")),
            };
            let report = crate::services::prune::prune(
                &host,
                &CliOptionTables,
                &crate::services::prune::PruneOptions {
                    root,
                    keep_newest: prune.keep,
                    apply: prune.apply,
                    global_binary,
                },
            )
            .map_err(failed)?;
            if prune.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code)
        }
        ServicesCommand::TeamPin(pin) => {
            use crate::services::pinned;
            let mode = if pin.apply {
                pinned::TeamPinMode::Apply
            } else if pin.build {
                pinned::TeamPinMode::Build
            } else if pin.declare {
                pinned::TeamPinMode::Declare
            } else {
                pinned::TeamPinMode::Status
            };
            let drop_in_dir = match pin.drop_in_dir {
                Some(directory) => absolute(&directory)?,
                None => crate::services::default_drop_in_dir().ok_or_else(|| {
                    Failure::Usage(
                        "neither XDG_CONFIG_HOME nor HOME is set; pass --drop-in-dir".to_owned(),
                    )
                })?,
            };
            let mut options = pinned::TeamPinOptions {
                registry: registry.clone(),
                root,
                superproject: absolute(&pin.superproject)?,
                submodule: pin.submodule,
                source: pin.from.as_deref().map(absolute).transpose()?,
                mode,
                allow_uncovered: pin.allow_uncovered,
                drop_in_dir,
                cargo: pin.cargo.or_else(|| {
                    on_path("cargo").or_else(|| {
                        std::env::var_os("HOME")
                            .map(|home| PathBuf::from(home).join(".cargo/bin/cargo"))
                            .filter(|cargo| cargo.is_file())
                    })
                }),
                work_dir: match pin.work_dir {
                    Some(directory) => absolute(&directory)?,
                    None => std::env::temp_dir(),
                },
                keep_work: pin.keep_work,
                health_timeout: Duration::from_secs(pin.health_timeout),
                health_timeouts: parse_health_timeouts(&pin.health_timeout_for)?,
                headless_wait: Duration::from_secs(pin.headless_wait),
                allow_reload: pin.allow_reload,
                force: pin.force,
                interrupted: None,
                hostname: crate::subagents::local_hostname(),
            };
            if mode == pinned::TeamPinMode::Apply {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                for signal in [
                    signal_hook::consts::SIGINT,
                    signal_hook::consts::SIGTERM,
                    signal_hook::consts::SIGHUP,
                ] {
                    signal_hook::flag::register(signal, std::sync::Arc::clone(&flag)).map_err(
                        |error| failed(format!("cannot handle signal {signal}: {error}")),
                    )?;
                }
                options.interrupted = Some(flag);
            }
            let report = pinned::team_pin(&host, &CliOptionTables, &options).map_err(failed)?;
            if pin.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code)
        }
        ServicesCommand::Turnover(turnover) => {
            let checkout = match turnover.from {
                Some(checkout) => absolute(&checkout)?,
                None => match std::env::var_os(crate::build_info::CHECKOUT_ENV)
                    .filter(|value| !value.is_empty())
                {
                    Some(checkout) => PathBuf::from(checkout),
                    None => {
                        let output = std::process::Command::new("git")
                            .args(["rev-parse", "--show-toplevel"])
                            .output()
                            .map_err(|error| failed(format!("cannot run git: {error}")))?;
                        if !output.status.success() {
                            return Err(Failure::Usage(
                                "not inside a Git checkout; pass --from CHECKOUT".to_owned(),
                            ));
                        }
                        PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
                    }
                },
            };
            let cargo = match turnover.cargo {
                Some(cargo) => cargo,
                None => on_path("cargo")
                    .or_else(|| {
                        std::env::var_os("HOME")
                            .map(|home| PathBuf::from(home).join(".cargo/bin/cargo"))
                            .filter(|cargo| cargo.is_file())
                    })
                    .ok_or_else(|| {
                        Failure::Usage(
                            "cargo is not on PATH or in ~/.cargo/bin; pass --cargo".to_owned(),
                        )
                    })?,
            };
            let work_dir = match turnover.work_dir {
                Some(directory) => absolute(&directory)?,
                None => std::env::temp_dir(),
            };
            let drop_in_dir = match turnover.drop_in_dir {
                Some(directory) => absolute(&directory)?,
                None => crate::services::default_drop_in_dir().ok_or_else(|| {
                    Failure::Usage(
                        "neither XDG_CONFIG_HOME nor HOME is set; pass --drop-in-dir".to_owned(),
                    )
                })?,
            };
            let notify = match turnover.notify.as_deref() {
                Some(command) => Some(
                    crate::services::unit::shell_words(command)
                        .map_err(|error| {
                            Failure::Usage(format!("--notify cannot be read safely: {error}"))
                        })?
                        .into_iter()
                        .take_while(|word| !word.operator)
                        .map(|word| word.text)
                        .collect::<Vec<_>>(),
                ),
                None => None,
            };
            let global_binary = match turnover.global_binary {
                Some(path) if path.is_empty() => None,
                Some(path) => Some(absolute(Path::new(&path))?),
                None => std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local/bin/agentctl")),
            };
            let mut options = crate::services::turnover::TurnoverOptions {
                root: root.clone(),
                drop_in_dir,
                checkout,
                revision: turnover.revision,
                cargo,
                work_dir,
                keep_work: turnover.keep_work,
                report_only: turnover.report,
                dry_run: turnover.dry_run,
                health_timeout: Duration::from_secs(turnover.health_timeout),
                health_timeouts: parse_health_timeouts(&turnover.health_timeout_for)?,
                headless_wait: Duration::from_secs(turnover.headless_wait),
                notify,
                global_binary,
                interrupted: None,
                allow_reload: turnover.allow_reload,
                global_only: turnover.global_only,
                adopt_unknown_global: turnover.adopt_unknown_global,
                exclude_window: turnover.exclude_window,
            };
            if !options.report_only && !options.dry_run {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                for signal in [
                    signal_hook::consts::SIGINT,
                    signal_hook::consts::SIGTERM,
                    signal_hook::consts::SIGHUP,
                ] {
                    signal_hook::flag::register(signal, std::sync::Arc::clone(&flag)).map_err(
                        |error| failed(format!("cannot handle signal {signal}: {error}")),
                    )?;
                }
                options.interrupted = Some(flag);
            }
            let report = crate::services::turnover::turnover(&host, &CliOptionTables, &options)
                .map_err(failed)?;
            if turnover.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code)
        }
    }
}

/// Record this `tail --follow` process's Herdr tab as the agent's viewer tab
/// (#1225 workspace-goal-reconciler, Phase 1), when it runs inside Herdr
/// (`HERDR_TAB_ID` is set). Best-effort: a failure warns and never stops the
/// tail, and outside Herdr nothing is recorded.
fn record_tail_viewer(registry: &Path, herdr_bin: &Path, name: &str) {
    let Some(tab) = std::env::var_os("HERDR_TAB_ID").filter(|tab| !tab.is_empty()) else {
        return;
    };
    let tab = tab.to_string_lossy().into_owned();
    let recorded = HerdrClient::with_executable("direct", herdr_bin)
        .map_err(AgentError::from)
        .and_then(|client| {
            let manager = ManagedAgents::new(&client, registry)?;
            manager.set_viewer_tab_kind(name, Some(tab), Some("tail"))
        });
    if let Err(error) = recorded {
        eprintln!("agentctl tail: viewer tab not recorded for {name}: {error}");
    }
}

fn run_tail(registry: &Path, herdr_bin: &Path, value: Tail) -> Result<i32, Failure> {
    let name = &value.agent.name;
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(Failure::Usage(format!(
            "invalid agent name {name:?}: use 1-32 lowercase letters, digits, and hyphens"
        )));
    }
    let directory = agent_queue::registry::directory(registry, name)
        .map_err(|error| Failure::Usage(error.to_string()))?;
    if !directory.is_dir() {
        return Err(Failure::Usage(format!(
            "unknown agent {name:?} in {}; use list to inspect the registry",
            registry.display()
        )));
    }
    let events = crate::headless::events::directory(&directory);
    if !events.is_dir() {
        // --follow must refuse the same agents plain tail refuses: an
        // interactive or foreign agent will never write an event log, so
        // following one polls forever in silence (a stray `tail -f` tab
        // against a coordinator, 2026-10-29). Only a headless record may
        // be followed before its first event exists.
        if value.follow && tail_record_is_headless(&directory) {
            eprintln!("agentctl tail: waiting for {name}'s first event (no event log yet)");
        } else {
            return Err(Failure::Usage(format!(
                "agent {name:?} has no event log ({}); only headless agents write one",
                events.display()
            )));
        }
    }
    if value.follow {
        record_tail_viewer(registry, herdr_bin, name);
    }
    let terminal = io::stdout().is_terminal();
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
        || std::env::var_os("TERM").is_some_and(|value| value == "dumb");
    let options = crate::headless::tail::TailOptions {
        follow: value.follow,
        since: value.since,
        last: value.last,
        json: value.json,
        types: value.types,
        width: value.width.unwrap_or(100).max(20),
        auto_width: value.width.is_none() && terminal,
        pretty: value.pretty || (terminal && !no_color && !value.plain),
        tool_lines: value.tool_lines,
        at: value.at,
        ..crate::headless::tail::TailOptions::default()
    };
    let mut output = io::stdout().lock();
    let found = crate::headless::tail::run(&events, &options, &mut output, &|| false)
        .map_err(Failure::Output)?;
    if !found {
        eprintln!(
            "agentctl tail: no event {} in {name}'s log (pruned, or not yet written)",
            value.at.unwrap_or_default()
        );
        return Ok(1);
    }
    Ok(0)
}

/// `start --takes-reports A,B,C` as names (#3015): an empty item, a
/// duplicate, or a bad agent name refuses before anything starts.
fn parse_takes_reports(value: &str) -> Result<Vec<String>, Failure> {
    let mut names = Vec::new();
    for name in value.split(',') {
        if name.is_empty() {
            return Err(Failure::Agent(AgentError::Refused(
                "--takes-reports refused: the comma-separated list holds an empty name; \
                 spell it --takes-reports A,B,C"
                    .to_owned(),
            )));
        }
        crate::subagents::name(name).map_err(|error| {
            Failure::Agent(AgentError::Refused(format!(
                "--takes-reports refused: {name:?}: {error}"
            )))
        })?;
        if names.iter().any(|seen| seen == name) {
            return Err(Failure::Agent(AgentError::Refused(format!(
                "--takes-reports refused: agent {name:?} is named more than once"
            ))));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

/// Print a result's direct-report warnings on standard error (#3015),
/// beside the JSON field that carries them.
fn print_direct_report_warnings(result: &Value, field: &str) {
    if let Some(warnings) = result.get(field).and_then(Value::as_array) {
        for warning in warnings.iter().filter_map(Value::as_str) {
            eprintln!("agentctl: warning: {warning}");
        }
    }
}

/// After a successful `--as-coordinator` designation, replace a
/// result's direct-report warnings with the new root's (#3015): the
/// designation is what hangs every free-floating agent under it, so
/// warnings computed before it (adopt's, or attach-self's none) can
/// miss its span entirely.
fn refresh_direct_report_warnings_after_designation<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &crate::subagents::ManagedAgents<'_, A>,
    result: &mut Value,
    name: &str,
    as_coordinator: bool,
) {
    if !as_coordinator || result["coordinator"]["designated"] != true {
        return;
    }
    let root = result["coordinator"]["name"].as_str().unwrap_or(name);
    let warnings = manager.designated_direct_report_warnings(root);
    if warnings.is_empty() {
        if let Some(object) = result.as_object_mut() {
            object.remove("direct_report_warnings");
        }
    } else {
        result["direct_report_warnings"] = json!(warnings);
    }
}

/// Whether `command` changes agents' state, so that [`crate::registry_layout::auto_migrate`]
/// runs before it. Everything else, including every read, dry run, and service whose own writes
/// are not agents' state (chat, inbox, hold, progress), leaves the registry's layout alone.
fn writes_registry(command: &Commands) -> bool {
    match command {
        Commands::Restore(value) => {
            !value.dry_run
                && !((value.migrate_reports || value.migrate_watch_settings) && !value.apply)
        }
        Commands::Revive(value) => !value.dry_run,
        Commands::Replace(value) => !value.dry_run,
        Commands::Delegate(value) => !value.dry_run,
        // A dry-run move and the speaker list write nothing, layout
        // migration included; a real move and grant or revoke write.
        Commands::Org(value) => match &value.command {
            OrgCommand::Move(value) => !value.dry_run,
            OrgCommand::Speaker(value) => !matches!(value.command, OrgSpeakerCommand::List),
        },
        Commands::RetireStaleRegistration(value) => !value.dry_run,
        // prune-index is host-wide, like services prune: preview or apply,
        // it must not auto-migrate the caller's registry as a side effect.
        // A repair-reports audit writes nothing either (#3129).
        Commands::Coordinator(value) => match &value.command {
            CoordinatorCommand::Set(_) | CoordinatorCommand::Clear => true,
            CoordinatorCommand::RepairReports(value) => value.apply,
            CoordinatorCommand::Show | CoordinatorCommand::PruneIndex(_) => false,
        },
        Commands::Alias(value) => matches!(value.command, AliasCommand::Rm(_)),
        Commands::Team(value) => !matches!(
            value.command,
            TeamCommand::Verify(_) | TeamCommand::Manifest(_)
        ),
        Commands::Start(_)
        | Commands::Console(_)
        | Commands::Adopt(_)
        | Commands::AttachSelf(_)
        | Commands::Manage(_)
        | Commands::Set(_)
        | Commands::Purpose(_)
        | Commands::Move(_)
        | Commands::Rename(_)
        | Commands::Anchor(_)
        | Commands::Promote(_)
        | Commands::Stop(_)
        | Commands::Send(_)
        | Commands::Drain(_)
        | Commands::Failed(_)
        | Commands::RunHeadless(_)
        | Commands::SetEffort(_)
        | Commands::SetModel(_)
        | Commands::Interrupt(_)
        | Commands::Compact(_)
        | Commands::Cancel(_)
        | Commands::Answer(_)
        | Commands::Goal(_)
        | Commands::BindSession(_)
        | Commands::BindProfile(_)
        | Commands::RebindSlot(_)
        | Commands::Pause(_)
        | Commands::Reset(_)
        | Commands::Migrate(_)
        | Commands::Resume(_)
        | Commands::Turnover(_) => true,
        _ => false,
    }
}

fn plugin_discovery_required(command: &Commands) -> bool {
    matches!(command, Commands::Capabilities(_))
}

/// The production [`crate::blank_working::CoordinatorAlert`]: queue the
/// episode's one alert for the coordinator through the watcher's durable
/// notice path, the same queue `agentctl send` delivers through. The
/// message ID is derived from the agent and the episode's first sight, so
/// a retry after a crash queues nothing twice.
struct CoordinatorNotifier<'a> {
    notifier: crate::agent_watch::ManagedNotifier<'a, HerdrClient>,
}

impl crate::blank_working::CoordinatorAlert for CoordinatorNotifier<'_> {
    fn alert(
        &mut self,
        coordinator: &str,
        agent: &str,
        since: f64,
        minutes: f64,
    ) -> std::result::Result<String, String> {
        use crate::agent_watch::Notifier as _;
        let text = format!(
            "blank-working: {agent} has shown a blank terminal grid for {minutes:.1} minutes \
             (first seen at Unix {since:.0}) while its OSC title reports it working: the {state} \
             state, its harness renderer silent while the agent runs. A resize or redraw does not \
             restore it; restart the harness child-first with --resume. Inspect it with \
             `agentctl status {agent}` and `agentctl read {agent}`.",
            state = crate::submission::BLANK_GRID_STATE,
        );
        let message_id = format!("blank-working-{agent}-{since:.0}");
        self.notifier
            .notify(coordinator, &text, &message_id)
            .map_err(|error| error.to_string())
    }
}

/// The `--registry` filters of a `restore-teams` invocation, absolute.
/// The subcommand's repeatable `--registry` shares the global `--registry`
/// argument's identity (Clap requires unique long options per command), so
/// when no `--registry` is given anywhere the global default propagates in
/// as the sole value `.agentctl`. That propagated default is not a team
/// filter: dropping it keeps a filterless invocation a usage error instead
/// of an implicit restore of the current directory's registry. An operator
/// who means that registry spells it `./.agentctl` or absolute.
fn restore_teams_filters(raw: &[PathBuf]) -> Result<Vec<PathBuf>, Failure> {
    if raw == [Path::new(".agentctl")] {
        return Ok(Vec::new());
    }
    raw.iter()
        .map(|registry| {
            std::path::absolute(registry).map_err(|error| Failure::Usage(error.to_string()))
        })
        .collect()
}

/// The live-designated-coordinator refusal (#721). Its printed handover
/// retry carries the caller's `--keep-slot`, so copying it cannot re-hit
/// the slot gate the caller set aside (#3000).
fn coordinator_stop_refusal(name: &str, keep_slot: bool) -> String {
    format!(
        "refused: {name} is this registry's live designated coordinator; stopping it strands agent-teams delivery through this registry. Hand over first (`agentctl stop {name} --handover-to NEW{}`) or, if the loss is intended, add `--force-coordinator`. (A coordinator whose harness is gone, and the --retire-dead-adoption, --retire-dead-native and --recover-legacy-adoption paths, are not refused.)",
        if keep_slot { " --keep-slot" } else { "" }
    )
}

/// Why the designated-coordinator stop guard refused: a usage refusal, or
/// the designation write's own error. Each CLI maps it to its error type.
pub(crate) enum CoordinatorStopError {
    Usage(String),
    Agent(AgentError),
}

// #721/#3000: the designated-coordinator guard every Rust stop surface
// runs -- `agentctl stop` and the legacy `herdr-agent stop` alike, so the
// legacy CLI cannot stop (kept slot or not) a coordinator the main CLI
// refuses. Stopping the designated coordinator without a handover strands
// every agent-teams declaration delivering through this registry; refuse
// unless the designation moves first. Retiring a dead record (the
// --retire-dead-* and --recover-legacy-adoption paths `options` selects)
// or a coordinator whose harness is positively gone loses nothing more,
// so those go ahead with a warning when no handover is asked for, as does
// an explicit force. The name is judged through a rename alias, so an old
// name cannot slip past the designation that followed the agent. Answers
// whether the designation was handed over.
//
// `options` is the stop's whole options, built by each CLI before this
// runs (#3328 review). The guard used to take `--keep-slot` alone and
// preflight that, which left `--expected-token` and the rest to a stop
// that ran after the designation had already moved.
pub(crate) fn guard_designated_coordinator_stop<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    handover_to: Option<&str>,
    force_coordinator: bool,
    options: &mut StopOptions,
) -> std::result::Result<bool, CoordinatorStopError> {
    let dead_path = options.retire_dead_adoption
        || options.retire_dead_native
        || options.recover_legacy_adoption;
    let name = manager
        .canonical_name(name)
        .map_err(CoordinatorStopError::Agent)?;
    let is_coordinator = manager
        .designated_coordinator()
        .ok()
        .flatten()
        .is_some_and(|designated| designated == name);
    if !is_coordinator {
        return Ok(false);
    }
    if let Some(new) = handover_to {
        if manager
            .canonical_name(new)
            .map_err(CoordinatorStopError::Agent)?
            == name
        {
            return Err(CoordinatorStopError::Usage(
                "--handover-to must name a different agent than the one being stopped".to_owned(),
            ));
        }
        // Whether the old lane can stop is judged before anything
        // moves (#3328 review), with every option the stop takes and
        // on a dead-record path too, whose exact-byte guards are the
        // likeliest of all to refuse. The designation then goes first,
        // so team delivery never resolves to the stopped agent. It
        // stays on NEW even if the stop then fails: a failed stop may
        // have closed the old pane already, and NEW is live either way.
        let token = manager
            .stop_preflight(&name, options)
            .map_err(CoordinatorStopError::Agent)?;
        // Pinning the generation the preflight judged means a
        // replacement that wins the gap can't be the lane this
        // command retires. The explicit dead and turn-runner routes
        // already refused above without the caller's own token.
        if options.expected_token.is_none() {
            options.expected_token = Some(token);
        }
        let designation = manager
            .coordinator_set(new)
            .map_err(CoordinatorStopError::Agent)?;
        print_direct_report_warnings(&designation, "direct_report_warnings");
        eprintln!(
            "agentctl stop: handed the coordinator designation over to {new} before stopping {name}"
        );
        Ok(true)
    } else if force_coordinator || dead_path || manager.harness_dead(&name) {
        eprintln!(
            "agentctl stop: WARNING: stopping designated coordinator {name} without a handover; inter-team delivery through this registry has no live target until `agentctl coordinator set NEW` runs"
        );
        Ok(false)
    } else {
        Err(CoordinatorStopError::Usage(coordinator_stop_refusal(
            &name,
            options.keep_slot,
        )))
    }
}

/// The note a stop that failed after a handover prints, on either CLI.
pub(crate) fn note_handover_kept_after_failed_stop(name: &str, new: Option<&str>) {
    eprintln!(
        "agentctl stop: the stop failed; the coordinator designation stays on {} (handing it back could give team delivery to a coordinator the failed stop half-closed). If {name} should keep coordinating, run `agentctl coordinator set {name}`",
        new.unwrap_or("NEW")
    );
}

fn run(args: Cli, environment: &dyn Fn(&str) -> Option<String>) -> Result<i32, Failure> {
    if args.userguide {
        print!("{}", crate::USER_GUIDE);
        return Ok(0);
    }
    let Some(command) = args.command else {
        // Bare `agentctl` is `agentctl --help`, byte for byte: the grouped
        // long help clap prints for `--help`, with nothing added.
        cli_command().print_long_help().map_err(Failure::Output)?;
        return Ok(0);
    };
    // The coordinator-lean hook runs before every tool call of a lean agent: it reads
    // records only for a send or interrupt, and touches nothing else (#2322).
    let command = match command {
        Commands::LeanHook(value) => return run_lean_hook(&args.registry, &args.herdr_bin, &value),
        Commands::CommandGuardHook(value) => {
            return run_command_guard_hook(&args.registry, &args.herdr_bin, &value)
        }
        other => other,
    };
    // Directory and manifest I/O is lazy. Session-control commands never inspect the user plugin
    // home; capability inspection and an actual plugin runtime startup own discovery.
    let plugin_inventory = plugin_discovery_required(&command).then(crate::plugins::discover);
    if matches!(
        command,
        Commands::Chat(_)
            | Commands::Inbox(_)
            | Commands::Restore(_)
            | Commands::RestoreTeams(_)
            | Commands::Team(_)
            | Commands::Watch(_)
            | Commands::WatchAgents(_)
            | Commands::Health(_)
            | Commands::InstallUnits(_)
    ) {
        // These remain Herdr services on the tmux backend too; refuse an
        // explicitly selected tmux here rather than silently driving Herdr.
        // A merely detected tmux (no Herdr installed) falls through so the
        // Herdr client reports its usual not-found error.
        let (selected, explicit) = crate::term::select_backend(
            args.term_backend.as_deref(),
            environment,
            &args.registry,
            &args.herdr_bin,
            &args.tmux_bin,
        )
        .map_err(AgentError::from)?;
        if explicit && selected == term_backend::BackendKind::Tmux {
            return Err(Failure::Usage(
                "this command is a Herdr service and does not run on the tmux terminal backend; \
                 select Herdr with --term-backend herdr"
                    .to_owned(),
            ));
        }
    }
    // A binary that names its build commit is checked against the team's pinned agent-utils
    // checkout (AGENT_UTILS_CHECKOUT), by reading files only: warn on a mismatch, and refuse to
    // change agents' state unless AGENTCTL_ALLOW_STALE=1.
    match crate::build_info::staleness(crate::build_info::SOURCE_COMMIT, environment) {
        Ok(None) => {}
        Ok(Some(stale)) => {
            eprintln!("{}", stale.warning());
            if writes_registry(&command)
                && environment(crate::build_info::ALLOW_STALE_ENV).as_deref() != Some("1")
            {
                return Err(Failure::Agent(AgentError::Delivery(stale.refusal())));
            }
        }
        Err(reason) => eprintln!(
            "agentctl: warning: cannot compare this binary with {}: {reason}",
            crate::build_info::CHECKOUT_ENV
        ),
    }
    if writes_registry(&command) {
        // New writes use layout 2, and whatever layout-1 agents are idle move first (#593
        // registry-agents-subdir).
        if let Some(notice) = crate::registry_layout::auto_migrate(&args.registry, environment) {
            eprintln!("{notice}");
        }
    }
    match command {
        Commands::KillPid(value) => {
            let registry = args.registry.clone();
            match crate::kill_pid::run_kill_pid(
                value.pid,
                &value.expect_cmdline,
                value.expect_start,
                &value.signal,
                &registry,
            ) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "pid": report.pid,
                            "signal": report.signal_name,
                            "comm": report.comm,
                            "cmdline_sha256": report.cmdline_sha256,
                            "starttime": report.starttime,
                            "cwd": report.cwd,
                            "log": report.log_path.display().to_string(),
                        })
                    );
                    return Ok(0);
                }
                Err(error) => {
                    eprintln!("agentctl kill-pid: refused: {error}");
                    return Ok(1);
                }
            }
        }
        Commands::MigrateLayout(value) => {
            let report = crate::registry_layout::migrate(
                &args.registry,
                crate::registry_layout::MigrateOptions {
                    apply: value.apply,
                    wait: Duration::from_secs_f64(value.wait),
                },
            )?;
            write_json(&report).map_err(Failure::Output)?;
            let unsettled = report["left"]
                .as_array()
                .is_some_and(|left| !left.is_empty())
                || report["conflicts"]
                    .as_array()
                    .is_some_and(|conflicts| !conflicts.is_empty());
            return Ok(i32::from(unsettled));
        }
        Commands::Coordinator(Coordinator {
            command: CoordinatorCommand::PruneIndex(value),
        }) => {
            // Host-wide, before backend selection and any manager: the
            // registries in question are gone, and the caller may have no
            // registry or Herdr (#724 agentctl-test-host-index).
            let report = crate::subagents::prune_host_index(value.apply)?;
            write_json(&report).map_err(Failure::Output)?;
            let failed = report["failed"]
                .as_array()
                .is_some_and(|failed| !failed.is_empty());
            return Ok(i32::from(failed));
        }
        Commands::Capabilities(value) => {
            let (selected, _explicit) = crate::term::select_backend(
                args.term_backend.as_deref(),
                environment,
                &args.registry,
                &args.herdr_bin,
                &args.tmux_bin,
            )
            .map_err(AgentError::from)?;
            write_json(&with_schema(
                capabilities_document(
                    args.registry,
                    plugin_inventory.expect("capabilities requires plugin discovery"),
                    selected.as_str(),
                ),
                "agentctl-capabilities/v1",
                value.json,
            ))
            .map_err(Failure::Output)?;
            return Ok(0);
        }
        Commands::Quickstart => {
            print!("{}", crate::QUICKSTART);
            return Ok(0);
        }
        Commands::History(value) => return run_history(&args.registry, &value),
        Commands::Pacing(value) => return run_pacing(&args.registry, &value),
        Commands::Requests(value) => {
            let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                .map_err(AgentError::from)?;
            let manager = ManagedAgents::new(&client, &args.registry)?;
            let coordinator = manager.designated_coordinator().ok().flatten();
            return run_requests(&args.registry, coordinator.as_deref(), value.json);
        }
        Commands::Userguide => {
            print!("{}", crate::USER_GUIDE);
            return Ok(0);
        }
        Commands::Mcp => {
            return Ok(crate::mcp::serve(
                args.registry.to_string_lossy().as_ref(),
                args.herdr_bin.to_string_lossy().as_ref(),
            ));
        }
        Commands::Chat(value) => {
            return run_chat(args.registry, args.herdr_bin, value);
        }
        Commands::Inbox(value) => {
            return crate::inbox::run(
                &args.registry,
                &args.herdr_bin,
                &args.agentcloudctl_bin,
                value,
            )
            .map_err(Failure::Inbox);
        }
        Commands::Restore(value) => {
            if value.apply
                && !value.write_agents
                && !value.migrate_reports
                && !value.migrate_watch_settings
            {
                return Err(Failure::Usage(
                    "--apply needs --write-agents, --migrate-reports or --migrate-watch-settings"
                        .to_owned(),
                ));
            }
            let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            if value.write_agents {
                let report =
                    crate::restore::spec_write_agents(&client, &args.registry, value.apply)?;
                write_json(&report).map_err(Failure::Output)?;
                return Ok(0);
            }
            if value.migrate_reports {
                let config = crate::restore::RestoreConfig::load(&args.registry)?;
                let report = crate::restore::migrate_reports(&args.registry, &config, value.apply)?;
                write_json(&report).map_err(Failure::Output)?;
                return Ok(0);
            }
            if value.migrate_watch_settings {
                let report = crate::restore::migrate_watch_settings(&args.registry, value.apply)?;
                write_json(&report).map_err(Failure::Output)?;
                return Ok(0);
            }
            // The effective config (#3071): restore starts herdr_unit
            // and follows the tab duty, so watch.json answers too.
            let mut config = crate::restore::RestoreConfig::load_for_watch(&args.registry)?;
            let designation_problem = designation_problem(&client, &args.registry, &mut config);
            let mut report = crate::restore::restore(
                &client,
                &args.registry,
                &crate::restore::SystemHost,
                &config,
                &crate::restore::RestoreOptions {
                    force: value.force,
                    dry_run: value.dry_run,
                    startup_timeout: Duration::from_secs_f64(value.startup_timeout),
                    wrkslots: crate::subagents::project_wrkslots(&args.registry),
                    herdr_bin: herdr_bin.clone(),
                },
            )?;
            report["trigger"] = json!(if value.boot { "boot" } else { "manual" });
            if let Some(problem) = designation_problem {
                report["designation_problem"] = json!(problem);
            }
            write_json(&report).map_err(Failure::Output)?;
            for warning in report["fresh_starts"].as_array().into_iter().flatten() {
                eprintln!("agentctl restore: {}", warning.as_str().unwrap_or_default());
            }
            // #1132: a replay exits by the recorded run's class, never by
            // its already-restored action alone (#948 for the 74 class).
            return Ok(crate::restore::restore_exit_code(&report, value.dry_run));
        }
        Commands::RestoreTeams(value) => {
            let teams_config = match &value.config {
                Some(path) => Some(
                    crate::restore_teams::TeamsConfig::load(path)
                        .map_err(|error| Failure::Usage(error.to_string()))?,
                ),
                None => None,
            };
            let filters = restore_teams_filters(&value.registry)?;
            let entries = crate::restore_teams::resolve_entries(teams_config.as_ref(), &filters)
                .map_err(|error| Failure::Usage(error.to_string()))?;
            if !value.dry_run {
                // Only the selected registries are touched: new writes use
                // layout 2, so each selected registry's idle layout-1
                // agents move first, exactly as a single restore's would.
                for entry in &entries {
                    if let Some(notice) =
                        crate::registry_layout::auto_migrate(&entry.registry, environment)
                    {
                        eprintln!("{notice}");
                    }
                }
            }
            let boot = value.boot;
            let outcome = crate::restore_teams::restore_teams(
                &crate::restore::SystemHost,
                &entries,
                &crate::restore_teams::RestoreTeamsOptions {
                    boot,
                    force: value.force,
                    dry_run: value.dry_run,
                    startup_timeout: Duration::from_secs_f64(value.startup_timeout),
                    cert_wait: Duration::from_secs(value.cert_wait_seconds),
                    herdr_bin: args.herdr_bin.clone(),
                },
                |entry, config, restore_options| {
                    let herdr_bin = resolve_herdr_bin(&entry.registry, &restore_options.herdr_bin);
                    let client = HerdrClient::with_executable("direct", &herdr_bin)
                        .map_err(AgentError::from)?;
                    let resolved = crate::restore::RestoreOptions {
                        herdr_bin,
                        ..restore_options.clone()
                    };
                    crate::restore_teams::restore_one_with_client(
                        &client,
                        &crate::restore::SystemHost,
                        &entry.registry,
                        config,
                        &resolved,
                        boot,
                    )
                },
            )?;
            write_json(&outcome.report).map_err(Failure::Output)?;
            for line in &outcome.table {
                eprintln!("{line}");
            }
            for registry in outcome.report["registries"]
                .as_array()
                .into_iter()
                .flatten()
            {
                for warning in registry["report"]["fresh_starts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    eprintln!(
                        "agentctl restore-teams: {}",
                        warning.as_str().unwrap_or_default()
                    );
                }
            }
            return Ok(outcome.exit_code);
        }
        Commands::Team(value) => match &value.command {
            TeamCommand::Verify(check) => {
                let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
                let client =
                    HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
                let mut config = crate::restore::RestoreConfig::load(&args.registry)?;
                let designation_problem = designation_problem(&client, &args.registry, &mut config);
                let mut report = crate::team_verify::verify_team(
                    &client,
                    &args.registry,
                    &crate::restore::SystemHost,
                    &config,
                    &crate::team_verify::VerifyOptions {
                        state_dir: check.state_dir.clone(),
                        ack_timeout_seconds: check.ack_timeout_seconds,
                        dismiss_allowlisted: !check.check_only,
                        tab_socket: crate::tab_order::socket_for(&herdr_bin),
                    },
                )?;
                if let Some(problem) = designation_problem {
                    report["designation_problem"] = json!(problem);
                }
                let ok = crate::team_verify::verify_ok(&report);
                write_json(&report).map_err(Failure::Output)?;
                return Ok(if ok { 0 } else { 1 });
            }
            TeamCommand::Manifest(check) => {
                let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
                let client =
                    HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
                let mut config = crate::restore::RestoreConfig::load(&args.registry)?;
                let designation_problem = designation_problem(&client, &args.registry, &mut config);
                let mut report = crate::team_manifest::manifest_team(
                    &client,
                    &args.registry,
                    &crate::restore::SystemHost,
                    &config,
                    &crate::team_verify::VerifyOptions {
                        state_dir: check.state_dir.clone(),
                        ack_timeout_seconds: check.ack_timeout_seconds,
                        dismiss_allowlisted: false,
                        tab_socket: crate::tab_order::socket_for(&herdr_bin),
                    },
                )?;
                if designation_problem.is_some() {
                    report["designation_problem"] =
                        json!("coordinator designation unreadable or disagrees with restore.json");
                }
                write_json(&report).map_err(Failure::Output)?;
                return Ok(0);
            }
            TeamCommand::Act(act) => {
                let (client, inputs, options, designation_problem) =
                    team_driver_prep(&args.registry, &args.herdr_bin, &act.driver)?;
                let host = crate::restore::SystemHost;
                let directory = crate::team_driver::prepare_driver_dir(
                    &args.registry,
                    options.state_dir.as_deref(),
                )?;
                let typed = to_team_action(&act.action);
                let refusal = |detail: &str| {
                    let mut report = json!({
                        "schema": "agentctl-team-act/v1",
                        "registry": args.registry,
                        "incident": act.incident,
                        "request_id": act.request_id,
                        "action_name": typed.name(),
                        "status": "refused",
                        "detail": detail,
                        "exit_code": 1,
                    });
                    if designation_problem.is_some() {
                        report["designation_problem"] = json!(
                            "coordinator designation unreadable or disagrees with restore.json"
                        );
                    }
                    report
                };
                if !crate::team_driver::valid_request_id(&act.request_id) {
                    write_json(&refusal("invalid request id")).map_err(Failure::Output)?;
                    return Ok(1);
                }
                if crate::team_driver::require_host_namespace(&host).is_err() {
                    write_json(&refusal("host namespace required")).map_err(Failure::Output)?;
                    return Ok(1);
                }
                let mut record = crate::team_driver::load_record(&directory, &args.registry)?;
                if record.is_none() && !act.enqueue_only {
                    // Enqueue-only never kicks or runs a driver, not
                    // even to create the record: the incident is
                    // derived from the current epoch instead.
                    let _ = crate::team_driver::kick(
                        &client,
                        &args.registry,
                        &host,
                        &inputs,
                        &options,
                    )?;
                    record = crate::team_driver::load_record(&directory, &args.registry)?;
                }
                let current = match record {
                    Some(current) => current,
                    None if act.enqueue_only => {
                        let epoch = crate::restore::RestoreEpoch {
                            boot_id: <crate::restore::SystemHost as crate::restore::Host>::boot_id(&host)?,
                            user_manager: <crate::restore::SystemHost as crate::restore::Host>::user_manager_id(&host),
                        };
                        crate::team_driver::DriverRecord::new(&args.registry, &epoch, 0.0)
                    }
                    None => {
                        write_json(&refusal("driver state unavailable"))
                            .map_err(Failure::Output)?;
                        return Ok(1);
                    }
                };
                if current.incident != act.incident {
                    write_json(&refusal("stale incident")).map_err(Failure::Output)?;
                    return Ok(1);
                }
                let manager = ManagedAgents::new(&client, &args.registry)?;
                // Only an ancestry-proved registered caller is "proved";
                // every fallback label (including a tty human) is claimed.
                let (sender, proof) = match manager.proved_caller() {
                    Ok(name) => (crate::sender_header::Sender::Agent(name), "proved"),
                    Err(_) => (crate::sender_header::resolve_current(None, None), "claimed"),
                };
                let requester = crate::team_driver::RequesterRecord {
                    kind: match &sender {
                        crate::sender_header::Sender::Agent(_) => "agent".to_owned(),
                        crate::sender_header::Sender::Other(_) => "other".to_owned(),
                    },
                    label: sender.label().to_owned(),
                    proof: proof.to_owned(),
                };
                let request = match crate::team_driver::new_action_request(
                    &act.incident,
                    current.epoch.clone(),
                    &act.request_id,
                    &typed,
                    act.dry_run,
                    requester,
                    crate::restore::Host::now(&host),
                ) {
                    Ok(request) => request,
                    Err(_) => {
                        write_json(&refusal("invalid action")).map_err(Failure::Output)?;
                        return Ok(1);
                    }
                };
                if crate::team_driver::enqueue_action(&directory, &request).is_err() {
                    write_json(&refusal("request refused or hash conflict"))
                        .map_err(Failure::Output)?;
                    return Ok(1);
                }
                if act.enqueue_only {
                    let mut report = json!({
                        "schema": "agentctl-team-act/v1",
                        "registry": args.registry,
                        "incident": act.incident,
                        "request_id": act.request_id,
                        "action_name": typed.name(),
                        "status": "queued",
                        "detail": "enqueued without kick",
                        "exit_code": 75,
                    });
                    if designation_problem.is_some() {
                        report["designation_problem"] = json!(
                            "coordinator designation unreadable or disagrees with restore.json"
                        );
                    }
                    write_json(&report).map_err(Failure::Output)?;
                    return Ok(75);
                }
                let kick_failed =
                    crate::team_driver::kick(&client, &args.registry, &host, &inputs, &options)
                        .is_err();
                let deadline = std::time::Instant::now() + Duration::from_secs(act.wait_seconds);
                let mut latest = "queued".to_owned();
                loop {
                    if let Some(current) =
                        crate::team_driver::load_record(&directory, &args.registry)?
                    {
                        if let Some(action) = current
                            .actions
                            .iter()
                            .find(|action| action.request_id == act.request_id)
                        {
                            latest = action.status.clone();
                            if let Some(code) = action.exit_code {
                                let mut report = json!({
                                    "schema": "agentctl-team-act/v1",
                                    "registry": args.registry,
                                    "incident": act.incident,
                                    "request_id": act.request_id,
                                    "action_name": typed.name(),
                                    "status": action.status,
                                    "detail": action.detail,
                                    "verify_ok": action.verify_ok,
                                    "explicit_yes": action.explicit_yes,
                                    "dry_run": action.dry_run,
                                    "requester": action.requester,
                                    "exit_code": code,
                                });
                                if designation_problem.is_some() {
                                    report["designation_problem"] = json!(
                                        "coordinator designation unreadable or disagrees with restore.json"
                                    );
                                }
                                write_json(&report).map_err(Failure::Output)?;
                                return Ok(code);
                            }
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                let mut report = json!({
                    "schema": "agentctl-team-act/v1",
                    "registry": args.registry,
                    "incident": act.incident,
                    "request_id": act.request_id,
                    "action_name": typed.name(),
                    "status": latest,
                    "detail": if kick_failed { "driver kick failed; request remains queued" } else { "still pending" },
                    "exit_code": 75,
                });
                if designation_problem.is_some() {
                    report["designation_problem"] =
                        json!("coordinator designation unreadable or disagrees with restore.json");
                }
                write_json(&report).map_err(Failure::Output)?;
                return Ok(75);
            }
            TeamCommand::RestoreDriver(driver) => {
                let (client, inputs, options, designation_problem) =
                    team_driver_prep(&args.registry, &args.herdr_bin, &driver.driver)?;
                if let Some(problem) = designation_problem {
                    eprintln!("agentctl team restore-driver: {problem}");
                }
                let (record, _action) = crate::team_driver::run_driver(
                    &client,
                    &args.registry,
                    &crate::restore::SystemHost,
                    &inputs,
                    &options,
                )?;
                write_json(&crate::team_driver::printed_record(&record))
                    .map_err(Failure::Output)?;
                return Ok(crate::team_driver::exit_code(&record));
            }
            TeamCommand::Kick(kick) => {
                if kick.all != kick.config.is_some() {
                    return Err(Failure::Usage(
                        "team kick --all requires --config PATH, and --config is only for --all"
                            .to_owned(),
                    ));
                }
                if !kick.all {
                    let (client, inputs, options, designation_problem) =
                        team_driver_prep(&args.registry, &args.herdr_bin, &kick.driver)?;
                    let (mut report, code) = crate::team_driver::kick(
                        &client,
                        &args.registry,
                        &crate::restore::SystemHost,
                        &inputs,
                        &options,
                    )?;
                    if let Some(problem) = designation_problem {
                        report["designation_problem"] = json!(problem);
                    }
                    write_json(&report).map_err(Failure::Output)?;
                    return Ok(code);
                }
                let teams =
                    crate::restore_teams::TeamsConfig::load(kick.config.as_deref().unwrap())
                        .map_err(|error| Failure::Usage(error.to_string()))?;
                let entries = crate::restore_teams::resolve_entries(Some(&teams), &[])
                    .map_err(|error| Failure::Usage(error.to_string()))?;
                let mut kicks = Vec::new();
                let mut aggregate = 0;
                for entry in &entries {
                    if let Some(notice) =
                        crate::registry_layout::auto_migrate(&entry.registry, environment)
                    {
                        eprintln!("{notice}");
                    }
                    let herdr = entry.herdr_bin.as_deref().unwrap_or(&args.herdr_bin);
                    let outcome = team_driver_prep(&entry.registry, herdr, &kick.driver).and_then(
                        |(client, inputs, options, designation_problem)| {
                            let (mut report, code) = crate::team_driver::kick(
                                &client,
                                &entry.registry,
                                &crate::restore::SystemHost,
                                &inputs,
                                &options,
                            )?;
                            if let Some(problem) = designation_problem {
                                report["designation_problem"] = json!(problem);
                            }
                            Ok((report, code))
                        },
                    );
                    match outcome {
                        Ok((report, code)) => {
                            aggregate = if code == 1 {
                                1
                            } else if code == 75 && aggregate == 0 {
                                75
                            } else {
                                aggregate
                            };
                            kicks.push(report);
                        }
                        Err(error) => {
                            aggregate = 1;
                            let message = match error {
                                Failure::Agent(error) => error.to_string(),
                                Failure::Stop(error) => error.to_string(),
                                Failure::Usage(message) => message,
                                Failure::Output(error) => error.to_string(),
                                Failure::Chat(error) => error.to_string(),
                                Failure::Inbox(error) => error.to_string(),
                            };
                            kicks.push(json!({
                                "registry": entry.registry,
                                "error": message,
                                "exit_code": 1,
                            }));
                        }
                    }
                }
                write_json(&json!({
                    "schema": crate::team_driver::KICK_SCHEMA,
                    "kicks": kicks,
                    "exit_code": aggregate,
                }))
                .map_err(Failure::Output)?;
                return Ok(aggregate);
            }
            TeamCommand::Shepherd(shepherd) => {
                let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
                let client =
                    HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
                let judged = match &shepherd.config {
                    Some(path) => crate::restore_teams::TeamsConfig::load(path)
                        .map_err(|error| Failure::Usage(error.to_string()))?
                        .entries
                        .iter()
                        .map(|entry| entry.registry.clone())
                        .filter(|registry| {
                            let canonical = |path: &PathBuf| {
                                std::fs::canonicalize(path).unwrap_or_else(|_| path.clone())
                            };
                            canonical(registry) != canonical(&args.registry)
                        })
                        .collect::<Vec<_>>(),
                    None => Vec::new(),
                };
                let agentctl =
                    std::env::current_exe().map_err(|error| Failure::Usage(error.to_string()))?;
                let report = crate::team_shepherd::run_shepherd(
                    &client,
                    &args.registry,
                    &judged,
                    &crate::restore::SystemHost,
                    &crate::team_shepherd::ShepherdInputs {
                        agentctl,
                        herdr_bin: herdr_bin.clone(),
                    },
                    &crate::team_shepherd::ShepherdOptions {
                        state_dir: shepherd.state_dir.clone(),
                        max_rounds: shepherd.max_rounds,
                        max_minutes: shepherd.max_minutes,
                        call_timeout_seconds: shepherd.call_timeout_seconds,
                        round_delay_seconds: shepherd.round_delay_seconds,
                        no_progress_rounds: shepherd.no_progress_rounds,
                        run_agent_prompt: shepherd
                            .run_agent_prompt
                            .clone()
                            .unwrap_or_else(|| PathBuf::from("run-agent-prompt")),
                        profile_file: shepherd.profile_file.clone().or_else(|| {
                            let file = args.registry.join("recovery-profiles.toml");
                            file.is_file().then_some(file)
                        }),
                        claim_file: std::env::var_os("AGENTCTL_RECOVERY_CLAIM_FILE")
                            .map(PathBuf::from),
                        stale_seconds: 180.0,
                        restore_bound_minutes: shepherd.restore_bound_minutes,
                        escalation_config: shepherd.escalation_config.clone(),
                        act_wait_seconds: shepherd.act_wait_seconds,
                    },
                )?;
                let code = report["exit_code"].as_i64().unwrap_or(1) as i32;
                write_json(&report).map_err(Failure::Output)?;
                return Ok(code);
            }
        },
        Commands::Watch(value) => {
            // Heartbeat from daemon start (#1914): written before the client, the
            // config load and the designation scan, so a block in any of them
            // still shows services health an advancing heartbeat. The watch loop
            // starts its own heartbeat when it takes over below.
            let startup_progress = crate::restore::PassProgress::new(
                crate::restore::watch_progress_path(&value.state_dir),
            );
            let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                .map_err(AgentError::from)?;
            let mut config = crate::restore::RestoreConfig::load_for_watch(&args.registry)?;
            for spec in &value.duties {
                config.duties.apply_override(spec)?;
            }
            if let Some(problem) = designation_problem(&client, &args.registry, &mut config) {
                eprintln!("agentctl watch: {problem}");
            }
            // SIGTERM and SIGINT set the termination flag from the start: the watch reads it at
            // every pass boundary and sleep, exits 0 there, and a pass still running past the
            // grace is abandoned (#909 watch-sigterm-stop, the shape of #870
            // agentctl-service-slow-stop). It used to sleep out systemd's 90 s stop timeout.
            let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            if !value.once {
                crate::agent::install_termination_handler();
                crate::agent::spawn_termination_guard(
                    "watch",
                    crate::agent::SERVICE_STOP_GRACE,
                    std::sync::Arc::clone(&stopped),
                    || Some("a pass that was still running".to_owned()),
                );
            }
            drop(startup_progress);
            let health = crate::restore::watch(
                &client,
                &args.registry,
                &crate::restore::SystemHost,
                &config,
                &crate::restore::WatchOptions {
                    interval: Duration::from_secs(value.interval),
                    once: value.once,
                    check_only: value.check_only,
                    wrkslots: crate::subagents::project_wrkslots(&args.registry),
                    state_dir: value.state_dir,
                    queue_stale: queue_stale(&args.registry, value.queue_stale_minutes),
                    agent_watch_state_dir: value.agent_watch_state_dir,
                },
                crate::tab_order::socket_for(&args.herdr_bin).as_deref(),
            );
            stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::agent::log_stop_time("watch");
            let health = health?;
            write_json(&health).map_err(Failure::Output)?;
            // A requested stop is a clean one, whatever the last pass found.
            let stopping = !value.once && crate::agent::termination_requested();
            return Ok(if stopping || health["ok"] == true {
                0
            } else {
                1
            });
        }
        Commands::Tabs(value) => {
            // Guarded socket (#1971 nit): only the Herdr serving the
            // --herdr-bin binary may have its tabs listed or moved; a
            // stand-in binary gets no socket at all.
            let socket = crate::tab_order::socket_for(&args.herdr_bin);
            // The watch configuration loads per subcommand (#2878
            // S3): a broken config must not block disable's pin or
            // check's unproven report, so neither loads it up front.
            match value.command {
                Some(TabsCommand::Enable(enable)) => {
                    let config = match crate::restore::RestoreConfig::load_for_watch(&args.registry)
                    {
                        Ok(config) => config,
                        Err(error) => {
                            let next = "fix watch.json or restore.json in the registry, then rerun agentctl tabs enable";
                            write_json(&json!({
                                "schema": crate::tab_gardening::ENABLE_SCHEMA,
                                "enabled": false,
                                "refused": format!("the watch configuration cannot be read: {error}; next: {next}"),
                                "next_command": next,
                                "dry_run": Value::Null,
                                "unit": if enable.timer {
                                    crate::tab_gardening::timer_unit(&args.registry)
                                } else {
                                    crate::tab_gardening::KEEPER_UNIT.to_owned()
                                },
                                "runner": if enable.timer { "timer" } else { "watch" },
                            }))
                            .map_err(Failure::Output)?;
                            return Ok(1);
                        }
                    };
                    let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                        .map_err(AgentError::from)?;
                    let dest = match enable.dest {
                        Some(dest) => std::path::absolute(&dest)
                            .map_err(|error| Failure::Usage(error.to_string()))?,
                        None => default_unit_dest()?,
                    };
                    let report = crate::tab_gardening::tabs_enable(
                        &client,
                        &args.registry,
                        &config,
                        &crate::restore::SystemHost,
                        socket.as_deref(),
                        &crate::tab_gardening::EnableOptions {
                            timer: enable.timer,
                            dest,
                            agentctl: std::env::current_exe()
                                .map_err(|error| Failure::Usage(error.to_string()))?,
                            herdr: unit_herdr_path(&args.herdr_bin)?,
                            force: enable.force,
                            verify_timeout: Duration::from_secs(enable.verify_timeout_seconds),
                            health_path: tabs_health_path(enable.state_dir.as_deref()),
                        },
                    );
                    write_json(&report.document).map_err(Failure::Output)?;
                    return Ok(report.exit_code);
                }
                Some(TabsCommand::Disable(disable)) => {
                    let report = crate::tab_gardening::tabs_disable(
                        &args.registry,
                        &crate::restore::SystemHost,
                        &disable.reason,
                        tabs_health_path(disable.state_dir.as_deref()).as_deref(),
                    );
                    write_json(&report.document).map_err(Failure::Output)?;
                    return Ok(report.exit_code);
                }
                Some(TabsCommand::Check(check)) => {
                    let mut report =
                        match crate::restore::RestoreConfig::load_for_watch(&args.registry) {
                            Ok(config) => {
                                let client =
                                    HerdrClient::with_executable("direct", &args.herdr_bin)
                                        .map_err(AgentError::from)?;
                                crate::tab_gardening::tabs_check(
                                    &client,
                                    &args.registry,
                                    &config,
                                    &crate::restore::SystemHost,
                                    socket.as_deref(),
                                    tabs_health_path(check.state_dir.as_deref()).as_deref(),
                                )
                            }
                            Err(error) => crate::tab_gardening::tabs_check_config_error(
                                &args.registry,
                                &crate::restore::SystemHost,
                                tabs_health_path(check.state_dir.as_deref()).as_deref(),
                                error.to_string(),
                            ),
                        };
                    note_unchecked_journals_in_tabs_check(&mut report, &args.registry);
                    if check.json {
                        write_json(&report.document).map_err(Failure::Output)?;
                    } else {
                        println!("{}", report.text);
                    }
                    return Ok(report.exit_code);
                }
                None => {}
            }
            // The listing and apply forms run a pass with the
            // effective watch configuration (#2878): the duty and
            // grace from watch.json with the restore.json fallback,
            // so disable's duty write is honoured by the timer's
            // `tabs --apply` too.
            let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                .map_err(AgentError::from)?;
            let mut config = crate::restore::RestoreConfig::load_for_watch(&args.registry)?;
            // #2733: listing and apply follow the registry designation;
            // the listing and pass report a problem themselves, and the
            // duty-off skip below reports this one.
            let designation = designation_problem(&client, &args.registry, &mut config);
            if value.apply {
                if !config.duties.tab_hygiene {
                    let mut skipped = json!({
                        "applied": false,
                        "skipped": "tab_hygiene duty off",
                        "unprocessed_workspaces": [crate::restore::unprocessed_workspace(
                            None, "tab_hygiene", "tab_hygiene duty off")],
                    });
                    if let Some(problem) = designation {
                        skipped["designation_problem"] = json!(problem);
                    }
                    skipped["unchecked_bridges"] = json!(
                        crate::tab_order::journal_unchecked_for_registry(&args.registry)
                    );
                    write_json(&skipped).map_err(Failure::Output)?;
                    return Ok(0);
                }
                let mut applied = crate::restore::tabs_apply(
                    &client,
                    &args.registry,
                    &config,
                    &crate::restore::SystemHost,
                    socket.as_deref(),
                )?;
                applied["unchecked_bridges"] = json!(
                    crate::tab_order::journal_unchecked_for_registry(&args.registry)
                );
                write_json(&applied).map_err(Failure::Output)?;
                return Ok(0);
            }
            let mut listing = crate::restore::tabs_listing(
                &client,
                &args.registry,
                &config,
                &crate::restore::SystemHost,
                socket.as_deref(),
            )?;
            // #2990: idle fields on every row, probed only for a
            // verified single row-owner, after the census.
            ManagedAgents::new(&client, &args.registry)?.enrich_tab_listing(&mut listing);
            listing["unchecked_bridges"] = json!(crate::tab_order::journal_unchecked_for_registry(
                &args.registry
            ));
            listing["dry_run"] = json!(value.dry_run);
            if !value.dry_run {
                listing["would_do"] = json!([]);
                listing["preview_after_grace"] = json!([]);
            }
            write_json(&listing).map_err(Failure::Output)?;
            return Ok(0);
        }
        Commands::WatchAgents(value) => {
            // Heartbeat from daemon start (#1914): written before the client,
            // the coordinator resolution and the probe and notifier setup, so a
            // block in any of them still shows services health an advancing
            // heartbeat. The watch loop starts its own when it takes over.
            let startup_progress = crate::restore::PassProgress::new(
                crate::agent_watch::watch_agents_progress_path(&value.state_dir),
            );
            let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                .map_err(AgentError::from)?;
            // The observer only looks, so it keeps Herdr's read-only answers for
            // each pass under its budget. The queue drain and the notifier type,
            // so both keep the plain client: a spent observation budget cancels
            // no typing (#2834 agentctl-delivery-lag).
            let observer = client
                .clone()
                .snapshotting(crate::agent_watch::PASS_CALL_TIMEOUT);
            let markers = if value.done_markers.is_empty() {
                vec!["DONE:".to_owned(), "BLOCKED:".to_owned()]
            } else {
                value.done_markers
            };
            let coordinator = match value.coordinator.clone() {
                Some(coordinator) => coordinator,
                None => ManagedAgents::new(&client, &args.registry)?
                    .designated_coordinator()?
                    .unwrap_or_else(|| "coordinator".to_owned()),
            };
            if !value.auto_deliver.is_empty() {
                // The old per-agent opt-in: the policy now covers every agent.
                eprintln!(
                    "agentctl watch-agents: --auto-deliver is obsolete and ignored; the auto-interrupt policy covers every agent not named with --no-auto-deliver (see --auto-deliver-after)"
                );
            }
            let (pacing, pacing_warning) = crate::profiles::pacing_policy(&args.registry);
            if let Some(warning) = pacing_warning {
                eprintln!("agentctl watch-agents: {warning}");
            }
            let options = crate::agent_watch::WatchAgentsOptions {
                coordinator,
                interval: Duration::from_secs(value.interval),
                once: value.once,
                check_only: value.check_only,
                approval: Duration::from_secs(value.approval_minutes * 60),
                blocked_check: Duration::from_secs(value.blocked_check_seconds),
                idle: Duration::from_secs(value.idle_minutes * 60),
                child_done: Duration::from_secs(value.child_done_seconds),
                stall: Duration::from_secs(value.stall_minutes * 60),
                dead: Duration::from_secs(value.dead_minutes * 60),
                markers,
                min_notice_interval: Duration::from_secs(value.min_notice_interval),
                state_dir: value.state_dir,
                landing_queue: Some(crate::landing_queue::path(&args.registry)),
                delivery_wait: Duration::from_secs(value.delivery_wait_minutes * 60),
                owner_stuck: Duration::from_secs(value.owner_stuck_minutes * 60),
                turn: Duration::from_secs(value.turn_minutes * 60),
                untimed_tool: Duration::from_secs(value.untimed_tool_minutes * 60),
                auto_deliver: crate::agent_watch::AutoDeliver {
                    after: Duration::from_secs(value.auto_deliver_after * 60),
                    checks: u32::try_from(value.auto_deliver_checks).unwrap_or(2),
                    urgent_after: Duration::from_secs(value.auto_deliver_urgent_after * 60),
                    opt_out: value.no_auto_deliver,
                },
                auto_recover: value.auto_recover,
                loop_repeats: usize::try_from(value.loop_repeats).unwrap_or(3),
                loop_hold: Duration::from_secs(value.loop_minutes * 60),
                step_history: crate::work_state::StepHistory::load(&value.step_history),
                queue_stale: queue_stale(&args.registry, value.queue_stale_minutes),
                notice_fallback: value.notice_fallback,
                standing: value.standing,
                health_monitor: value.health_monitor,
                no_bridge_alerts: value.no_bridge_alerts,
                bridge_undelivered: Duration::from_secs(value.bridge_undelivered_minutes * 60),
                bridge_check_budget: Duration::from_secs(value.bridge_check_budget_seconds),
                owner_alarm_bridge: value.owner_alarm_bridge.clone(),
                health_turnover_profile: value.health_turnover,
                pacing,
            };
            let mut probe = crate::agent_watch::ManagedProbe::new(
                &observer,
                &client,
                &args.registry,
                &options.coordinator,
            )
            .with_budget(
                Some(Duration::from_secs(value.pass_budget_seconds)),
                value.verbose,
            )
            .keeping_screens(!value.once);
            let mut notifier = crate::agent_watch::ManagedNotifier::new(&client, &args.registry)
                .with_owner_alarm_bridge(value.owner_alarm_bridge);
            // SIGTERM sets the termination flag from the start, not only once the first notice
            // goes through an in-process send; the watch loop reads it at every pass boundary
            // and sleep, and a pass stuck past the grace is abandoned (#870
            // agentctl-service-slow-stop).
            let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            if !value.once {
                crate::agent::install_termination_handler();
                crate::agent::spawn_termination_guard(
                    "watch-agents",
                    crate::agent::SERVICE_STOP_GRACE,
                    std::sync::Arc::clone(&stopped),
                    || Some("a pass that was still running".to_owned()),
                );
            }
            drop(startup_progress);
            let report = crate::agent_watch::watch_agents(
                &mut probe,
                &mut notifier,
                &crate::agent_watch::SystemClock,
                &options,
            );
            stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::agent::log_stop_time("watch-agents");
            let report = report?;
            write_json(&report).map_err(Failure::Output)?;
            return Ok(if report["ok"] == true { 0 } else { 1 });
        }
        Commands::Health(value) => {
            if !value.blank_working {
                return Err(Failure::Usage(
                    "health needs a check: pass --blank-working".to_owned(),
                ));
            }
            let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                .map_err(AgentError::from)?;
            let manager = ManagedAgents::new(&client, &args.registry)?;
            let coordinator = match value.coordinator.clone() {
                Some(coordinator) => coordinator,
                None => manager
                    .designated_coordinator()?
                    .unwrap_or_else(|| "coordinator".to_owned()),
            };
            let registry = manager.registry().to_owned();
            let mut observations = Vec::new();
            let mut skipped = Vec::new();
            for row in &manager.list()? {
                let Some(name) = row["name"].as_str() else {
                    continue;
                };
                if name == coordinator {
                    skipped.push(json!({"name": name, "skipped": "coordinator"}));
                    continue;
                }
                if row["paused"] == true {
                    skipped.push(json!({"name": name, "skipped": "paused"}));
                    continue;
                }
                let Some(pane) = row["pane_id"].as_str() else {
                    skipped.push(json!({
                        "name": name,
                        "skipped": "no recorded pane (headless, agentcloud, or stopped)"
                    }));
                    continue;
                };
                let observation = match client.title_working(pane) {
                    Err(error) => {
                        crate::blank_working::Observation::unprobed(name, error.to_string())
                    }
                    Ok(title_working) => {
                        match client.read_screen_with_cancellation(pane, &|| false) {
                            Err(error) => {
                                crate::blank_working::Observation::unprobed(name, error.to_string())
                            }
                            Ok(screen) => crate::blank_working::Observation::probed(
                                name,
                                title_working,
                                crate::submission::is_ansi_blank(&screen),
                            ),
                        }
                    }
                };
                observations.push(observation);
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_secs_f64());
            let mut alerts = CoordinatorNotifier {
                notifier: crate::agent_watch::ManagedNotifier::new(&client, &registry),
            };
            let report = crate::blank_working::check(
                &registry,
                &observations,
                now,
                &crate::blank_working::Options {
                    coordinator,
                    threshold: Duration::from_secs(value.blank_working_minutes * 60),
                    check_only: value.check_only,
                },
                &mut alerts,
                &mut |line| eprintln!("agentctl health: {line}"),
            );
            let ok = report.ok;
            let mut document =
                serde_json::to_value(&report).map_err(|error| Failure::Usage(error.to_string()))?;
            if let Some(agents) = document["agents"].as_array_mut() {
                agents.extend(skipped);
            }
            write_json(&document).map_err(Failure::Output)?;
            return Ok(if ok { 0 } else { 1 });
        }
        Commands::Hold(value) => {
            let path = crate::landing_queue::path(&args.registry);
            let now = crate::agent_watch::Clock::now(&crate::agent_watch::SystemClock);
            let (queue, found) = match (value.list, value.release, value.name, value.after) {
                (true, ..) => (crate::landing_queue::load(&path)?, true),
                (false, true, Some(name), _) => {
                    let (found, queue) = crate::landing_queue::drop_hold(&path, &name, now)?;
                    (queue, found)
                }
                (false, false, Some(name), Some(after)) => (
                    crate::landing_queue::hold(&path, &name, &after, &value.note, now)?,
                    true,
                ),
                _ => {
                    return Err(Failure::Usage(
                        "hold needs NAME --after OTHER, NAME --release, or --list".to_owned(),
                    ))
                }
            };
            write_json(&queue).map_err(Failure::Output)?;
            return Ok(i32::from(!found));
        }
        Commands::Recovery(value) => {
            let wrapper = value_run_agent_prompt(&value);
            let result: Result<(serde_json::Value, i32), Failure> = (|| match &value.command {
                RecoveryCommand::Smoke(smoke) => {
                    let file = smoke
                        .profiles
                        .clone()
                        .unwrap_or_else(|| args.registry.join("recovery-profiles.toml"));
                    Ok(crate::team_shepherd::smoke_profiles(
                        &args.registry,
                        &file,
                        &wrapper,
                        smoke.profile.as_deref(),
                        smoke.state_dir.as_deref(),
                    )?)
                }
                RecoveryCommand::Install(install) => {
                    let target = args.registry.join("recovery-profiles.toml");
                    if let Some(source) = &install.profiles {
                        if source != &target {
                            let bytes = std::fs::read(source).map_err(|error| {
                                Failure::Usage(format!("cannot read {}: {error}", source.display()))
                            })?;
                            crate::team_shepherd::parse_profiles(&String::from_utf8_lossy(&bytes))?;
                            std::fs::write(&target, &bytes)
                                .map_err(|error| Failure::Usage(error.to_string()))?;
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    &target,
                                    std::fs::Permissions::from_mode(0o600),
                                );
                            }
                        }
                    }
                    let mut report = json!({
                        "schema": "agentctl-recovery-install/v1",
                        "profiles": target,
                        "unit": Value::Null,
                    });
                    if install.write_unit {
                        let dest = install.unit_dest.clone().unwrap_or_else(|| {
                            std::env::var_os("XDG_CONFIG_HOME")
                                .map(PathBuf::from)
                                .or_else(|| {
                                    std::env::var_os("HOME")
                                        .map(|home| PathBuf::from(home).join(".config"))
                                })
                                .unwrap_or_default()
                                .join("systemd/user")
                        });
                        let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
                        let agentctl = std::env::current_exe()
                            .map_err(|error| Failure::Usage(error.to_string()))?;
                        let resolved_wrapper =
                            crate::team_shepherd::resolve_wrapper(&wrapper).ok_or_else(|| {
                                Failure::Usage(
                                    "run-agent-prompt is not resolvable to an absolute executable; pass --run-agent-prompt with an absolute path"
                                        .to_owned(),
                                )
                            })?;
                        report["unit"] = crate::units::install_shepherd(
                            &crate::units::InstallOptions {
                                dest,
                                agentctl,
                                herdr: herdr_bin,
                                registry: std::path::absolute(&args.registry)
                                    .map_err(|error| Failure::Usage(error.to_string()))?,
                                bridge_unit: None,
                                dry_run: false,
                                force: false,
                            },
                            Some(&resolved_wrapper),
                            install.state_dir.as_deref(),
                        )?;
                    }
                    let (smoke, code) = crate::team_shepherd::smoke_profiles(
                        &args.registry,
                        &target,
                        &wrapper,
                        None,
                        install.state_dir.as_deref(),
                    )?;
                    report["smoke"] = smoke;
                    report["exit_code"] = json!(code);
                    Ok((report, code))
                }
                RecoveryCommand::Status(status) => {
                    let dir = crate::team_shepherd::recovery_dir(
                        status.state_dir.as_deref(),
                        &args.registry,
                    )
                    .ok_or_else(|| {
                        Failure::Usage("cannot determine the agentctl state directory".to_owned())
                    })?;
                    // Every incident file through the shepherd's one
                    // proved reader (#3043): a damaged, unreadable,
                    // linked, piped or foreign claim, state, stamp or
                    // alarm errors by path instead of a null claim, a
                    // `no-stamp` headline and exit 0. Only an absent
                    // file is absent.
                    let claim = crate::team_shepherd::load_claim(&dir.join("claim.json"))?;
                    let mut state = None;
                    let mut stamp = None;
                    let mut incident_dir = None;
                    if let Some(claim) = &claim {
                        let boot = claim["boot_id"].as_str().expect("a proved claim's boot");
                        let incident = claim["incident"]
                            .as_str()
                            .expect("a proved claim's incident");
                        let epoch_key = claim["epoch_key"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("{boot}@nomgr"));
                        incident_dir = crate::team_shepherd::shepherd_dir(
                            status.state_dir.as_deref(),
                            &args.registry,
                            &epoch_key,
                        );
                        if let Some(boot_dir) = &incident_dir {
                            state = crate::team_shepherd::load_state(boot_dir, boot, incident)?;
                            stamp = crate::team_shepherd::load_stamp(boot_dir, boot, incident)?;
                        }
                    }
                    // The page writes its alarm into the shepherd
                    // incident dir of the claim's epoch (S1), not
                    // beside the claim: read it from there, falling
                    // back to beside the claim only when the incident
                    // alarm is absent, for a start failure paged
                    // before an incident dir existed. A damaged
                    // incident alarm errors above the fallback, never
                    // past it (#3043).
                    let alarm = match &incident_dir {
                        Some(boot_dir) => {
                            match crate::team_shepherd::load_alarm(&boot_dir.join("alarm.json"))? {
                                Some(alarm) => Some(alarm),
                                None => crate::team_shepherd::load_alarm(&dir.join("alarm.json"))?,
                            }
                        }
                        None => crate::team_shepherd::load_alarm(&dir.join("alarm.json"))?,
                    };
                    let owner_dead = stamp.is_none()
                        && claim.as_ref().is_some_and(|claim| {
                            let current =
                                <crate::restore::SystemHost as crate::restore::Host>::boot_id(
                                    &crate::restore::SystemHost,
                                )
                                .unwrap_or_default();
                            !crate::team_shepherd::claim_owner_alive(claim, &current)
                        });
                    let escalation = stamp
                        .as_ref()
                        .and_then(|stamp| stamp["escalation"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| {
                            if alarm.is_none() {
                                "unknown".to_owned()
                            } else {
                                "failed:alarm".to_owned()
                            }
                        });
                    let verdict = if owner_dead {
                        "supervisor-dead".to_owned()
                    } else {
                        stamp
                            .as_ref()
                            .and_then(|stamp| stamp["verdict"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| "no-stamp".to_owned())
                    };
                    let headline = format!("recovery: verdict={verdict} page={escalation}");
                    let code = if owner_dead
                        || alarm.is_some()
                        || escalation.starts_with("failed")
                        || escalation.contains("unconfigured")
                    {
                        75
                    } else {
                        0
                    };
                    eprintln!("{headline}");
                    Ok((
                        json!({"schema": "agentctl-recovery-status/v1",
                                "headline": headline, "alarm": alarm,
                                "claim": claim, "state": state, "stamp": stamp,
                                "exit_code": code}),
                        code,
                    ))
                }
            })();
            let (report, code) = result?;
            write_json(&report).map_err(Failure::Output)?;
            return Ok(code);
        }
        Commands::StartRecovery(value) => {
            let herdr_bin = resolve_herdr_bin(&args.registry, &args.herdr_bin);
            let agentctl =
                std::env::current_exe().map_err(|error| Failure::Usage(error.to_string()))?;
            let report = crate::team_shepherd::start_recovery(
                &args.registry,
                &crate::restore::SystemHost,
                &crate::team_shepherd::ShepherdInputs {
                    agentctl,
                    herdr_bin,
                },
                value.state_dir.as_deref(),
                &crate::team_shepherd::StartOptions {
                    foreground: value.foreground,
                    max_rounds: value.max_rounds,
                    round_delay_seconds: value.round_delay_seconds,
                    no_progress_rounds: value.no_progress_rounds,
                    stale_seconds: value.stale_seconds,
                    run_agent_prompt: value
                        .run_agent_prompt
                        .clone()
                        .unwrap_or_else(|| PathBuf::from("run-agent-prompt")),
                    escalation_config: value.escalation_config.clone(),
                },
            )?;
            let code = report["exit_code"].as_i64().unwrap_or(1) as i32;
            write_json(&report).map_err(Failure::Output)?;
            return Ok(code);
        }
        Commands::Services(value) => return run_services(&args.registry, value),
        Commands::InstallUnits(value) => {
            let absolute = |path: &Path| {
                std::path::absolute(path).map_err(|error| Failure::Usage(error.to_string()))
            };
            let herdr = unit_herdr_path(&args.herdr_bin)?;
            // The daily timer is an inactive oneshot no turnover ever
            // refreshes (#3072), so it must run the global binary a
            // turnover moves last, never the snapshot installing it.
            let home = std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(PathBuf::from);
            let agentctl = match value.agentctl {
                Some(path) => absolute(&path)?,
                None if value.daily_turnover => home
                    .as_ref()
                    .map(|home| home.join(".local/bin/agentctl"))
                    .ok_or_else(|| {
                        Failure::Usage(
                            "HOME is not set; pass --agentctl with the global binary".to_owned(),
                        )
                    })?,
                None => {
                    std::env::current_exe().map_err(|error| Failure::Usage(error.to_string()))?
                }
            };
            if value.daily_turnover {
                let home = home.ok_or_else(|| {
                    Failure::Usage("HOME is not set; the daily turnover entry names it".to_owned())
                })?;
                let environment = ["XDG_STATE_HOME", "XDG_CONFIG_HOME"]
                    .into_iter()
                    .filter_map(|name| {
                        std::env::var(name)
                            .ok()
                            .filter(|value| Path::new(value).is_absolute())
                            .map(|value| (name.to_owned(), value))
                    })
                    .collect();
                write_json(&crate::units::install_daily_turnover(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                    &crate::units::DailyTurnover {
                        source: absolute(&value.from.expect("--daily-turnover requires --from"))?,
                        revision: value.revision.unwrap_or_else(|| "main".to_owned()),
                        on_calendar: value
                            .on_calendar
                            .unwrap_or_else(|| crate::units::DAILY_TURNOVER_SCHEDULE.to_owned()),
                        after: value.after,
                        exclude_window: value.exclude_window,
                        home,
                        environment,
                    },
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if let Some(name) = value.headless {
                // The unit runs with the installer's PATH and the
                // recorded harness's binary (#3328 review), so the
                // harness and the agent's tools resolve as they do here.
                let client = HerdrClient::with_executable("direct", &args.herdr_bin)
                    .map_err(AgentError::from)?;
                let harness = ManagedAgents::new(&client, &args.registry)
                    .ok()
                    .and_then(|manager| manager.recorded_headless_harness(&name));
                let path = std::env::var("PATH").ok().filter(|path| !path.is_empty());
                // Everything the unit takes from this shell is judged
                // from where this command stands, after any -C: a
                // relative PATH entry, Claude config or slot manager
                // means something else beside the user manager. As in
                // launch_wrapper_systemd (#3328), the slot lives in the
                // record, but a shell-only slot manager has to reach the
                // unit or the same lane boxes detached and refuses here.
                let cwd =
                    std::env::current_dir().map_err(|error| Failure::Usage(error.to_string()))?;
                let claude = headless_unit_binary(harness.as_deref(), path.as_deref(), &cwd);
                let claude_config = harness
                    .as_deref()
                    .is_none_or(|harness| harness == "claude")
                    .then(|| std::env::var("CLAUDE_CONFIG_DIR").ok())
                    .flatten();
                let wrkslots = crate::subagents::wrkslots_executable();
                let environment = crate::units::headless_unit_environment(
                    &cwd,
                    path.as_deref(),
                    claude_config.as_deref(),
                    wrkslots.as_deref(),
                );
                let unit = crate::units::HeadlessUnit {
                    claude,
                    environment,
                    arguments: Vec::new(),
                };
                write_json(&crate::units::install_headless(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                    &name,
                    &unit,
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if value.shepherd {
                let resolved_wrapper =
                    crate::team_shepherd::resolve_wrapper(Path::new("run-agent-prompt"));
                write_json(&crate::units::install_shepherd(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                    resolved_wrapper.as_deref(),
                    None,
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if let Some(teams_config) = value.teams_config {
                write_json(&crate::units::install_restore_teams(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                    &absolute(&teams_config)?,
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if value.tab_hygiene {
                write_json(&crate::units::install_tab_hygiene(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if value.scheduled {
                write_json(&crate::units::install_scheduled(
                    &crate::units::InstallOptions {
                        dest: value.dest,
                        agentctl,
                        herdr,
                        registry: absolute(&args.registry)?,
                        bridge_unit: None,
                        dry_run: value.dry_run,
                        force: value.force,
                    },
                )?)
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            if !value.bridge.is_empty() {
                let options = crate::units::InstallOptions {
                    dest: value.dest,
                    agentctl,
                    herdr,
                    registry: absolute(&args.registry)?,
                    bridge_unit: None,
                    dry_run: value.dry_run,
                    force: value.force,
                };
                let mut reports = Vec::new();
                for name in &value.bridge {
                    reports.push(crate::units::install_bridge(&options, name)?);
                }
                write_json(&json!({ "bridges": reports })).map_err(Failure::Output)?;
                return Ok(0);
            }
            write_json(&crate::units::install(&crate::units::InstallOptions {
                dest: value.dest,
                agentctl,
                herdr,
                registry: absolute(&args.registry)?,
                bridge_unit: value.bridge_unit,
                dry_run: value.dry_run,
                force: value.force,
            })?)
            .map_err(Failure::Output)?;
            return Ok(0);
        }
        Commands::Tail(value) => {
            return run_tail(&args.registry, &args.herdr_bin, value);
        }
        Commands::Profiles(value) => {
            let root = crate::profiles::configuration_root(&value.cwd, &args.registry, true)?;
            let (path, profiles, workspace) = crate::profiles::load_configuration(&root, true)?;
            write_json(&with_schema(
                json!({
                    "path": path,
                    "workspace": workspace,
                    "profiles": profiles.values().map(crate::profiles::LaunchProfile::public).collect::<Vec<_>>()
                }),
                "agentctl-profiles-listing/v1",
                value.json,
            ))
            .map_err(Failure::Output)?;
            return Ok(0);
        }
        Commands::Skill(value) => {
            if args.registry != Path::new(".agentctl")
                || args.herdr_bin != Path::new("herdr")
                || args.term_backend.is_some()
                || args.tmux_bin != Path::new("tmux")
                || args.tmux_socket.is_some()
                || args.agentcloudctl_bin != Path::new("agentcloudctl")
                || args.agentterm_bin != Path::new("agentterm")
                || args.from_session.is_some()
                || args.agentcloud_url.is_some()
            {
                return Err(Failure::Usage(
                    "--registry, --herdr-bin, --term-backend, --tmux-bin, --tmux-socket, --agentcloudctl-bin, --agentterm-bin, --agentcloud-url, and --from-session do not apply to skill install".to_owned(),
                ));
            }
            let SkillCommand::Install(install) = value.command;
            write_json(&crate::skill_install::install(
                &install.harness,
                install.force,
            )?)
            .map_err(Failure::Output)?;
            return Ok(0);
        }
        Commands::CodexGoal(value) => {
            if args.registry != Path::new(".agentctl")
                || args.herdr_bin != Path::new("herdr")
                || args.term_backend.is_some()
                || args.tmux_bin != Path::new("tmux")
                || args.tmux_socket.is_some()
                || args.agentcloudctl_bin != Path::new("agentcloudctl")
                || args.agentterm_bin != Path::new("agentterm")
                || args.from_session.is_some()
                || args.agentcloud_url.is_some()
            {
                return Err(Failure::Usage(
                    "--registry, --herdr-bin, --term-backend, --tmux-bin, --tmux-socket, --agentcloudctl-bin, --agentterm-bin, --agentcloud-url, and --from-session do not apply to codex-goal".to_owned(),
                ));
            }
            return crate::codex_goal::command::run(&value).map_err(Failure::Output);
        }
        _ => {}
    }
    let (selected_backend, backend_explicit) = crate::term::select_backend(
        args.term_backend.as_deref(),
        environment,
        &args.registry,
        &args.herdr_bin,
        &args.tmux_bin,
    )
    .map_err(AgentError::from)?;
    // Lifecycle runs on tmux only when an operator selected it (flag,
    // environment, or the registry's profile config). When detection
    // merely found no Herdr, fall through so the Herdr client reports its
    // usual not-found error, exactly as before backends were selectable.
    // A start `--backend` is also an operator selection for that start.
    let start_backend = match &command {
        // The flag's value parser admits only these two spellings.
        Commands::Start(start) => start.backend.as_deref().map(|backend| {
            if backend == "tmux" {
                term_backend::BackendKind::Tmux
            } else {
                term_backend::BackendKind::Herdr
            }
        }),
        _ => None,
    };
    let (selected_backend, backend_explicit) = match start_backend {
        Some(kind) if !backend_explicit => (kind, true),
        _ => (selected_backend, backend_explicit),
    };
    let tmux = backend_explicit && selected_backend == term_backend::BackendKind::Tmux;
    // The Herdr socket that moves coordinator/liaison tabs to their canonical index (#2950).
    let tab_socket = (!tmux)
        .then(|| crate::tab_order::socket_for(&args.herdr_bin))
        .flatten();
    let tab_socket = tab_socket.as_deref();
    let client: Box<dyn crate::subagents::ManagedApi> = if tmux {
        Box::new(term_backend::TmuxBackend::new(
            args.tmux_bin.clone(),
            args.tmux_socket.clone(),
        ))
    } else {
        Box::new(HerdrClient::with_executable("direct", &args.herdr_bin).map_err(AgentError::from)?)
    };
    let client: &dyn crate::subagents::ManagedApi = &*client;
    let from_environment = CloudTools::from_environment(environment);
    let manager = ManagedAgents::new(client, &args.registry)?.with_cloud_tools(CloudTools {
        agentcloudctl: args.agentcloudctl_bin,
        agentterm: args.agentterm_bin,
        caller_session: caller_session(args.from_session, from_environment.caller_session),
        endpoint_explicit: args.agentcloud_url.is_some(),
        endpoint: args.agentcloud_url.or(from_environment.endpoint),
        ambient_session: from_environment.ambient_session,
        hostname: from_environment.hostname,
    });
    let mut send_waiting: Option<(Value, String)> = None;
    // A printed refusal document (`repair` with no viewer, or an
    // unproven one, #2791) still exits nonzero.
    let mut refused = false;
    // #3091: a headless send exits by its outcome, computed in the
    // send branch and applied after the shared printing below.
    let mut send_exit = 0;
    // The two `--json` documents the shared tail below finishes, remembered
    // before the match takes the command apart. `status --message` returns
    // from its own arm, so it isn't one of them.
    let list_json = matches!(&command, Commands::List(value) if value.json);
    let status_json =
        matches!(&command, Commands::Status(value) if value.json && value.message.is_none());
    let mut result = match command {
        Commands::KillPid(value) => {
            match crate::kill_pid::run_kill_pid(
                value.pid,
                &value.expect_cmdline,
                value.expect_start,
                &value.signal,
                &args.registry,
            ) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "pid": report.pid,
                            "signal": report.signal_name,
                            "comm": report.comm,
                            "cmdline_sha256": report.cmdline_sha256,
                            "starttime": report.starttime,
                            "cwd": report.cwd,
                            "log": report.log_path.display().to_string(),
                        })
                    );
                    return Ok(0);
                }
                Err(error) => {
                    eprintln!("agentctl kill-pid: refused: {error}");
                    return Ok(1);
                }
            }
        }
        Commands::Mcp => {
            return Ok(crate::mcp::serve(
                args.registry.to_string_lossy().as_ref(),
                args.herdr_bin.to_string_lossy().as_ref(),
            ));
        }
        Commands::Start(value) => {
            let agent_environment = environment("AGENTCTL_AGENT");
            let masked_override = if value.masked_paths.is_empty() {
                None
            } else {
                Some(
                    crate::masked::validate_masked_paths(&value.masked_paths, "launch")
                        .map_err(Failure::Usage)?,
                )
            };
            let cloud_flags = [
                (value.cloud_harness.is_some(), "--cloud-harness"),
                (value.provision, "--provision"),
                (value.envspec.is_some(), "--envspec"),
                (value.cloud_workspace.is_some(), "--cloud-workspace"),
                (value.node_id.is_some(), "--node-id"),
                (value.cloud_title.is_some(), "--cloud-title"),
            ]
            .into_iter()
            .filter_map(|(present, flag)| present.then_some(flag))
            .collect::<Vec<_>>();
            let mut record_edges = !value.no_edges;
            // #1342: --purpose is recorded for every harness; only an
            // agentcloud provisioning launch also forwards it (below).
            let start_purpose = value.purpose.clone();
            let (
                harness,
                mode,
                model,
                reasoning_effort,
                harness_args,
                environment,
                cloud,
                profile_pinned,
                profile_write_sandbox,
                profile_slot_isolation,
                profile_masked_paths,
                profile_no_mcp_servers,
            ) = if let Some(profile_name) = value.profile.as_deref() {
                let mut overlaps = Vec::new();
                if value.harness.is_some() {
                    overlaps.push("--harness");
                }
                if value.model.is_some() {
                    overlaps.push("--model");
                }
                if value.reasoning_effort.is_some() {
                    overlaps.push("--reasoning-effort");
                }
                if !value.harness_args.is_empty() {
                    overlaps.push("--harness-arg");
                }
                if !value.environment.is_empty() {
                    overlaps.push("--env");
                }
                overlaps.extend_from_slice(&cloud_flags);
                if !overlaps.is_empty() {
                    return Err(Failure::Usage(format!(
                        "--profile conflicts with explicit launch settings: {}",
                        overlaps.join(", ")
                    )));
                }
                let root = crate::profiles::configuration_root(&value.cwd, &args.registry, false)?;
                let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
                let profile = profiles.get(profile_name).ok_or_else(|| {
                    Failure::Usage(format!(
                        "unknown profile {profile_name:?}; run agentctl profiles --cwd {}",
                        value.cwd.display()
                    ))
                })?;
                if profile.record_edges == Some(false) {
                    record_edges = false;
                }
                (
                    profile.harness.clone(),
                    // An explicit --mode switches the profile's mode (#1879 D:
                    // any existing profile can start headless).
                    value.mode.clone().unwrap_or_else(|| profile.mode.clone()),
                    profile.model.clone(),
                    profile.reasoning_effort.clone(),
                    profile.argv.clone(),
                    profile.environment.clone(),
                    profile.cloud.clone(),
                    profile.pinned,
                    profile.write_sandbox,
                    profile.slot_isolation.clone(),
                    profile.masked_paths.clone(),
                    profile.no_mcp_servers,
                )
            } else {
                let harness = value.harness.unwrap_or_else(|| "codex".to_owned());
                let cloud = if harness == "agentcloud" {
                    Some(CloudLaunch {
                        unknown: Default::default(),
                        harness: value.cloud_harness,
                        provision: value.provision,
                        envspec: value.envspec,
                        purpose: if value.provision {
                            value.purpose.clone()
                        } else {
                            None
                        },
                        workspace: value.cloud_workspace,
                        node_id: value.node_id,
                        title: value.cloud_title,
                    })
                } else {
                    if !cloud_flags.is_empty() {
                        return Err(Failure::Usage(format!(
                            "{} apply only with --harness agentcloud",
                            cloud_flags.join(", ")
                        )));
                    }
                    crate::profiles::validate_raw_harness_arguments(
                        "launch",
                        &harness,
                        &value.harness_args,
                        value.model.is_some(),
                        value.reasoning_effort.is_some(),
                        value.resume.is_some(),
                    )?;
                    None
                };
                (
                    harness,
                    value.mode.unwrap_or_else(|| "interactive".to_owned()),
                    value.model,
                    value.reasoning_effort,
                    value.harness_args,
                    value.environment,
                    cloud,
                    None,
                    false,
                    None,
                    Vec::new(),
                    false,
                )
            };
            // agy names the effort in the model id itself (`gemini-4-neon-high`), so a
            // model alone declares it.
            let reasoning_effort = if harness == "agy" && reasoning_effort.is_none() {
                model
                    .as_deref()
                    .and_then(crate::harness::agy::model_effort)
                    .map(str::to_owned)
            } else {
                reasoning_effort
            };
            // #1216 (owner reply 321): effort is always declared by the agentctl layer,
            // never left to a harness or machine default. A profile's reasoning_effort
            // or an explicit --effort/--reasoning-effort satisfies this; neither refuses.
            if reasoning_effort.is_none() {
                let levels = crate::profiles::effort_levels(&harness)
                    .map(|levels| levels.join(", "))
                    .unwrap_or_else(|| {
                        "none, minimal, low, medium, high, xhigh, max, ultra".to_owned()
                    });
                return Err(Failure::Usage(format!(
                    "no reasoning effort declared for harness {harness:?} (mode {mode}): declare reasoning_effort in the launch profile or pass --effort LEVEL (accepted levels: {levels})"
                )));
            }
            // agy declares its effort in the model id; the declared effort must be that one.
            if harness == "agy" {
                if let Some(problem) = reasoning_effort.as_deref().and_then(|effort| {
                    crate::harness::agy::effort_mismatch(model.as_deref(), effort)
                }) {
                    return Err(Failure::Usage(problem));
                }
            }
            // #1822: an interactive launch with no bypass flag refuses here,
            // profile and ad-hoc alike (a profile was already refused at load).
            if mode == "interactive" {
                let label = match value.profile.as_deref() {
                    Some(profile) => format!("profile {profile:?}"),
                    None => format!("agent {:?} launch", value.agent.name),
                };
                crate::profiles::require_permission_bypass(&label, &harness, &harness_args)
                    .map_err(|error| Failure::Usage(error.to_string()))?;
                if let Some(warning) = crate::profiles::permission_bypass_warning(&harness) {
                    eprintln!("agentctl: warning: {label}: {warning}");
                }
            }
            if harness == "muse" {
                crate::profiles::probe_muse_model(model.as_deref())?;
            }
            // #2996: an explicit manager is validated before anything
            // starts, and wins over a profile's record_edges: false.
            if value.managed_by.is_some() {
                record_edges = true;
            }
            manager.set_start_managed_by(&value.agent.name, value.managed_by.as_deref())?;
            if let Some(takes) = &value.takes_reports {
                let names = parse_takes_reports(takes)?;
                let Some(brief_file) = value.file.clone() else {
                    return Err(Failure::Agent(AgentError::Refused(
                        "--takes-reports requires --file PATH: the brief file's content \
                         identifies the roster message, so a retry briefs nobody twice, and \
                         its path is named in the delegate command that finishes a failed \
                         move; put the brief in a file and repeat with --file PATH instead \
                         of --brief or no brief"
                            .to_owned(),
                    )));
                };
                let sender = crate::relay::proved_sender().unwrap_or_else(|| {
                    sender_header::resolve_current(
                        manager.caller_edge().map(|edge| edge.agent),
                        agent_environment.clone(),
                    )
                });
                manager.set_start_takes_reports(names, brief_file, sender);
            }
            // #3328: one slot choice for both modes. A headless lane used
            // to refuse --slot and silently drop --project-box and a
            // profile's write_sandbox, which is how headless coordinators
            // ran in project roots with the whole home writable.
            let slot = if value.project_box {
                Some(SlotLaunch {
                    slot: value
                        .box_name
                        .clone()
                        .unwrap_or_else(|| value.agent.name.clone()),
                    isolation: value.box_isolation.clone(),
                    project: value.box_project.clone(),
                    project_box: true,
                    box_writable: value.box_writable.clone(),
                    write_sandbox: profile_write_sandbox,
                    ..SlotLaunch::default()
                })
            } else if let Some(slot) = value.slot.clone() {
                Some(SlotLaunch {
                    slot,
                    isolation: value
                        .slot_isolation
                        .clone()
                        .or_else(|| profile_slot_isolation.clone()),
                    project: value.slot_project.clone(),
                    write_sandbox: profile_write_sandbox,
                    checkout_alias: value.slot_checkout_alias.clone(),
                    ..SlotLaunch::default()
                })
            } else if profile_write_sandbox {
                // #1205: the profile opted in and no --slot was given:
                // box to the slot --cwd sits in, and refuse a working
                // directory outside one rather than launching unboxed.
                // The directory is canonicalised before it's read, so
                // the default --cwd . after -C, a directory below the
                // slot and a link into it all name the same slot; the
                // resolver then makes the slot manager agree that this
                // is the slot it keeps there.
                let (slot, derived_slot_path) =
                    crate::subagents::slot_from_cwd(&value.cwd).ok_or_else(|| {
                        Failure::Usage(format!(
                            "profile {:?} has write_sandbox: pass --cwd inside a slot (worktrees/slots/<name>, or a directory below one), pass --slot, or drop the flag",
                            value.profile.as_deref().unwrap_or_default()
                        ))
                    })?;
                Some(SlotLaunch {
                    slot,
                    isolation: profile_slot_isolation.clone(),
                    write_sandbox: true,
                    derived_slot_path: Some(derived_slot_path),
                    ..SlotLaunch::default()
                })
            } else {
                None
            };
            let mut started = if mode == "headless" {
                // #1879 E: refuse up front, naming the matrix row, before any
                // record, unit or tab change.
                if let Some(refusal) = crate::subagents::headless_refusal(&harness) {
                    return Err(Failure::Usage(refusal));
                }
                let brief = match value.file {
                    Some(path) => Some(
                        fs::read_to_string(path)
                            .map_err(|error| Failure::Usage(error.to_string()))?,
                    ),
                    None => value.brief,
                };
                if !environment.is_empty() {
                    return Err(Failure::Usage(if value.profile.is_some() {
                        "the launch profile carries environment entries, which do not apply to a headless agent; pass harness options with --harness-arg in a headless profile".to_owned()
                    } else {
                        "--env does not apply to a headless agent; pass harness options with --harness-arg".to_owned()
                    }));
                }
                if let Some(effort) = reasoning_effort.as_deref() {
                    crate::profiles::validate_effort(&harness, effort)?;
                }
                manager.start_headless(
                    &value.agent.name,
                    &value.cwd,
                    crate::subagents::HeadlessStart {
                        harness,
                        model,
                        reasoning_effort: reasoning_effort.clone(),
                        arguments: harness_args,
                        session: value.resume,
                        launch: !value.no_launch,
                        brief,
                        purpose: start_purpose.clone(),
                        record_edges,
                        transport: value.transport.clone(),
                        detached: value.detached,
                        profile: value.profile.clone(),
                        masked_paths: profile_masked_paths,
                        masked_paths_override: masked_override,
                        no_mcp_servers: profile_no_mcp_servers,
                        slot,
                    },
                )?
            } else if mode != "interactive" {
                return Err(Failure::Usage(format!("Rust agentctl runs headless agents for {} (start --mode headless --harness NAME) and interactive sessions; use agentctl with the worker extension for other headless workers (the Python edition; for example DAGRUN_ENGINE=python)", crate::headless::harnesses().join(", "))));
            } else {
                if value.no_launch {
                    return Err(Failure::Usage(
                        "--no-launch applies only with --mode headless".to_owned(),
                    ));
                }
                if value
                    .backend
                    .as_deref()
                    .is_some_and(|backend| backend != selected_backend.as_str())
                {
                    return Err(Failure::Usage(format!(
                        "start --backend {} does not match the selected terminal backend {}; \
                     pass a matching --term-backend or drop --backend",
                        value.backend.as_deref().unwrap_or_default(),
                        selected_backend.as_str()
                    )));
                }
                let brief = match value.file {
                    Some(path) => Some(
                        fs::read_to_string(path)
                            .map_err(|error| Failure::Usage(error.to_string()))?,
                    ),
                    None => value.brief,
                };
                let options = StartOptions {
                    workspace_id: value.workspace_id,
                    reuse_pane: None,
                    profile: value.profile,
                    harness,
                    model,
                    resume: value.resume,
                    harness_args,
                    environment,
                    brief,
                    purpose: start_purpose,
                    startup_timeout: Duration::from_secs_f64(value.startup_timeout),
                    delivery: value.delivery.options(),
                    cloud,
                    slot,
                    record_edges,
                    masked_paths_override: masked_override,
                    no_mcp_servers: profile_no_mcp_servers,
                    skip_pretrust: false,
                    pinned: if value.pinned {
                        Some(true)
                    } else {
                        profile_pinned
                    },
                };
                let started = if let Some(effort) = reasoning_effort.as_deref() {
                    manager.start_with_reasoning_effort(
                        &value.agent.name,
                        &value.cwd,
                        effort,
                        options,
                    )?
                } else {
                    manager.start(&value.agent.name, &value.cwd, options)?
                };
                manager.bring_coordinator_tab_forward(&value.agent.name, tab_socket);
                started
            };
            // Cap warnings first, as the Python edition publishes them
            // inside its start before its CLI names the unproved caller.
            let warnings = manager.take_direct_report_warnings();
            if !warnings.is_empty() {
                started["direct_report_warnings"] = json!(warnings);
                print_direct_report_warnings(&started, "direct_report_warnings");
            }
            if let Some(warning) = manager.take_start_edge_warning() {
                eprintln!("agentctl: warning: {warning}");
                started["managed_by_warning"] = json!(warning);
            }
            if let Some(delegation) = started.get("delegation").cloned() {
                print_direct_report_warnings(&delegation, "warnings");
            }
            started
        }
        Commands::Adopt(value) => {
            let mut result = manager.adopt(
                &value.name,
                AdoptOptions {
                    pane_id: value.pane,
                    expected_workspace: value.workspace,
                    cwd: value.cwd,
                    harness: value.harness,
                    session: value.session,
                    record_edges: !value.no_edges,
                    profile: value.profile,
                },
            )?;
            manager.designate_after(&mut result, &value.name, value.as_coordinator);
            refresh_direct_report_warnings_after_designation(
                &manager,
                &mut result,
                &value.name,
                value.as_coordinator,
            );
            print_direct_report_warnings(&result, "direct_report_warnings");
            manager.bring_coordinator_tab_forward(&value.name, tab_socket);
            result
        }
        Commands::Coordinator(value) => match value.command {
            CoordinatorCommand::Set(agent) => {
                let report = manager.coordinator_set(&agent.name)?;
                print_direct_report_warnings(&report, "direct_report_warnings");
                manager.bring_coordinator_tab_forward(&agent.name, tab_socket);
                report
            }
            CoordinatorCommand::RepairReports(value) => {
                let report =
                    manager.coordinator_repair_reports(value.from.as_deref(), value.apply)?;
                print_direct_report_warnings(&report, "warnings");
                let failed = report["failed"]
                    .as_array()
                    .is_some_and(|failed| !failed.is_empty());
                write_json(&report).map_err(Failure::Output)?;
                return Ok(i32::from(failed));
            }
            CoordinatorCommand::Show => {
                let shown = manager.coordinator_show()?;
                write_json(&shown).map_err(Failure::Output)?;
                return Ok(if shown["designated"] == true { 0 } else { 1 });
            }
            CoordinatorCommand::Clear => manager.coordinator_clear()?,
            // Dispatched host-wide above, before backend selection and the
            // manager, so it never reaches a registry.
            CoordinatorCommand::PruneIndex(_) => {
                unreachable!("coordinator prune-index is dispatched before the manager")
            }
        },
        Commands::Set(value) => {
            let allow_coordinator = value.allow_coordinator;
            if allow_coordinator
                && value.args.is_none()
                && value.add_arg.is_none()
                && value.remove_arg.is_none()
            {
                return Err(Failure::Usage(
                    "--allow-coordinator applies only with --args, --add-arg or --remove-arg"
                        .to_owned(),
                ));
            }
            if let Some(mut args) = value.args {
                // A leading separator the caller typed is not an argument.
                if args.first().is_some_and(|first| first == "--") {
                    args.remove(0);
                }
                // A value equal to one of set's own flags was almost
                // certainly a later option swallowed by --args: refuse
                // and point at the `--` separator form.
                if args.iter().any(|arg| {
                    matches!(
                        arg.as_str(),
                        "--args"
                            | "--add-arg"
                            | "--remove-arg"
                            | "--clear-args"
                            | "--standing"
                            | "--no-standing"
                            | "--viewer-tab"
                            | "--no-viewer-tab"
                            | "--allow-coordinator"
                            | "--registry"
                    )
                }) {
                    return Err(Failure::Usage(
                        "--args swallowed one of set's own flags; put the arguments after a `--` separator".to_owned(),
                    ));
                }
                manager.set_launch_args_allowing(
                    &value.agent.name,
                    &crate::subagents::LaunchArgsChange::Replace(args),
                    allow_coordinator,
                )?
            } else if let Some(arg) = value.add_arg {
                manager.set_launch_args_allowing(
                    &value.agent.name,
                    &crate::subagents::LaunchArgsChange::Add(arg),
                    allow_coordinator,
                )?
            } else if value.clear_args {
                manager.set_launch_args(
                    &value.agent.name,
                    &crate::subagents::LaunchArgsChange::Clear,
                )?
            } else if let Some(flag) = value.remove_arg {
                manager.set_launch_args_allowing(
                    &value.agent.name,
                    &crate::subagents::LaunchArgsChange::Remove(flag),
                    allow_coordinator,
                )?
            } else if value.viewer_tab.is_some() || value.no_viewer_tab {
                manager.set_viewer_tab(&value.agent.name, value.viewer_tab)?
            } else {
                manager.set_standing(&value.agent.name, value.standing && !value.no_standing)?
            }
        }
        Commands::Purpose(value) => {
            manager.purpose(&value.agent.name, value.text.as_deref(), value.clear)?
        }
        Commands::Manage(value) => {
            let result = manager.manage(
                &value.agent.name,
                match (value.by, value.clear, value.pin, value.unpin) {
                    (_, _, true, _) => ManageAction::Pin,
                    (_, _, _, true) => ManageAction::Unpin,
                    (Some(manager), _, _, _) => ManageAction::By(manager),
                    (None, true, _, _) => ManageAction::Clear,
                    (None, false, _, _) => ManageAction::Caller,
                },
            )?;
            print_direct_report_warnings(&result, "direct_report_warnings");
            result
        }
        Commands::Delegate(value) => {
            let brief = fs::read_to_string(&value.brief_file).map_err(|error| {
                Failure::Usage(format!(
                    "cannot read brief file {}: {error}",
                    value.brief_file.display()
                ))
            })?;
            // The sender `send` resolves, so the roster message opens
            // with the mandatory sender header (#609).
            let sender = crate::relay::proved_sender().unwrap_or_else(|| {
                sender_header::resolve_current(
                    manager.caller_edge().map(|edge| edge.agent),
                    environment("AGENTCTL_AGENT"),
                )
            });
            let result = manager.delegate(
                &value.to,
                &value.names,
                &brief,
                &value.brief_file,
                &sender,
                value.dry_run,
            )?;
            print_direct_report_warnings(&result, "warnings");
            result
        }
        Commands::Org(value) => match value.command {
            OrgCommand::Move(value) => {
                let request = match (value.root, value.name, value.under) {
                    (Some(root), _, _) => crate::subagents::OrgMoveRequest::Root(root),
                    (_, Some(agent), Some(parent)) => {
                        crate::subagents::OrgMoveRequest::Under { agent, parent }
                    }
                    _ => unreachable!("the parser requires one move form"),
                };
                let result = manager.org_move(&request, value.dry_run)?;
                if !value.dry_run {
                    if let Some(root) = result["root"].as_str().filter(|_| {
                        result["operation"] == "root"
                            && result["root"] != result["previous_coordinator"]
                    }) {
                        // As `coordinator set` does, after the locks and
                        // the read-back: a tab move is best-effort and
                        // never part of the registry decision.
                        manager.bring_coordinator_tab_forward(root, tab_socket);
                    }
                }
                if value.json {
                    write_json(&result).map_err(Failure::Output)?;
                } else {
                    print!("{}", crate::subagents::render_org_move(&result));
                }
                return Ok(0);
            }
            OrgCommand::Speaker(value) => match value.command {
                OrgSpeakerCommand::Grant(agent) => {
                    manager.org_speaker_grant(&agent.name, crate::console::authenticate())?
                }
                OrgSpeakerCommand::Revoke(agent) => {
                    manager.org_speaker_revoke(&agent.name, crate::console::authenticate())?
                }
                OrgSpeakerCommand::List => manager.org_speaker_list()?,
            },
        },
        Commands::Tree(value) => {
            let tree = manager.tree()?;
            if value.json {
                write_json(&with_schema(tree, "agentctl-tree/v1", true))
                    .map_err(Failure::Output)?;
            } else {
                print!("{}", crate::subagents::render_tree(&tree));
            }
            return Ok(0);
        }
        Commands::Move(value) => manager.move_to_project_workspace(&value.name)?,
        Commands::Rename(value) => {
            let bindings = if value.move_bindings {
                crate::subagents::RenameBindings::Move
            } else if value.end_bindings {
                crate::subagents::RenameBindings::End
            } else {
                crate::subagents::RenameBindings::Refuse
            };
            let result = manager.rename_with_bindings(
                &value.agent.name,
                &value.new_name,
                value.keep_alias.as_deref(),
                bindings,
                &value.bridge_state,
            )?;
            // Unchecked bridges are prominent, not a footnote in the
            // result JSON (#2818 agentctl-rename-binding-guard).
            if let Some(unchecked) = result
                .get("chat_bindings_unchecked")
                .and_then(Value::as_array)
                .filter(|list| !list.is_empty())
            {
                let named: Vec<String> = unchecked
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                eprintln!(
                    "agentctl: warning: rename did not check chat bindings in {} bridge(s): {}",
                    named.len(),
                    named.join(", ")
                );
            }
            result
        }
        Commands::Alias(value) => match &value.command {
            AliasCommand::List => manager.alias_list()?,
            AliasCommand::Rm(named) => manager.alias_remove(&named.name)?,
        },
        Commands::Promote(value) => {
            manager.promote(&value.name, value.expected_token.as_deref())?
        }
        Commands::Anchor(value) => {
            if value.new_conversation {
                if !value.replace {
                    return Err(Failure::Usage(
                        "--new-conversation requires --replace".to_owned(),
                    ));
                }
                let session = value.session_id.as_deref().ok_or_else(|| {
                    Failure::Usage("--new-conversation requires --session-id NEW".to_owned())
                })?;
                let pending = if value.deliver_pending {
                    PendingChoice::Deliver
                } else if value.cancel_pending {
                    PendingChoice::Cancel
                } else {
                    PendingChoice::Refuse
                };
                manager.anchor_new_conversation(&value.agent.name, session, pending)?
            } else {
                manager.anchor(
                    &value.agent.name,
                    value.replace,
                    value.session_id.as_deref(),
                )?
            }
        }
        Commands::Redact(value) => {
            let literal = if let Some(literal) = value.literal {
                eprintln!("agentctl: warning: --literal is visible in argv, process listings and shell history; prefer --literal-file or --literal-stdin");
                literal
            } else if let Some(path) = &value.literal_file {
                let text = std::fs::read_to_string(path).map_err(|error| {
                    Failure::Usage(format!(
                        "cannot read literal file {}: {error}",
                        path.display()
                    ))
                })?;
                text.strip_suffix('\n').unwrap_or(&text).to_owned()
            } else if value.literal_stdin {
                use std::io::Read;
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|error| {
                        Failure::Usage(format!("cannot read literal from stdin: {error}"))
                    })?;
                text.strip_suffix('\n').unwrap_or(&text).to_owned()
            } else {
                return Err(Failure::Usage(
                    "redact needs one of --literal, --literal-file, or --literal-stdin".to_owned(),
                ));
            };
            manager.redact(
                &value.agent.name,
                &literal,
                value.include_archived,
                value.dry_run,
                value.no_backup,
            )?
        }
        Commands::Doctor(value) => {
            if value.archived_native_sessions
                || value.archived_native_sessions_apply
                || value.show_full_session_ids
            {
                let report = manager.archived_native_session_backfill(
                    value.archived_native_sessions_apply,
                    value.show_full_session_ids,
                )?;
                // The archived report is a different document from the
                // doctor report, so it carries a schema of its own. The flag
                // still works across the whole command, repair flags
                // included, rather than refusing somebody mid-incident.
                write_json(&with_schema(
                    report,
                    "agentctl-doctor-archived-native-sessions/v1",
                    value.json,
                ))
                .map_err(Failure::Output)?;
                return Ok(0);
            }
            let report =
                manager.doctor_repairing(value.repair_labels, value.repair_native_sessions)?;
            let clean = report["clean"] == true;
            write_json(&with_schema(report, "agentctl-doctor/v1", value.json))
                .map_err(Failure::Output)?;
            return Ok(if clean { 0 } else { 1 });
        }
        Commands::RetireStaleRegistration(value) => manager.retire_stale_registration(
            &value.agent.name,
            &crate::subagents::RetireStaleOptions {
                expected_token: value.expected_token,
                expected_record_sha256: value.expected_record_sha256,
                expected_revive_sha256: value.expected_revive_sha256,
                replacement_pane: value.replacement_pane,
                replacement_session: value.replacement_session,
                dry_run: value.dry_run,
            },
        )?,
        Commands::Stop(value) => {
            let recovery_selector = if value.retire_dead_adoption {
                Some("--retire-dead-adoption")
            } else if value.retire_dead_native {
                Some("--retire-dead-native")
            } else if value.recover_legacy_adoption {
                Some("--recover-legacy-adoption")
            } else {
                None
            };
            if let Some(selector) = recovery_selector.filter(|_| {
                value.expected_token.is_none() || value.expected_record_sha256.is_none()
            }) {
                return Err(Failure::Usage(format!(
                    "{selector} requires --expected-token and --expected-record-sha256"
                )));
            }
            if recovery_selector.is_none() && value.expected_record_sha256.is_some() {
                return Err(Failure::Usage(
                    "--expected-record-sha256 requires --recover-legacy-adoption, --retire-dead-adoption, or --retire-dead-native".to_owned(),
                ));
            }
            // The stop's whole options stand before the guard judges
            // them (#3328 review), and the guard may pin the generation
            // it judged into them.
            let mut options = StopOptions {
                expected_token: value.expected_token,
                recover_legacy_adoption: value.recover_legacy_adoption,
                retire_dead_adoption: value.retire_dead_adoption,
                retire_dead_native: value.retire_dead_native,
                expected_record_sha256: value.expected_record_sha256,
                skip_cloud_halt: value.skip_cloud_halt,
                discard_queued_input: value.discard_queued_input,
                keep_slot: value.keep_slot,
            };
            // The shared #721/#3000 guard: the legacy herdr-agent stop runs
            // it too, so neither Rust surface can strand team delivery.
            let handed_over = guard_designated_coordinator_stop(
                &manager,
                &value.agent.name,
                value.handover_to.as_deref(),
                value.force_coordinator,
                &mut options,
            )
            .map_err(|error| match error {
                CoordinatorStopError::Usage(message) => Failure::Usage(message),
                CoordinatorStopError::Agent(error) => Failure::Agent(error),
            })?;
            let stopped = manager.advised_stop_with_options(&value.agent.name, options);
            match stopped {
                Ok(report) => report,
                Err(error) => {
                    if handed_over {
                        note_handover_kept_after_failed_stop(
                            &value.agent.name,
                            value.handover_to.as_deref(),
                        );
                    }
                    return Err(error.into());
                }
            }
        }
        Commands::Revive(value) => {
            let timeout = Duration::from_secs_f64(value.startup_timeout);
            let mut result = if value.all {
                manager.revive_all(value.dry_run, timeout)?
            } else if value.archived {
                manager.revive_archived(
                    value
                        .name
                        .as_deref()
                        .expect("clap requires NAME with --archived"),
                    value.dry_run,
                    value.expected_token.as_deref(),
                    timeout,
                )?
            } else if value.fresh {
                let name = value
                    .name
                    .as_deref()
                    .expect("clap requires NAME with --fresh");
                manager
                    .mark_fresh_revive(name, "the operator asked for a fresh revive (--fresh)")?;
                manager.revive(name, false, value.expected_token.as_deref(), timeout)?
            } else if value.refresh_profile {
                let name = value
                    .name
                    .as_deref()
                    .expect("clap requires NAME with --refresh-profile");
                let refreshed = manager.refresh_profile(name)?;
                let mut result =
                    manager.revive(name, false, value.expected_token.as_deref(), timeout)?;
                result["profile_refresh"] = refreshed["changed"].clone();
                result
            } else {
                manager.revive_with(
                    value.name.as_deref().expect("clap requires NAME or --all"),
                    value.dry_run,
                    value.expected_token.as_deref(),
                    timeout,
                    value.abandon_candidate,
                )?
            };
            if !value.dry_run {
                match value.name.as_deref() {
                    Some(name) if !value.all => {
                        manager.bring_coordinator_tab_forward(name, tab_socket);
                    }
                    _ => manager.bring_every_coordinator_tab_forward(tab_socket),
                }
            }
            add_capabilities(&mut result);
            if let Some(agents) = result.get_mut("agents") {
                add_capabilities(agents);
            }
            let code =
                if !value.dry_run && result["blocked"].as_u64().is_some_and(|count| count > 0) {
                    75
                } else {
                    0
                };
            write_json(&result).map_err(Failure::Output)?;
            return Ok(code);
        }
        Commands::Restart(value) => {
            if value.team {
                let caller = std::env::var("AGENTCTL_AGENT")
                    .ok()
                    .filter(|caller| !caller.is_empty())
                    .or_else(|| {
                        manager
                            .control_view()
                            .ok()
                            .and_then(|(_, designated, _)| designated)
                    })
                    .ok_or_else(|| {
                        Failure::Usage(
                            "restart --team needs AGENTCTL_AGENT or a designated coordinator"
                                .to_owned(),
                        )
                    })?;
                manager.restart_team(
                    &caller,
                    value.when_idle,
                    Duration::from_secs_f64(value.wait_idle),
                    Duration::from_secs_f64(value.startup_timeout),
                )?
            } else {
                let name = value.name.as_deref().expect("clap requires NAME or --team");
                if let Some(profile) = value.switch_profile.as_deref() {
                    if value.dry_run {
                        manager.harness_switch_plan(
                            name,
                            profile,
                            value.expected_token.as_deref().expect("token"),
                        )?
                    } else {
                        manager.harness_switch(
                            name,
                            profile,
                            value.expected_token.as_deref().expect("token"),
                            value.when_idle,
                            Duration::from_secs_f64(value.wait_idle),
                            Duration::from_secs_f64(value.startup_timeout),
                            value.stop_background_tasks,
                            value.discard_queued_input,
                        )?
                    }
                } else {
                    let result = manager.restart_stopping(
                        name,
                        value.when_idle,
                        Duration::from_secs_f64(value.wait_idle),
                        Duration::from_secs_f64(value.startup_timeout),
                        value.stop_background_tasks,
                        value.refresh_profile,
                        value.discard_queued_input,
                    )?;
                    manager.bring_coordinator_tab_forward(name, tab_socket);
                    result
                }
            }
        }
        Commands::Replace(value) => {
            let brief = value
                .prompt
                .read()
                .map_err(Failure::Usage)?
                .ok_or_else(|| {
                    Failure::Usage(
                        "replace requires the new task's brief, as text or --file".to_owned(),
                    )
                })?;
            let handoff = value
                .handoff_file
                .as_ref()
                .map(|path| {
                    fs::read_to_string(path).map_err(|error| {
                        Failure::Usage(format!("cannot read {}: {error}", path.display()))
                    })
                })
                .transpose()?;
            if handoff.as_deref().is_some_and(|t| t.trim().is_empty()) {
                return Err(Failure::Usage(
                    "--handoff-file is empty; omit it to discard the old conversation".to_owned(),
                ));
            }
            if let Some(refusal) = interactive_prompt_size(&format!(
                "{brief}{}",
                handoff.as_deref().unwrap_or_default()
            )) {
                return Err(refusal);
            }
            // The brief is a prompt like any other, so it opens with the
            // sender header nothing suppresses (#609).
            let sender = crate::relay::proved_sender().unwrap_or_else(|| {
                sender_header::resolve_current(
                    manager.caller_edge().map(|edge| edge.agent),
                    environment("AGENTCTL_AGENT"),
                )
            });
            let options = crate::subagents::ReplaceOptions {
                brief,
                sender_header: sender_header::render(&sender, sender_header::ROUTE),
                handoff,
                profile: value.profile.clone(),
                model: value.model.clone(),
                effort: value.effort.clone(),
                purpose: value.purpose.clone(),
                pending: if value.cancel_pending {
                    crate::subagents::ReplacePending::Cancel
                } else if value.finish_pending_first {
                    crate::subagents::ReplacePending::FinishFirst
                } else {
                    crate::subagents::ReplacePending::Refuse
                },
                when_idle: value.when_idle,
                force: value.force,
                wait_idle: Duration::from_secs_f64(value.wait_idle),
                startup_timeout: Duration::from_secs_f64(value.startup_timeout),
                stop_background_tasks: value.stop_background_tasks,
                discard_queued_input: value.discard_queued_input,
                keep_bindings: value.keep_bindings,
                new_name: value.new_name.clone(),
                bindings: if value.move_bindings {
                    crate::subagents::RenameBindings::Move
                } else if value.end_bindings {
                    crate::subagents::RenameBindings::End
                } else {
                    crate::subagents::RenameBindings::Refuse
                },
                brief_inspected: value.brief_inspected,
                keep_checkout: value.keep_checkout,
                task: value.task.clone(),
                bases: value.base.clone(),
                branches: value.branch.clone(),
                expected_token: value.expected_token.clone(),
                message_id: value.message_id.clone(),
            };
            if value.dry_run {
                manager.replace_plan(&value.name, &options)?
            } else {
                let result = manager.replace(&value.name, &options)?;
                manager.bring_coordinator_tab_forward(&value.name, tab_socket);
                result
            }
        }
        Commands::Shutdown(value) => {
            let caller = std::env::var("AGENTCTL_AGENT").unwrap_or_default();
            manager.shutdown_team(&caller, Duration::from_secs_f64(value.wait))?
        }
        Commands::List(value) => {
            let mut rows = if value.no_probe {
                manager.list_showing_no_probe(value.show_argv)?
            } else {
                manager.list_showing(value.show_argv)?
            };
            // Per-registry gardening state (#2878), read-only: exact
            // unit names plus the health file, never a unit listing.
            let registry = manager.registry().to_owned();
            let health = crate::restore::default_watch_health_path();
            let (_, verdict, object) = crate::tab_gardening::status_for(
                &registry,
                &crate::restore::SystemHost,
                health.as_deref(),
            );
            if let Some(warning) = crate::tab_gardening::off_warning(&verdict) {
                eprintln!("{warning}");
            }
            for row in &mut rows {
                if let Some(object_row) = row.as_object_mut() {
                    object_row.insert("tab_hygiene".to_owned(), object.clone());
                }
            }
            if rows.is_empty() {
                // No row stands to carry the ordering facts, so a
                // journal-bearing bridge still gets said (#3085).
                for bridge in crate::tab_order::journal_unchecked_for_registry(&registry) {
                    eprintln!("agentctl: unchecked bridge: {bridge}");
                }
            }
            json!(rows)
        }
        Commands::Status(value) => {
            if let Some(message_id) = &value.message {
                let (document, code) = manager.receipt(&value.name, message_id)?;
                write_json(&with_schema(document, "agentctl-receipt/v1", value.json))
                    .map_err(Failure::Output)?;
                return Ok(code);
            }
            let mut status = manager.status_showing(&value.name, value.show_argv)?;
            let registry = manager.registry().to_owned();
            let health = crate::restore::default_watch_health_path();
            let (_, verdict, object) = crate::tab_gardening::status_for(
                &registry,
                &crate::restore::SystemHost,
                health.as_deref(),
            );
            if let Some(warning) = crate::tab_gardening::off_warning(&verdict) {
                eprintln!("{warning}");
            }
            status["tab_hygiene"] = object;
            status
        }
        Commands::Idle(value) => {
            manager.idle(&value.agent, value.since, value.until, value.limit as usize)?
        }
        Commands::Prompts(value) => manager.prompts(&value.name, None, false)?,
        Commands::Answer(value) => manager.prompts(
            &value.agent.name,
            Some((value.option, value.text.as_deref())),
            value.confirm_dangerous,
        )?,
        Commands::Console(value) => {
            return run_console(&manager, &args.registry, value);
        }
        Commands::Send(value) => {
            if value.tier.as_deref() == Some("blocker")
                && value
                    .pacing_reason
                    .as_deref()
                    .is_none_or(|reason| reason.trim().is_empty())
            {
                return Err(Failure::Usage(
                    "--tier blocker requires a nonempty --pacing-reason".into(),
                ));
            }
            if value.tier.is_some() && value.raw_slash {
                return Err(Failure::Usage(
                    "--tier does not apply to --raw-slash, whose provenance decides pacing".into(),
                ));
            }
            manager.set_pacing(value.tier.as_deref(), value.pacing_reason.as_deref());
            if value.model.is_some() {
                return Err(Failure::Usage(
                    "--model on send requires a headless worker and an installation with the worker extension (the Python edition; for example DAGRUN_ENGINE=python)"
                        .to_owned(),
                ));
            }
            // With a relationship flag the first positional is the prompt
            // text, not a recipient: `send --to-manager 'gate green'` fills
            // NAME with the text. A named recipient beside the flag (both
            // positionals, or a name with --file) is refused here.
            let raw_text = if value.to_manager || value.to_children {
                if value.prompt.file.is_some() {
                    if value.name.is_some() {
                        return Err(Failure::Usage(
                            "--to-manager/--to-children name no recipient; drop the NAME"
                                .to_owned(),
                        ));
                    }
                    value
                        .prompt
                        .read()
                        .map_err(Failure::Usage)?
                        .ok_or_else(|| {
                            Failure::Usage("send requires prompt text or --file".to_owned())
                        })?
                } else if value.prompt.text.is_some() {
                    return Err(Failure::Usage(
                        "--to-manager/--to-children name no recipient; drop the NAME".to_owned(),
                    ));
                } else if let Some(text) = &value.name {
                    if text.trim().is_empty() {
                        return Err(Failure::Usage("instruction must not be empty".to_owned()));
                    }
                    text.clone()
                } else {
                    return Err(Failure::Usage(
                        "send --to-manager/--to-children requires prompt text or --file".to_owned(),
                    ));
                }
            } else {
                if value.name.is_none() {
                    return Err(Failure::Usage(
                        "send requires a NAME, --to-manager, or --to-children".to_owned(),
                    ));
                }
                value
                    .prompt
                    .read()
                    .map_err(Failure::Usage)?
                    .ok_or_else(|| {
                        Failure::Usage("send requires prompt text or --file".to_owned())
                    })?
            };
            // --raw-slash (#2838 agentctl-model-failure-idle): the one
            // trimmed slash line, validated from the original text
            // before any stamping or target is touched, so a --file
            // trailing newline is fine and anything else queues
            // nothing.
            let raw_line = if value.raw_slash {
                Some(sender_header::validate_raw_slash(&raw_text).map_err(Failure::Usage)?)
            } else {
                None
            };
            // Every other path below delivers the prompt opened with its sender header (#609
            // sender-header-mandatory), slash-shaped text included; nothing suppresses it.
            let route = if value.urgent {
                sender_header::URGENT_ROUTE
            } else {
                sender_header::ROUTE
            };
            let sender = crate::relay::proved_sender().unwrap_or_else(|| {
                sender_header::resolve_current(
                    manager.caller_edge().map(|edge| edge.agent),
                    environment("AGENTCTL_AGENT"),
                )
            });
            // Relationship addressing (#1904): resolve the recipient(s) and
            // the extra header fields each copy carries. (target, fields,
            // per-target message id, via designated coordinator)
            let mut via_coordinator = false;
            let targets: SendTargets = if value.to_manager {
                let caller = manager.proved_caller()?;
                let (target, fallback) = manager.manager_target(&caller)?;
                via_coordinator = fallback;
                let fields = if fallback {
                    vec![(
                        "to-manager".to_owned(),
                        "none recorded; designated coordinator".to_owned(),
                    )]
                } else {
                    Vec::new()
                };
                vec![(target, fields, value.message_id.clone())]
            } else if value.to_children {
                let caller = manager.proved_caller()?;
                let children = manager.live_children(&caller)?;
                if children.is_empty() {
                    return Err(Failure::Usage(format!(
                        "agent {caller:?} manages no live agent in this registry; \
                             `send --to-children` has nobody to deliver to"
                    )));
                }
                children
                    .into_iter()
                    .map(|child| {
                        let id = value.message_id.as_ref().map(|id| format!("{id}-{child}"));
                        (child, Vec::new(), id)
                    })
                    .collect()
            } else {
                let target = value.name.clone().ok_or_else(|| {
                    Failure::Usage(
                        "send requires a NAME, --to-manager, or --to-children".to_owned(),
                    )
                })?;
                let fields = match &sender {
                    sender_header::Sender::Agent(name) => manager
                        .skip_level_for(name, &target)
                        .map(|mark| vec![("skip-level".to_owned(), mark)])
                        .unwrap_or_default(),
                    sender_header::Sender::Other(_) => Vec::new(),
                };
                vec![(target, fields, value.message_id.clone())]
            };
            // The designated coordinator's sends end with the status-file requests still
            // waiting for it, by name (#862 watch-status-requests).
            if let sender_header::Sender::Agent(name) = &sender {
                if manager.designated_coordinator().ok().flatten().as_deref() == Some(name) {
                    send_waiting = waiting_requests(&args.registry, name);
                }
            }
            // A raw slash is preflighted for EVERY target before any
            // copy is delivered: an interactive pane, and a proved
            // sender with standing over that target. Any refusal here
            // queues nothing, so --to-children never starts half a
            // command. The preflight's provenance is deliberately not
            // kept: each copy is authorized again inside its target's
            // delivery lock, and that fresh decision is the one queued
            // (#2838), so no lock wait can stale it. The owner-console
            // proof is computed once here; the authorization consults it
            // only when no registered caller can be proved.
            if let Some(line) = &raw_line {
                if let Some(refusal) = interactive_prompt_size(line) {
                    return Err(refusal);
                }
                let owner_console = crate::console::authenticate();
                for (target, _, _) in &targets {
                    if manager.is_headless(target)? {
                        return Err(Failure::Usage(format!(
                            "--raw-slash applies to interactive pane agents; \
                             {target:?} is headless, so nothing was queued"
                        )));
                    }
                    if manager.is_cloud(target)? {
                        return Err(Failure::Usage(format!(
                            "--raw-slash applies to interactive pane agents; \
                             {target:?} is an agentcloud agent, so nothing was queued"
                        )));
                    }
                    manager.authorize_raw_slash(target, owner_console.clone())?;
                }
            }
            if value.tier.is_some() {
                for (target, _, _) in &targets {
                    if manager.is_headless(target)? || manager.is_cloud(target)? {
                        return Err(Failure::Usage(format!(
                            "--tier applies to interactive agents; {target:?} has no watcher drain, so nothing was queued"
                        )));
                    }
                }
            }
            let headless_codes = std::cell::RefCell::new(Vec::new());
            // One delivery through the ordinary per-target path; `value`
            // supplies the delivery options shared by every copy.
            let deliver = |target: &str,
                           text: &str,
                           message_id: Option<&str>,
                           raw: bool|
             -> std::result::Result<Value, Failure> {
                if raw {
                    // Authorized inside the target's delivery lock
                    // (#2838), on top of the all-target preflight: the
                    // manager takes the lock first and only then computes
                    // the owner-console proof and the registry snapshot,
                    // so the registry as it stands then decides: a
                    // target stopped or a standing lost while an earlier
                    // copy was delivered or this copy waited for the lock
                    // refuses this copy, a replaced target is judged as
                    // the generation now registered, and the fresh
                    // provenance is the one queued.
                    // The bare line with its provenance, no header
                    // fields: idle-gated, proved by the harness's
                    // answer, and refused again by the manager if the
                    // target stopped being an interactive pane.
                    let not_after = value.ttl.map(|ttl| {
                        crate::agent::now_millis().saturating_add((ttl * 1000.0).ceil() as u64)
                    });
                    return if value.queue_only {
                        Ok(json!(manager.queue_identified_raw_slash(
                            target,
                            text,
                            not_after,
                            value.supersede_key.as_deref(),
                            message_id,
                            &crate::console::authenticate,
                        )?))
                    } else {
                        Ok(json!(manager.send_identified_raw_slash(
                            target,
                            text,
                            DrainOptions {
                                not_after,
                                deadline: value.deadline.map(Duration::from_secs_f64),
                                ..value.delivery.options()
                            },
                            message_id,
                            value.supersede_key.as_deref(),
                            &crate::console::authenticate,
                        )?))
                    };
                }
                if manager.is_headless(target)? {
                    let not_after = value.ttl.map(|ttl| {
                        crate::agent::now_millis().saturating_add((ttl * 1000.0).ceil() as u64)
                    });
                    // #2590: receipt first — the persisted id goes to
                    // stderr before any wait, so a caller timeout never
                    // hides it and stdout stays one JSON document. It names
                    // the resolved agent (never a typed alias, and the
                    // recipient a relationship send chose) and the receipt
                    // command, as a finished send's JSON does (#2874), so
                    // the line alone is enough to follow the prompt.
                    let resolved = manager.resolved_agent_name(target);
                    let receipt = |id: &str| {
                        use std::io::Write as _;
                        let mut out = std::io::stderr().lock();
                        let _ = serde_json::to_writer(
                            &mut out,
                            &json!({"agent": resolved, "message_id": id,
                                    "outcome": "pending", "queued": true,
                                    "receipt": format!("agentctl receipt {resolved} {id}")}),
                        );
                        let _ = out.write_all(b"\n");
                        let _ = out.flush();
                    };
                    let sent = manager.send_headless_with_receipt(
                        target,
                        text,
                        message_id,
                        value.urgent,
                        value.delivery.deliver_while_working,
                        not_after,
                        value.supersede_key.as_deref(),
                        headless_send_wait(
                            value.queue_only,
                            value.delivery.options().ready_timeout,
                        ),
                        &receipt,
                    )?;
                    headless_codes
                        .borrow_mut()
                        .push(headless_send_exit(sent.outcome, value.queue_only));
                    Ok(json!(sent))
                } else if manager.is_cloud(target)? {
                    if value.ttl.is_some() {
                        return Err(Failure::Usage(
                        "--ttl applies to interactive agents; agentcloud journals the prompt at once"
                            .to_owned(),
                    ));
                    }
                    if value.supersede_key.is_some() {
                        return Err(Failure::Usage(
                        "--supersede-key applies to interactive and headless agents; agentcloud journals the prompt at once"
                            .to_owned(),
                    ));
                    }
                    if value.urgent {
                        return Err(Failure::Usage(
                        "--urgent applies to interactive agents; agentcloud journals the prompt at once"
                            .to_owned(),
                    ));
                    }
                    Ok(manager.send_cloud(target, text, message_id)?)
                } else if let Some(refusal) = interactive_prompt_size(text) {
                    Err(refusal)
                } else if value.queue_only {
                    let not_after = value.ttl.map(|ttl| {
                        crate::agent::now_millis().saturating_add((ttl * 1000.0).ceil() as u64)
                    });
                    Ok(json!(manager.queue_identified(
                        target,
                        text,
                        not_after,
                        value.supersede_key.as_deref(),
                        message_id,
                    )?))
                } else if value.urgent {
                    Ok(manager.send_urgent(
                        target,
                        text,
                        DrainOptions {
                            deadline: value.deadline.map(Duration::from_secs_f64),
                            ..value.delivery.options()
                        },
                        message_id,
                        Duration::from_secs_f64(value.boundary_wait),
                    )?)
                } else {
                    let not_after = value.ttl.map(|ttl| {
                        crate::agent::now_millis().saturating_add((ttl * 1000.0).ceil() as u64)
                    });
                    let result = manager.send_identified(
                        target,
                        text,
                        DrainOptions {
                            not_after,
                            deadline: value.deadline.map(Duration::from_secs_f64),
                            ..value.delivery.options()
                        },
                        message_id,
                        value.supersede_key.as_deref(),
                    )?;
                    let mut document = json!(result);
                    // A prompt typed into a busy harness can land in its queue, which counts as
                    // leaving the composer; say so instead of reporting a quiet delivery.
                    if result.outcome == crate::agent::QueueOutcome::Delivered {
                        if let Ok(Some(turn)) = manager.turn(target) {
                            if let Some(warning) = queued_warning(target, &turn) {
                                eprintln!("agentctl send: {warning}");
                                document["queued_behind_turn"] = json!(true);
                                document["warning"] = json!(warning);
                                document["turn"] = turn;
                            }
                        }
                    }
                    Ok(document)
                }
            };
            if value.to_children {
                let mut deliveries = Vec::new();
                let mut recipients = Vec::new();
                let mut first_error: Option<Failure> = None;
                for (target, fields, message_id) in &targets {
                    let body = match &raw_line {
                        Some(line) => line.clone(),
                        None => sender_header::stamp_with_fields(&raw_text, &sender, route, fields),
                    };
                    match deliver(target, &body, message_id.as_deref(), raw_line.is_some()) {
                        Ok(mut document) => {
                            document["agent"] = json!(target);
                            name_recipient(&manager, target, &mut document);
                            recipients.push(target.clone());
                            deliveries.push(document);
                        }
                        Err(error) => {
                            deliveries.push(json!({
                                "agent": target,
                                "error": failure_message(&error),
                            }));
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if recipients.is_empty() {
                    return Err(first_error.unwrap_or_else(|| {
                        Failure::Usage("send --to-children delivered to nobody".to_owned())
                    }));
                }
                send_exit = worst_send_exit(&headless_codes.borrow());
                json!({
                    "to_children": true,
                    "sender": sender.label(),
                    "recipients": recipients,
                    "deliveries": deliveries,
                })
            } else {
                let (target, fields, message_id) = &targets[0];
                let body = match &raw_line {
                    Some(line) => line.clone(),
                    None => sender_header::stamp_with_fields(&raw_text, &sender, route, fields),
                };
                let mut document =
                    match deliver(target, &body, message_id.as_deref(), raw_line.is_some()) {
                        Ok(document) => document,
                        // A send that did not end delivered still names its recipient and how to
                        // follow it (#2874 agentctl-send-pending-no-recipient).
                        Err(Failure::Agent(error)) if error.undelivered().is_some() => {
                            let message = error.undelivered().expect("checked undelivered");
                            let mut document = json!({
                                "outcome": error.outcome().map(QueueOutcome::as_str),
                                "message_id": message.message_id,
                                "artifact": message.artifact,
                                "error": error.to_string(),
                                "safe_to_retry": error.safe_to_retry(),
                                "still_queued": error.still_queued(),
                                "resend": error.resend(),
                            });
                            name_recipient(&manager, target, &mut document);
                            write_json(&document).map_err(Failure::Output)?;
                            return Ok(error.exit_code());
                        }
                        Err(error) => return Err(error),
                    };
                name_recipient(&manager, target, &mut document);
                send_exit = worst_send_exit(&headless_codes.borrow());
                if value.to_manager {
                    document["to_manager"] = json!(true);
                    document["recipient"] = json!(target);
                    document["via_coordinator"] = json!(via_coordinator);
                }
                document
            }
        }
        Commands::SetEffort(value) => {
            manager.set_effort(&value.agent.name, &value.level, value.urgent)?
        }
        Commands::SetModel(value) => {
            if value.live {
                manager.set_model_live(&value.agent.name, &value.model)?
            } else {
                manager.set_model(&value.agent.name, &value.model)?
            }
        }
        Commands::Interrupt(value) => manager.headless_control(&value.name, "interrupt")?,
        Commands::Approvals(value) => manager.headless_approvals(&value.name)?,
        Commands::Approve(value) => answer_prompt(
            &manager,
            &value,
            crate::headless::approval::Decision::Approve,
        )?,
        Commands::Deny(value) => {
            answer_prompt(&manager, &value, crate::headless::approval::Decision::Deny)?
        }
        Commands::Compact(value) => manager.compact_headless(&value.name)?,
        Commands::Takeover(value) => manager.takeover_headless(
            &value.agent.name,
            &crate::subagents::TakeoverOptions {
                workspace: value.workspace.clone(),
                interrupt: value.interrupt,
                wait: Duration::from_secs(value.wait),
                claude_bin: value.claude_bin.clone(),
            },
        )?,
        Commands::Handover(value) => {
            let report = manager.handover(&value.old, &value.new)?;
            print_direct_report_warnings(&report["designation"], "direct_report_warnings");
            report
        }
        Commands::Handback(value) => {
            manager.handback_headless(&value.agent.name, Duration::from_secs(value.wait))?
        }
        Commands::Turnover(value) => {
            let result = manager.turnover_headless(
                &value.agent.name,
                &crate::subagents::TurnoverOptions {
                    handoff_timeout: Duration::from_secs(value.handoff_timeout),
                    wait: Duration::from_secs(value.wait),
                    interrupt: value.interrupt,
                    handoff_file: value.handoff_file.clone(),
                    no_ask: value.no_ask,
                    abort: value.abort,
                },
            )?;
            write_json(&result).map_err(Failure::Output)?;
            let done = result["turned_over"] == true || result["aborted"] == true;
            return Ok(if done { 0 } else { 75 });
        }
        Commands::TakeoverHold(value) => {
            return Ok(manager.run_takeover_hold(
                &value.agent.name,
                &value.token,
                value.claude_bin.as_deref(),
            )?);
        }
        Commands::HeadlessMuseExecRelay(value) => {
            return Ok(crate::headless::muse::run_exec_relay(
                &value.session,
                &value.muse_bin,
                value.model.as_deref(),
                value.provider.as_deref(),
                value.disable_sandbox,
            ));
        }
        // Dispatched before any setup at the top of `run`.
        Commands::LeanHook(value) => {
            return run_lean_hook(&args.registry, &args.herdr_bin, &value);
        }
        Commands::CommandGuardHook(value) => {
            return run_command_guard_hook(&args.registry, &args.herdr_bin, &value);
        }
        Commands::RunHeadless(value) => {
            let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
                signal_hook::flag::register(signal, terminate.clone())
                    .map_err(|error| Failure::Usage(format!("cannot handle signals: {error}")))?;
            }
            return Ok(manager.run_headless_declared(
                &value.agent.name,
                value.claude_bin.as_deref(),
                value.effort.as_deref(),
                if value.masked_paths.is_empty() {
                    None
                } else {
                    Some(
                        crate::masked::validate_masked_paths(&value.masked_paths, "launch")
                            .map_err(Failure::Usage)?,
                    )
                },
                value.tool_preview_lines.map(|lines| lines as usize),
                Some(crate::subagents::HeadlessApprovals {
                    enabled: !value.no_approvals,
                    timeout: value.approval_timeout.map(Duration::from_secs),
                    cgroup_check: !value.approval_shared_cgroup,
                }),
                terminate,
            )?);
        }
        Commands::Cancel(value) => {
            manager.cancel_message(&value.agent.name, &value.message_id, &value.reason)?
        }
        Commands::Receipt(value) => {
            let (document, code) = manager.receipt(&value.agent.name, &value.message_id)?;
            write_json(&with_schema(document, "agentctl-receipt/v1", value.json))
                .map_err(Failure::Output)?;
            return Ok(code);
        }
        Commands::Drain(value) => {
            let options = DrainOptions {
                deadline: value.deadline.map(Duration::from_secs_f64),
                lock_timeout: value.lock_timeout.map(Duration::from_secs_f64),
                max_items: value
                    .max_items
                    .map(|limit| usize::try_from(limit).unwrap_or(usize::MAX)),
                ..value.delivery.options()
            };
            let headless = manager.is_headless(&value.agent.name)?;
            let result = if headless {
                manager.drain_headless(&value.agent.name, &options)?
            } else {
                manager.drain(&value.agent.name, options)?
            };
            let mut document = json!(result);
            if let Some(alias) = manager.alias_use() {
                document["alias"] = alias;
            }
            write_json(&document).map_err(Failure::Output)?;
            return Ok(drain_exit(headless, &result));
        }
        Commands::Queue(value) => match value.action {
            QueueAction::Retire(value) => {
                if value.dry_run && value.entries.is_empty() && !value.all_pending {
                    let pending = manager.pending_queue_entries(&value.agent.name)?;
                    write_json(&json!({
                        "agent": value.agent.name,
                        "dry_run": true,
                        "pending": pending,
                    }))
                    .map_err(Failure::Output)?;
                    return Ok(0);
                }
                if !value.all_pending && value.entries.is_empty() {
                    return Err(Failure::Usage(
                        "agentctl queue retire needs --entry, --all-pending, or --dry-run"
                            .to_owned(),
                    ));
                }
                let reason = match (&value.reason, value.dry_run) {
                    (Some(reason), _) if !reason.trim().is_empty() => reason.as_str(),
                    (_, true) => "",
                    _ => {
                        return Err(Failure::Usage(
                            "agentctl queue retire needs a non-empty --reason".to_owned(),
                        ));
                    }
                };
                let retired = manager.retire_queue(
                    &value.agent.name,
                    &value.entries,
                    value.all_pending,
                    reason,
                    value.dry_run,
                )?;
                let settled = crate::queue_retire::all_settled(&retired);
                write_json(&json!({
                    "agent": value.agent.name,
                    "dry_run": value.dry_run,
                    "retired": retired,
                }))
                .map_err(Failure::Output)?;
                return Ok(if settled { 0 } else { 1 });
            }
        },
        Commands::Failed(value) => match value.action {
            FailedAction::List(agent) => {
                let entries = manager.failed_entries(&agent.name)?;
                write_json(&json!({"agent": agent.name, "failed": entries}))
                    .map_err(Failure::Output)?;
                return Ok(0);
            }
            FailedAction::Ack(value) => {
                if !value.all && value.ids.is_empty() {
                    return Err(Failure::Usage(
                        "agentctl failed ack needs --all or at least one MESSAGE_ID".to_owned(),
                    ));
                }
                let moved = manager.ack_failed(&value.agent.name, &value.ids, value.all)?;
                write_json(&json!({"agent": value.agent.name, "acked": moved}))
                    .map_err(Failure::Output)?;
                return Ok(0);
            }
        },
        Commands::Read(value) => {
            let text = if manager.is_cloud(&value.agent.name)? {
                if value.since_turn.is_some() || value.output == "since_turn" {
                    return Err(Failure::Usage("agentcloud agents support --output last, tail, or all; since_turn requires a headless transcript".to_owned()));
                }
                manager.read_cloud(&value.agent.name, value.lines as usize, &value.output)?
            } else {
                if !matches!(value.output.as_str(), "tail" | "all") || value.since_turn.is_some() {
                    return Err(Failure::Usage("interactive agents expose terminal snapshots; last/since_turn require headless transcripts (read a headless worker with the Python edition; for example DAGRUN_ENGINE=python)".to_owned()));
                }
                manager.read(&value.agent.name, value.lines as usize)?
            };
            if value.json {
                // Through `write_json`, like every other document, so a token
                // in the terminal text is masked the same way it is
                // everywhere else unless --show-tokens was given.
                write_json(&json!({
                    "schema": "agentctl-read/v1",
                    "name": value.agent.name,
                    "output": value.output,
                    "text": text,
                }))
                .map_err(Failure::Output)?;
            } else {
                print!("{text}");
            }
            return Ok(0);
        }
        Commands::Wait(value) => {
            manager.wait(&value.agent.name, Duration::from_secs_f64(value.timeout))?
        }
        Commands::Goal(value) => manager.goal(
            &value.agent.name,
            value.prompt.read().map_err(Failure::Usage)?.as_deref(),
            DrainOptions {
                deadline: value.deadline.map(Duration::from_secs_f64),
                ..value.delivery.options()
            },
            value
                .goal_command_json
                .as_ref()
                .map(|command| command.0.as_slice()),
        )?,
        Commands::RebindSlot(value) => manager.rebind_slot(&value.name)?,
        Commands::BindSession(value) => manager.bind_session(
            &value.agent.name,
            &value.session,
            value
                .goal_command_json
                .as_ref()
                .map(|command| command.0.as_slice()),
        )?,
        Commands::BindProfile(value) => {
            manager.bind_profile(&value.agent.name, &value.profile, &value.expected_token)?
        }
        Commands::Attach(value) => manager.attach(&value.name)?,
        Commands::AttachSelf(value) => {
            let mut result = manager.attach_self(
                &value.agent.name,
                &value.cwd,
                StartOptions {
                    workspace_id: value.workspace_id,
                    harness: "agentcloud".to_owned(),
                    startup_timeout: Duration::from_secs_f64(value.startup_timeout),
                    // The session registers itself; it is nobody's worker.
                    record_edges: false,
                    ..StartOptions::default()
                },
            )?;
            manager.designate_after(&mut result, &value.agent.name, value.as_coordinator);
            refresh_direct_report_warnings_after_designation(
                &manager,
                &mut result,
                &value.agent.name,
                value.as_coordinator,
            );
            print_direct_report_warnings(&result, "direct_report_warnings");
            manager.bring_coordinator_tab_forward(&value.agent.name, tab_socket);
            result
        }
        Commands::Reset(value) => manager.reset(&value.name)?,
        Commands::Repair(value) => {
            let result = manager.repair(&value.name)?;
            refused = matches!(result["state"].as_str(), Some("no-viewer" | "unproven"));
            result
        }
        Commands::Migrate(value) => {
            manager.migrate(&value.agent.name, &value.backend, value.mode.as_deref())?
        }
        Commands::Progress(value) => {
            let result = manager.progress(
                &value.name,
                value.file,
                value.matching,
                value.shell,
                value.hours,
                value.clear,
            )?;
            write_json(&result).map_err(Failure::Output)?;
            return Ok(i32::from(result["cleared"] == false));
        }
        Commands::Pause(value) => manager.pause(&value.name, true)?,
        Commands::Resume(value) => manager.pause(&value.name, false)?,
        Commands::Capabilities(_)
        | Commands::MigrateLayout(_)
        | Commands::Quickstart
        | Commands::Userguide
        | Commands::Chat(_)
        | Commands::Inbox(_)
        | Commands::Profiles(_)
        | Commands::Skill(_)
        | Commands::CodexGoal(_)
        | Commands::Restore(_)
        | Commands::RestoreTeams(_)
        | Commands::Team(_)
        | Commands::InstallUnits(_)
        | Commands::Services(_)
        | Commands::Watch(_)
        | Commands::WatchAgents(_)
        | Commands::Tabs(_)
        | Commands::Health(_)
        | Commands::Hold(_)
        | Commands::Tail(_)
        | Commands::History(_)
        | Commands::Pacing(_)
        | Commands::Recovery(_)
        | Commands::StartRecovery(_)
        | Commands::Requests(_) => {
            unreachable!()
        }
    };
    // A name resolved through a rename alias reports the agent it reached
    // and the alias it came through (#1777).
    if let Some(alias) = manager.alias_use() {
        if result.is_object() {
            if result["name"].as_str() == alias["old"].as_str() {
                result["name"] = alias["new"].clone();
            }
            result["alias"] = alias;
        }
    }
    add_capabilities(&mut result);
    if let Some((waiting, _)) = &send_waiting {
        result["waiting_requests"] = waiting.clone();
    }
    // `list` prints every row it could read; an unreadable row makes the listing incomplete.
    let incomplete = result.as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row.get("record_error").and_then(Value::as_bool) == Some(true))
    });
    // The `list --json` envelope goes on here and not in the `List` arm,
    // after `add_capabilities` and after the check above. Capabilities reach
    // a row through an array and not through an envelope's `agents`, and the
    // incomplete check reads that same array, so wrapping any earlier would
    // drop every row's capabilities and turn an incomplete listing's exit 1
    // into 0 without anything failing loudly. The envelope names the
    // registry that answered, which is worth having precisely because
    // discovery can find one above the caller.
    let result = if list_json {
        json!({
            "schema": "agentctl-list/v1",
            "registry": absolute_lexical(manager.registry()).display().to_string(),
            "agents": result,
        })
    } else {
        with_schema(result, "agentctl-status/v1", status_json)
    };
    write_json(&result).map_err(Failure::Output)?;
    if let Some((_, line)) = &send_waiting {
        eprintln!("agentctl send: {line}");
    }
    if send_exit != 0 {
        return Ok(send_exit);
    }
    Ok(i32::from(incomplete || refused))
}

/// The warning `send` prints when its prompt is waiting in the harness's own queue behind a
/// running turn (#570 agent-progress-monitoring), from the agent's `turn` view; `None` when the
/// harness holds no queued input.
/// The open status-file requests the coordinator `name` has waiting (#862 watch-status-requests),
/// as a JSON list and the line `send` ends with (`0 waiting`, or `N more waiting: A 12m (...),
/// ...`); `None` when the registry has no status-requests.json. A configuration that cannot be
/// read is said in the line, so the coordinator learns the list is missing rather than empty.
/// A partial scan (#3042 status-request-state-failures) is
/// `{"requests": [...], "errors": [...]}` and an `incomplete:` line naming each agent that
/// could not be read, never a plain `0 waiting`; the send itself still delivers, because a
/// damaged status file is no reason to hold a message.
fn waiting_requests(registry: &Path, name: &str) -> Option<(Value, String)> {
    let unreadable = |error: String| {
        Some((
            json!({"error": error}),
            format!("status requests unreadable: {error}"),
        ))
    };
    match crate::status_requests::StatusConfig::load(registry) {
        Ok(None) => None,
        Ok(Some(config)) => {
            let skip = std::collections::BTreeSet::from([name.to_owned()]);
            match crate::status_requests::scan(
                registry,
                &config,
                &skip,
                std::time::SystemTime::now(),
            ) {
                Ok(scan) => {
                    let line =
                        crate::status_requests::scan_waiting_line(&scan.open, &scan.problems, true);
                    let value = if scan.problems.is_empty() {
                        json!(scan.open)
                    } else {
                        json!({"requests": scan.open, "errors": scan.problems})
                    };
                    Some((value, line))
                }
                Err(error) => unreadable(error),
            }
        }
        Err(error) => unreadable(error),
    }
}

/// `agentctl requests`: print the open status-file requests, skipping the designated
/// `coordinator`'s own status file.
/// Every agent's failed-queue entries (#903 queue-failed-digest), as
/// `failed_queue` rows for `agentctl requests`: agent, id, sender, first
/// line and arrival label, newest first per agent.
/// Parse `--health-timeout-for UNIT=SECONDS` entries into per-unit timeouts.
fn parse_health_timeouts(
    entries: &[String],
) -> Result<std::collections::BTreeMap<String, Duration>, Failure> {
    let mut timeouts = std::collections::BTreeMap::new();
    for entry in entries {
        let (unit, seconds) = entry.split_once('=').ok_or_else(|| {
            Failure::Usage(format!("--health-timeout-for {entry:?}: use UNIT=SECONDS"))
        })?;
        let seconds: u64 = seconds
            .parse()
            .ok()
            .filter(|value| (10..=3600).contains(value))
            .ok_or_else(|| {
                Failure::Usage(format!(
                    "--health-timeout-for {entry:?}: seconds must be 10-3600"
                ))
            })?;
        timeouts.insert(unit.to_owned(), Duration::from_secs(seconds));
    }
    Ok(timeouts)
}

fn failed_queue_rows(registry: &Path) -> Vec<Value> {
    let mut rows = Vec::new();
    let Ok(names) = agent_queue::registry::names(registry) else {
        return rows;
    };
    for agent in names {
        let Ok(directory) = agent_queue::registry::directory(registry, &agent) else {
            continue;
        };
        for entry in crate::failed_digest::failed_entries(&directory.join("queue")) {
            rows.push(json!({
                "agent": agent,
                "id": entry.id,
                "sender": entry.sender,
                "first_line": entry.first_line,
                "label": entry.label,
                "error": entry.error,
            }));
        }
    }
    rows
}

fn failed_queue_text(failed: &[Value]) -> String {
    let mut text = String::new();
    for row in failed {
        text.push_str(&format!(
            "{} {}: {} {} {}\n",
            row["agent"].as_str().unwrap_or("?"),
            row["label"].as_str().unwrap_or("?"),
            row["id"].as_str().unwrap_or("?"),
            row["sender"].as_str().unwrap_or("?"),
            row["first_line"].as_str().unwrap_or("")
        ));
    }
    text
}

/// A whole `requests` failure (#3042 status-request-state-failures):
/// the error by name, the failed-queue rows that were still read beside
/// it, and exit 1.
fn requests_failure(error: &str, failed: &[Value], as_json: bool) -> Result<i32, Failure> {
    eprintln!("agentctl requests: {error}");
    if as_json {
        // The requests document, still: it names the error and carries the
        // failed-queue rows that were read beside it, so it keeps its shape
        // and its exit status instead of becoming an error envelope that
        // would drop those rows.
        write_json(
            &json!({"schema": "agentctl-requests/v1", "error": error, "failed_queue": failed}),
        )
        .map_err(Failure::Output)?;
    } else {
        print!("{}", failed_queue_text(failed));
    }
    Ok(1)
}

fn run_requests(registry: &Path, coordinator: Option<&str>, as_json: bool) -> Result<i32, Failure> {
    // Failed-queue entries are listed whether or not status-file requests
    // are configured (#903): a parked possibly_submitted message must not
    // stay invisible because a team never turned status files on.
    let failed = failed_queue_rows(registry);
    let config = match crate::status_requests::StatusConfig::load(registry) {
        Ok(Some(config)) => config,
        Ok(None) => {
            return requests_failure(
                &format!(
                    "status requests are not configured: {} is missing",
                    registry.join(crate::status_requests::CONFIG_FILE).display()
                ),
                &failed,
                as_json,
            );
        }
        Err(error) => return requests_failure(&error, &failed, as_json),
    };
    let skip: std::collections::BTreeSet<String> =
        coordinator.map(str::to_owned).into_iter().collect();
    let scan = match crate::status_requests::scan(
        registry,
        &config,
        &skip,
        std::time::SystemTime::now(),
    ) {
        Ok(scan) => scan,
        Err(error) => return requests_failure(&error, &failed, as_json),
    };
    // A partial scan still lists what was proved, names each agent it
    // could not read, and exits 1: an incomplete list is not a clean one.
    let line = crate::status_requests::scan_waiting_line(&scan.open, &scan.problems, false);
    let incomplete = !scan.problems.is_empty();
    if as_json {
        let mut document = json!({"schema": "agentctl-requests/v1", "waiting": line, "requests": scan.open, "failed_queue": failed});
        if incomplete {
            document["errors"] = json!(scan.problems);
        }
        write_json(&document).map_err(Failure::Output)?;
        return Ok(i32::from(incomplete));
    }
    let mut text = format!("{line}\n");
    for request in &scan.open {
        text.push_str(&format!(
            "{} {}m {}:{} {}\n",
            request.agent,
            request.age_minutes,
            request.path.display(),
            request.line,
            request.heading
        ));
    }
    for problem in &scan.problems {
        text.push_str(&format!("error: {}: {}\n", problem.agent, problem.error));
    }
    text.push_str(&failed_queue_text(&failed));
    print!("{text}");
    Ok(i32::from(incomplete))
}

/// Refuse an interactive prompt too large to type, or warn about one that harnesses show
/// collapsed (#705 oversized-prompt).
fn interactive_prompt_size(text: &str) -> Option<Failure> {
    match crate::agent::prompt_size_check(text) {
        Err(refusal) => Some(Failure::Usage(refusal)),
        Ok(Some(warning)) => {
            eprintln!("agentctl send: {warning}");
            None
        }
        Ok(None) => None,
    }
}

fn queued_warning(name: &str, turn: &Value) -> Option<String> {
    if turn["harness_queued"].as_u64().unwrap_or(0) == 0 {
        return None;
    }
    let mut text = "queued: ".to_owned();
    match turn["age_seconds"].as_f64() {
        Some(age) => text.push_str(&format!(
            "{name} has been inside one turn for {}",
            crate::turn_state::format_age(age)
        )),
        None => text.push_str(&format!("{name} is inside a turn")),
    }
    let place = match turn["harness_queue"].as_str() {
        Some("codex-end-of-turn") => {
            "Codex's queued follow-up inputs, submitted only when the turn ends"
        }
        Some("codex-next-tool-call") => "Codex's queue for the next tool call",
        Some("claude-queued") => "Claude Code's queued messages, taken at its next tool boundary",
        Some("muse-queued") => "Muse's queued input, submitted when the turn ends",
        _ => "the harness's queue",
    };
    text.push_str(&format!("; the prompt waits in {place}"));
    let earlier = turn["undelivered"].as_u64().unwrap_or(0).saturating_sub(1);
    if earlier > 0 {
        text.push_str(&format!(
            "; {earlier} earlier message{} also undelivered",
            if earlier == 1 { " is" } else { "s are" }
        ));
    }
    text.push_str(&format!(
        ". `agentctl send {name} --urgent TEXT` interrupts the turn and submits them"
    ));
    Some(text)
}

/// Gather one production driver run for a registry: designated config,
/// resolved binaries, escalation routes, and the wake argv that
/// re-enters through `team kick` itself.
fn to_team_action(action: &TeamActAction) -> crate::team_driver::TeamAction {
    match action {
        TeamActAction::Facts => crate::team_driver::TeamAction::Facts,
        TeamActAction::Revive { agent } => crate::team_driver::TeamAction::Revive {
            agent: agent.clone(),
        },
        TeamActAction::StartUnit { unit } => {
            crate::team_driver::TeamAction::StartUnit { unit: unit.clone() }
        }
        TeamActAction::ResetUnit { unit } => {
            crate::team_driver::TeamAction::ResetUnit { unit: unit.clone() }
        }
        TeamActAction::Drain { agent } => crate::team_driver::TeamAction::Drain {
            agent: agent.clone(),
        },
        TeamActAction::KillPid {
            pid,
            expect_cmdline,
            expect_start,
            boot_id,
            signal,
        } => crate::team_driver::TeamAction::KillPid {
            pid: *pid,
            expect_cmdline: expect_cmdline.clone(),
            expect_start: expect_start.clone(),
            boot_id: boot_id.clone(),
            signal: signal.clone(),
        },
        TeamActAction::DeclareDone => crate::team_driver::TeamAction::DeclareDone,
        TeamActAction::Escalate { text } => {
            crate::team_driver::TeamAction::Escalate { text: text.clone() }
        }
    }
}

fn value_run_agent_prompt(value: &Recovery) -> PathBuf {
    let named = match &value.command {
        RecoveryCommand::Install(install) => install.run_agent_prompt.as_ref(),
        RecoveryCommand::Smoke(smoke) => smoke.run_agent_prompt.as_ref(),
        RecoveryCommand::Status(_) => None,
    };
    named
        .cloned()
        .unwrap_or_else(|| PathBuf::from("run-agent-prompt"))
}

fn team_driver_prep(
    registry: &Path,
    herdr_global: &Path,
    flags: &TeamDriverFlags,
) -> Result<
    (
        HerdrClient,
        crate::team_driver::ProductionInputs,
        crate::team_driver::DriverOptions,
        Option<String>,
    ),
    Failure,
> {
    let herdr_bin = resolve_herdr_bin(registry, herdr_global);
    let client = HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
    // Effective, as restore's own load is (#3071): the driver restores.
    let mut config = crate::restore::RestoreConfig::load_for_watch(registry)?;
    let designation_problem = designation_problem(&client, registry, &mut config);
    let escalation = match &flags.escalation_config {
        Some(path) => crate::team_escalate::load_escalation_config(path)?,
        None => match crate::team_escalate::default_escalation_config_path() {
            Some(path) => crate::team_escalate::load_escalation_config(&path)?,
            None => crate::team_escalate::EscalationConfig::default(),
        },
    };
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agentctl"));
    let mut wake_argv = vec![
        exe.display().to_string(),
        "--registry".to_owned(),
        registry.display().to_string(),
        "--herdr-bin".to_owned(),
        herdr_bin.display().to_string(),
        "team".to_owned(),
        "kick".to_owned(),
        "--startup-timeout".to_owned(),
        flags.startup_timeout.to_string(),
        "--handoff-timeout-seconds".to_owned(),
        flags.handoff_timeout_seconds.to_string(),
        "--ack-timeout-seconds".to_owned(),
        flags.ack_timeout_seconds.to_string(),
    ];
    if let Some(dir) = &flags.state_dir {
        wake_argv.push("--state-dir".to_owned());
        wake_argv.push(dir.display().to_string());
    }
    if let Some(path) = &flags.escalation_config {
        wake_argv.push("--escalation-config".to_owned());
        wake_argv.push(path.display().to_string());
    }
    let options = crate::team_driver::DriverOptions {
        state_dir: flags.state_dir.clone(),
        handoff_timeout: Duration::from_secs(flags.handoff_timeout_seconds),
        ack_timeout: Duration::from_secs(flags.ack_timeout_seconds),
        lead: config.coordinator.clone(),
        hostname: crate::subagents::local_hostname().unwrap_or_else(|| "unknown".to_owned()),
        wake_argv,
    };
    let inputs = crate::team_driver::ProductionInputs {
        config,
        startup_timeout: Duration::from_secs_f64(flags.startup_timeout),
        wrkslots: crate::subagents::project_wrkslots(registry),
        herdr_bin,
        escalation,
    };
    Ok((client, inputs, options, designation_problem))
}

/// Make `config` follow the registry's coordinator designation, or say why it cannot: a thin
/// concrete-client spelling of [`crate::restore::designation_problem`], which carries the logic.
fn designation_problem(
    client: &HerdrClient,
    registry: &Path,
    config: &mut crate::restore::RestoreConfig,
) -> Option<String> {
    crate::restore::designation_problem(client, registry, config)
}

/// The agentcloud session input is sent from: `--from-session`, else `$AGENTCLOUD_SESSION_ID`.
/// An explicit empty value selects human attribution; the send path refuses it when the process
/// runs inside a different agentcloud session than the recipient's.
fn caller_session(flag: Option<String>, environment: Option<String>) -> Option<String> {
    match flag {
        Some(session) if session.is_empty() => None,
        Some(session) => Some(session),
        None => environment.filter(|session| !session.is_empty()),
    }
}

/// The bridge an agent-facing `chat` command reads, and with `reply_id` the request that gave it
/// (#707 chat-prompt-anatomy): see `crate::chat_lookup`. The caller is the registered agent whose
/// harness runs this command in the bridge's registry, else `AGENTCTL_AGENT`.
fn chat_target(
    registry: &Path,
    herdr_bin: &Path,
    target: &ChatTarget,
    reply_id: Option<&str>,
) -> Result<crate::chat_lookup::Resolved, Failure> {
    let agent_variable = std::env::var("AGENTCTL_AGENT")
        .ok()
        .filter(|name| crate::subagents::name(name).is_ok());
    let caller = |candidate: &Path| -> Result<Option<String>, String> {
        let client =
            HerdrClient::with_executable("direct", herdr_bin).map_err(|error| error.to_string())?;
        let manager = ManagedAgents::new(&client, candidate).map_err(|error| error.to_string())?;
        // Ancestry outranks the session word; the session names the
        // caller only where no record pins this process. A registry
        // that cannot be proved is the lookup's error, never nobody.
        let session = std::env::var("AGENTCLOUD_SESSION_ID")
            .ok()
            .filter(|session| !session.is_empty());
        manager.caller_agent_checked(session.as_deref())
    };
    crate::chat_lookup::resolve(
        &crate::chat_lookup::Query {
            state: target.bridge_state.as_deref(),
            name: target.bridge.as_deref(),
            reply_id,
            registry,
        },
        std::env::var_os(crate::chat_lookup::BRIDGE_VARIABLE)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        agent_variable.as_deref(),
        &caller,
    )
    .map_err(|problem| lookup_failure(&problem))
}

/// The bind-guard caller proof for this process (#2839
/// agentctl-bind-guard), also the chat command authorship proof
/// (#3060 chat-authorship-events): the checked caller over every
/// record of the resolved registry — ancestry first, then exactly
/// one matching cloud session record — with the token marker of
/// the same record that proved the name, else the approve-style
/// owner terminal proof. The host relay proof is installed only
/// around a relayed `send`, so it names no chat caller. An
/// unreadable registry or record, an ambiguous pin, or a consulted
/// duplicate session is unproved, never agent or operator.
/// Nothing verifies that the resolved `--registry` is the bridge's
/// registry; a bridge state does not prove it, so a wrong registry
/// can yield unknown or a name proved only there. Gathering
/// contacts no Herdr, helper, or provider and refuses no command
/// itself, though the bind guard may refuse a restricted caller.
fn bind_caller_proof(registry: &Path, herdr_bin: &Path) -> crate::chat_service::BindCallerProof {
    let Ok(client) = HerdrClient::with_executable("direct", herdr_bin) else {
        return crate::chat_service::BindCallerProof::Unproved;
    };
    let Ok(manager) = ManagedAgents::new(&client, registry) else {
        return crate::chat_service::BindCallerProof::Unproved;
    };
    let session = std::env::var("AGENTCLOUD_SESSION_ID")
        .ok()
        .filter(|session| !session.is_empty());
    bind_caller_proof_from(
        &manager,
        session.as_deref(),
        crate::console::owner_terminal_proof(&crate::console::owner_terminal_facts()),
    )
}

/// [`bind_caller_proof`] from its gathered parts, so tests present
/// ancestry, a session word, and a terminal without a process.
/// A checked error is `Unproved` even at a terminal: flattening it
/// to nobody would turn a corrupt registry into the operator.
pub(crate) fn bind_caller_proof_from<A: crate::subagents::ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    cloud_session: Option<&str>,
    owner_terminal: bool,
) -> crate::chat_service::BindCallerProof {
    match manager.caller_proof_checked(cloud_session) {
        Ok(caller_agent) => {
            crate::chat_service::BindCallerProof::decide(caller_agent, owner_terminal)
        }
        Err(_) => crate::chat_service::BindCallerProof::Unproved,
    }
}

fn lookup_failure(problem: &str) -> Failure {
    Failure::Chat(crate::chat_service::ChatServiceError::Runtime(
        crate::chat_runtime::ChatRuntimeError::Invalid(problem.to_owned()),
    ))
}

/// What a failure says, for a page that reports it instead of exiting.
fn failure_text(failure: &Failure) -> String {
    match failure {
        Failure::Chat(error) => error.to_string(),
        Failure::Usage(text) => text.clone(),
        Failure::Agent(error) => error.to_string(),
        Failure::Output(error) => error.to_string(),
        Failure::Stop(_) | Failure::Inbox(_) => "lookup failed".to_owned(),
    }
}

fn run_chat(registry: PathBuf, herdr_bin: PathBuf, chat: Chat) -> Result<i32, Failure> {
    // The compile-time registry, not a runtime lock: mutations are
    // fenced at `begin_mutation`, where lock order is known (gap
    // commands and run need the runner first, init state may not
    // stand, launch has an empty-directory case), never by a
    // command list here.
    let _fence_class = chat_command_class(&chat.command);
    match chat.command {
        ChatCommand::Quickstart => {
            print!("{}", crate::CHAT_QUICKSTART);
            Ok(0)
        }
        ChatCommand::Userguide => {
            print!("{}", crate::CHAT_USER_GUIDE);
            Ok(0)
        }
        ChatCommand::Status(value) => {
            let mut result =
                crate::chat_service::status(&value.dir(&registry)).map_err(Failure::Chat)?;
            with_agent_lock(&mut result, &registry);
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Grant(value) => {
            let result = crate::chat_service::grant(
                &value.state.dir(&registry),
                &value.senders,
                value.all_members,
                value.duration,
                value.note.as_deref(),
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Grants(value) => {
            let listing = crate::chat_service::grants(&value.state.dir(&registry), value.json)
                .map_err(Failure::Chat)?;
            write_text(&listing).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Revoke(value) => {
            let result = crate::chat_service::revoke(&value.state.dir(&registry), &value.senders)
                .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::GrantLimit(value) => {
            let result =
                crate::chat_service::grant_limit(&value.state.dir(&registry), value.duration)
                    .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::RetryCheckpointGap(value) => {
            let result = crate::chat_service::retry_checkpoint_gap(
                &value.state.dir(&registry),
                &crate::chat_runtime::CheckpointGapRetryApproval {
                    expected_gap_sha256: &value.expected_gap_sha256,
                    expected_checkpoint_sha256: &value.expected_checkpoint_sha256,
                    expected_configuration_sha256: &value.expected_configuration_sha256,
                    keep_cursor: &value.keep_cursor,
                    evidence_path: &value.evidence_file,
                    evidence_sha256: &value.evidence_sha256,
                },
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::RetryBoundaryGap(value) => {
            let result = crate::chat_service::retry_boundary_gap(
                &value.state.dir(&registry),
                &crate::chat_runtime::GapRetryApproval {
                    expected_gap_sha256: &value.expected_gap_sha256,
                    expected_checkpoint_sha256: &value.expected_checkpoint_sha256,
                    expected_configuration_sha256: &value.expected_configuration_sha256,
                    keep_cursor: &value.keep_cursor,
                    evidence_path: &value.evidence_file,
                    evidence_sha256: &value.evidence_sha256,
                },
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::AcceptCheckpointBoundary(value) => {
            let result = crate::chat_service::accept_checkpoint_boundary(
                &value.state.dir(&registry),
                &crate::chat_runtime::CheckpointBoundaryAcceptance {
                    expected_checkpoint_sha256: &value.expected_checkpoint_sha256,
                    expected_configuration_sha256: &value.expected_configuration_sha256,
                    keep_cursor: &value.keep_cursor,
                },
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Health(value) => {
            let state_dir = value.state.dir(&registry);
            let options = crate::chat_service::health::HealthOptions {
                stale_after: value.stale_after,
            };
            // A journal is judged before any client, registry, or
            // target exists here (#3085): nothing is probed.
            let report =
                match crate::chat_service::health::journal_health(&state_dir, &registry, options) {
                    Some(report) => report,
                    None => {
                        let client = HerdrClient::with_executable("direct", &herdr_bin)
                            .map_err(AgentError::from)?;
                        // The target is looked up in the registry the bridge itself runs with (#791).
                        let choice = crate::chat_service::health::choose_registry(
                            &registry,
                            crate::chat_service::health::bridge_registry(&state_dir),
                        );
                        let manager = ManagedAgents::new(&client, &choice.probe)?;
                        crate::chat_service::health::health(&state_dir, &manager, options, choice)
                            .map_err(Failure::Chat)?
                    }
                };
            if value.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code())
        }
        ChatCommand::Jam(value) => {
            let jam = crate::chat_latency::Jam {
                start_millis: value.start,
                end_millis: value.end.unwrap_or_else(crate::chat_runtime::unix_millis),
                cause: value.cause,
                source: "operator".to_owned(),
                request: None,
                note: value.note,
            };
            let state = value.state.dir(&registry);
            let bridge = crate::chat_runtime::BridgeState::inspect(&state)
                .map_err(|e| Failure::Usage(e.to_string()))?;
            let _gate = bridge
                .begin_mutation()
                .map_err(|e| Failure::Usage(e.to_string()))?;
            crate::chat_latency::append_jam(&state, &jam).map_err(Failure::Usage)?;
            write_json(&serde_json::json!(jam)).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Latency(value) if value.export => {
            let state = value.state.dir(&registry);
            let bridge = crate::chat_runtime::BridgeState::inspect(&state)
                .map_err(|e| Failure::Usage(e.to_string()))?;
            let _gate = bridge
                .begin_mutation()
                .map_err(|e| Failure::Usage(e.to_string()))?;
            let now = crate::chat_runtime::unix_millis();
            let today = crate::chat_latency::et_date(now as f64 / 1_000.0);
            let day = crate::chat_latency::day_number(&today).unwrap_or(0);
            let (this_monday, _) = crate::chat_latency::iso_week(day);
            let path = crate::chat_latency::export_week(&state, this_monday - 7, now)
                .map_err(Failure::Usage)?;
            write_text(&format!("{}\n", path.display())).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Latency(value) if value.by.is_none() && !value.backfill => {
            let (document, text) = crate::chat_service::latency::latency(
                &value.state.dir(&registry),
                crate::chat_service::latency::LatencyOptions {
                    since_millis: value.since,
                    last: usize::from(value.last),
                    exclude_jams: value.exclude_jams,
                },
            )
            .map_err(Failure::Chat)?;
            if value.json {
                write_json(&document).map_err(Failure::Output)?;
            } else {
                write_text(&text).map_err(Failure::Output)?;
            }
            Ok(0)
        }
        ChatCommand::Latency(value) => {
            let state = value.state.dir(&registry);
            if value.backfill {
                let bridge = crate::chat_runtime::BridgeState::inspect(&state)
                    .map_err(|e| Failure::Usage(e.to_string()))?;
                let _gate = bridge
                    .begin_mutation()
                    .map_err(|e| Failure::Usage(e.to_string()))?;
                let folded = bridge
                    .fold_latency_summaries_public()
                    .map_err(|e| Failure::Usage(e.to_string()))?;
                eprintln!(
                    "agentctl: folded {folded} request(s) into {}",
                    state.join("latency").display()
                );
            }
            let today = crate::chat_latency::et_date(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64()),
            );
            let dimensions =
                crate::chat_latency::parse_dimensions(value.by.as_deref().unwrap_or("profile"))
                    .map_err(Failure::Usage)?;
            let valid_day = |day: &str| crate::chat_latency::day_number(day).is_some();
            let since = value.since_day.as_deref().unwrap_or("0000-01-01");
            let until = value.until.as_deref().unwrap_or(&today);
            if (since != "0000-01-01" && !valid_day(since)) || !valid_day(until) {
                return Err(Failure::Usage(
                    "--since-day/--until need YYYY-MM-DD".to_owned(),
                ));
            }
            let summaries = crate::chat_latency::read_window(&state, since, until);
            // Merge each group's days before computing quantiles.
            let groups = crate::chat_latency::group(&summaries, &dimensions, value.exclude_jams);
            if value.json {
                let rows: Vec<_> = groups
                    .iter()
                    .map(|(values, group)| {
                        let mut row = serde_json::Map::new();
                        for (name, value) in dimensions.iter().zip(values) {
                            row.insert((*name).to_owned(), serde_json::json!(value));
                        }
                        row.insert(
                            "folded".to_owned(),
                            serde_json::json!(group.iter().map(|s| s.folded).sum::<u64>()),
                        );
                        row.insert(
                            "stages".to_owned(),
                            serde_json::Value::Object(crate::chat_latency::stages_json(group)),
                        );
                        serde_json::Value::Object(row)
                    })
                    .collect();
                write_json(&serde_json::json!({
                    "by": dimensions,
                    "exclude_jams": value.exclude_jams,
                    "profiles": rows,
                }))
                .map_err(Failure::Output)?;
            } else {
                for (values, group) in &groups {
                    println!(
                        "{} ({} requests)",
                        values.join(" / "),
                        group.iter().map(|s| s.folded).sum::<u64>()
                    );
                    let merged = crate::chat_latency::merge(group);
                    for stage in crate::chat_latency::STAGES {
                        let counts = &merged[stage];
                        let total: u32 = counts.iter().sum();
                        if total == 0 {
                            continue;
                        }
                        let median = crate::chat_latency::quantile_bucket(counts, 0.5)
                            .map(crate::chat_latency::bucket_label)
                            .unwrap_or_default();
                        let p90 = crate::chat_latency::quantile_bucket(counts, 0.9)
                            .map(crate::chat_latency::bucket_label)
                            .unwrap_or_default();
                        println!("  {stage}: n={total} median {median} p90 {p90}");
                    }
                }
            }
            Ok(0)
        }
        ChatCommand::Repoint(value) => {
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            // A chat repoint is urgent work (#2834), like the bridge itself.
            let manager = ManagedAgents::new(&client, &registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Urgent);
            let requested_by = crate::sender_header::resolve_current(
                manager.caller_edge().map(|edge| edge.agent),
                std::env::var("AGENTCTL_AGENT").ok(),
            );
            let (result, code) = crate::chat_service::repoint(
                &value.state.dir(&registry),
                &manager,
                &value.agent,
                value.pane.as_deref(),
                requested_by.label(),
                Duration::from_secs(u64::from(value.wait)),
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::Inspect(value) => {
            let result =
                crate::chat_service::inspect_request(&value.state.dir(&registry), &value.request)
                    .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Stranded(value) => {
            // Read-only by construction (#2809): no bridge-state open, no agent lock, no lock.
            let report = crate::chat_stranded::report(
                &value.state.dir(&registry),
                &registry,
                &crate::chat_stranded::Options {
                    older_than: value.older_than,
                    all: value.all,
                    now_millis: crate::chat_runtime::unix_millis(),
                },
            );
            if value.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(report.exit_code)
        }
        ChatCommand::Settle(value) => {
            let by = value.by.clone().unwrap_or_else(|| {
                crate::sender_header::resolve_current(None, std::env::var("AGENTCTL_AGENT").ok())
                    .label()
                    .to_owned()
            });
            let result = crate::chat_service::settle_request(
                &value.state.dir(&registry),
                &value.key,
                match value.settle_as {
                    SettleAs::Delivered => crate::chat_runtime::SettlementKind::Delivered,
                    SettleAs::Abandoned => crate::chat_runtime::SettlementKind::Abandoned,
                },
                &by,
                value.reason.as_deref(),
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Retire(value) => {
            let by = value.by.clone().unwrap_or_else(|| {
                crate::sender_header::resolve_current(None, std::env::var("AGENTCTL_AGENT").ok())
                    .label()
                    .to_owned()
            });
            let outcome = crate::chat_service::retire_request(
                &value.state.dir(&registry),
                &crate::chat_runtime::RetireRequest {
                    identifier: &value.key,
                    reason: &value.reason,
                    by: &by,
                    force: value.force,
                    registry: &registry,
                    now_millis: crate::chat_runtime::unix_millis(),
                },
            )
            .map_err(Failure::Chat)?;
            write_json(&outcome.document).map_err(Failure::Output)?;
            Ok(if !outcome.retired {
                1
            } else if outcome.owner_not_told {
                75
            } else {
                0
            })
        }
        ChatCommand::MigrateState(value) => {
            let (report, code) = crate::chat_lookup::migrate_state(
                &value.bridge_state,
                &registry,
                value.name.as_deref(),
                value.apply,
            );
            write_json(&report).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::Deregister(value) => {
            // The current agent identity, pane-registered ones
            // included: this reads registry records and process
            // ancestry alone, so deregister still contacts no
            // terminal backend and spawns no child.
            let registered = if value.apply && value.by.is_none() {
                HerdrClient::with_executable("direct", &herdr_bin)
                    .ok()
                    .and_then(|client| {
                        let manager = ManagedAgents::new(&client, &registry).ok()?;
                        std::env::var("AGENTCLOUD_SESSION_ID")
                            .ok()
                            .filter(|session| !session.is_empty())
                            .and_then(|session| manager.agent_for_cloud_session(&session))
                            .or_else(|| manager.caller_edge().map(|edge| edge.agent))
                    })
            } else {
                None
            };
            let default_author = match crate::sender_header::resolve_current(
                registered,
                std::env::var("AGENTCTL_AGENT").ok(),
            ) {
                crate::sender_header::Sender::Agent(name) => name,
                crate::sender_header::Sender::Other(_) => "operator".to_owned(),
            };
            let (report, code) = crate::chat_runtime::deregister::deregister(
                &crate::chat_runtime::deregister::DeregisterOptions {
                    registry: registry.clone(),
                    bridge: value.bridge,
                    bridge_state: value.bridge_state,
                    successor_state: value.successor_state,
                    archive_to: value.archive_to,
                    apply: value.apply,
                    expected_bridge_id: value.expected_bridge_id,
                    expected_state: value.expected_state,
                    expected_plan_sha256: value.expected_plan_sha256,
                    reason: value.reason,
                    by: value.by,
                    default_author,
                    write_off_open_work: value.write_off_open_work,
                    now_millis: crate::chat_runtime::unix_millis(),
                    index: crate::chat_lookup::index_directory(),
                },
            )
            .map_err(Failure::Usage)?;
            write_json(&report).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::Help(value) => {
            let mut command = <Cli as clap::CommandFactory>::command();
            if let Some(topic) = value.topic.as_deref() {
                if let Some(chat) = command.find_subcommand_mut("chat") {
                    if let Some(subcommand) = chat.find_subcommand_mut(topic) {
                        let help = subcommand
                            .clone()
                            .bin_name(format!("agentctl chat {topic}"))
                            .render_long_help();
                        write_text(&help.to_string()).map_err(Failure::Output)?;
                        return Ok(0);
                    }
                }
            }
            let page = match value.topic.as_deref() {
                None => crate::chat_lookup::generic_help(None, None),
                Some(reply_id) => {
                    match chat_target(&registry, &herdr_bin, &value.target, Some(reply_id)) {
                        Ok(crate::chat_lookup::Resolved {
                            state,
                            request: Some(key),
                            registry: bridge_registry,
                        }) => {
                            let found_by_lookup = value.target.bridge_state.is_none()
                                && value.target.bridge.is_none();
                            match crate::chat_runtime::BridgeState::inspect(&state) {
                                Ok(bridge) => {
                                    // The target's kind, as `chat run` learns it from the
                                    // registry. It names the source only: a headless or
                                    // unknown target gets marker lines like any other
                                    // target the bridge reads (#3055).
                                    let agent = bridge.config().agent_name.clone();
                                    let (headless, unknown) = bridge_registry
                                        .as_deref()
                                        .and_then(|path| {
                                            let client =
                                                HerdrClient::with_executable("direct", &herdr_bin)
                                                    .ok()?;
                                            let manager = ManagedAgents::new(&client, path).ok()?;
                                            Some((
                                                manager.is_headless(&agent).unwrap_or(false),
                                                manager.is_unknown_harness(&agent).unwrap_or(false),
                                            ))
                                        })
                                        .unwrap_or((false, false));
                                    // Follow the request's recorded reply mode (#1974),
                                    // so a request an older build prompted command-only
                                    // keeps matching help. Forced bridge configuration
                                    // in the inspected state outranks a recorded marker
                                    // mode (#3055), because nothing printed is captured
                                    // then; a run flag is not in that state. With none
                                    // recorded, marker lines are the default, and the
                                    // help page itself gives a bound request the command.
                                    let bridge = bridge.with_headless_target(headless);
                                    let bridge = match bridge.recorded_reply_mode(&key) {
                                        Some(command_only) => bridge
                                            .with_command_only_replies(command_only)
                                            .with_transcriptless_target(false),
                                        None => bridge.with_transcriptless_target(unknown),
                                    };
                                    bridge
                                        .with_prompt_commands(crate::chat_runtime::PromptCommands {
                                            bare: found_by_lookup,
                                            discoverable: found_by_lookup,
                                        })
                                        .help_page(reply_id, &key)
                                }
                                Err(error) => crate::chat_lookup::generic_help(
                                    Some(reply_id),
                                    Some(&error.to_string()),
                                ),
                            }
                        }
                        Ok(_) => crate::chat_lookup::generic_help(
                            Some(reply_id),
                            Some("it names no request"),
                        ),
                        Err(failure) => crate::chat_lookup::generic_help(
                            Some(reply_id),
                            Some(&failure_text(&failure)),
                        ),
                    }
                }
            };
            write_text(&page).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Thread(value) => {
            let resolved = chat_target(
                &registry,
                &herdr_bin,
                &value.target,
                value.reply_id.as_deref(),
            )?;
            let thread = match (value.thread, &resolved.request) {
                (Some(thread), _) => thread,
                (None, Some(key)) => {
                    match crate::chat_runtime::BridgeState::inspect(&resolved.state)
                        .and_then(|state| state.thread_of_request(key))
                    {
                        Ok(thread) => thread,
                        // A retired request is a final answer, not a failure
                        // to retry: name it and exit 69 (#2455).
                        Err(
                            error @ crate::chat_runtime::ChatRuntimeError::RequestRetired { .. },
                        ) => {
                            eprintln!("agentctl: {error}");
                            return Ok(69);
                        }
                        Err(error) => return Err(Failure::Chat(error.into())),
                    }
                }
                (None, None) => {
                    return Err(Failure::Usage(
                        "chat thread requires a reply ID or --thread".to_owned(),
                    ))
                }
            };
            let history = crate::chat_service::thread_history(&resolved.state, &thread, value.last)
                .map_err(Failure::Chat)?;
            write_text(&history).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Sent(value) => {
            let resolved = chat_target(
                &registry,
                &herdr_bin,
                &value.target,
                value.reply_id.as_deref(),
            )?;
            let listing = match crate::chat_service::sent_replies(
                &resolved.state,
                value.request.as_deref().or(resolved.request.as_deref()),
                value.last,
                value.json,
            ) {
                Ok(listing) => listing,
                // As for `chat thread`: a retired request is final (#2455).
                Err(crate::chat_service::ChatServiceError::Runtime(
                    error @ crate::chat_runtime::ChatRuntimeError::RequestRetired { .. },
                )) => {
                    eprintln!("agentctl: {error}");
                    return Ok(69);
                }
                Err(error) => return Err(Failure::Chat(error)),
            };
            write_text(&listing).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::LateBlocks(value) => {
            let resolved = chat_target(
                &registry,
                &herdr_bin,
                &value.target,
                value.reply_id.as_deref(),
            )?;
            let listing = crate::chat_service::late_blocks(
                &registry,
                &resolved.state,
                value.request.as_deref().or(resolved.request.as_deref()),
            )
            .map_err(Failure::Chat)?;
            write_text(&listing).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Alarm(value) => {
            if value.bridge_down && value.action != AlarmVerb::Ack {
                return Err(Failure::Usage(
                    "chat alarm takes --bridge-down only with ack".to_owned(),
                ));
            }
            let action = match (value.action, &value.duration) {
                (AlarmVerb::Snooze, Some(duration)) => crate::chat_service::AlarmAction::Snooze(
                    crate::stale_composer::parse_duration(duration).map_err(Failure::Usage)?,
                ),
                (AlarmVerb::Snooze, None) => {
                    return Err(Failure::Usage(
                        "chat alarm snooze needs a DURATION".to_owned(),
                    ))
                }
                (_, Some(_)) => {
                    return Err(Failure::Usage(
                        "chat alarm takes a DURATION only with snooze".to_owned(),
                    ))
                }
                (AlarmVerb::Status, None) => crate::chat_service::AlarmAction::Status,
                (AlarmVerb::Ack, None) if value.bridge_down => {
                    crate::chat_service::AlarmAction::AckBridgeDown
                }
                (AlarmVerb::Ack, None) => crate::chat_service::AlarmAction::Ack,
                (AlarmVerb::Clear, None) => crate::chat_service::AlarmAction::Clear,
            };
            let resolved = chat_target(&registry, &herdr_bin, &value.target, None)?;
            let (output, code) =
                crate::chat_service::alarm_with_code(&resolved.state, &action, value.json)
                    .map_err(Failure::Chat)?;
            write_text(&output).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::Held(value) => {
            let resolved = chat_target(&registry, &herdr_bin, &value.target, None)?;
            let action = match (&value.send, &value.drop) {
                (Some(handle), _) => crate::chat_service::HeldAction::Send(handle.clone()),
                (None, Some(handle)) => crate::chat_service::HeldAction::Drop(handle.clone()),
                (None, None) => crate::chat_service::HeldAction::List,
            };
            let output = crate::chat_service::held(&resolved.state, &action, value.json)
                .map_err(Failure::Chat)?;
            write_text(&output).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Publish(value) => {
            let removal = match &value.file {
                Some(file) => removable_chat_file(file, value.keep_file)?,
                None => None,
            };
            let body = value.read_message().map_err(Failure::Usage)?;
            let metadata = match &value.reply_to {
                Some(target) => Some(
                    crate::chat_runtime::reply_to_metadata(&value.channel_id, target).ok_or_else(
                        || {
                            Failure::Usage(
                                "chat publish --reply-to must name a Slack message of \
                                 --channel-id, as <channel>/messages/<ts> or a bare ts"
                                    .to_owned(),
                            )
                        },
                    )?,
                ),
                None => None,
            };
            // #3060: caller proof only; a gathering failure is
            // unknown and never refuses the publish. `--reply-to`
            // above stays provider metadata.
            let proof = bind_caller_proof(&registry, &herdr_bin);
            let result = crate::chat_service::publish_checked(
                &value.state.dir(&registry),
                &value.channel_id,
                value.thread_id.as_deref(),
                &value.request_id,
                &body,
                value.slack_format,
                metadata,
                value.allow_duplicates,
                &proof.post_context(crate::chat_runtime::AuthorOrigin::CliPublish),
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            if let Some(file) = &removal {
                remove_chat_file(file);
            }
            Ok(0)
        }
        ChatCommand::OpenThread(value) => {
            let body = value.read_message().map_err(Failure::Usage)?;
            let proof = bind_caller_proof(&registry, &herdr_bin);
            let result = crate::chat_service::open_thread(
                &value.state.dir(&registry),
                &registry,
                value.channel_id.as_deref(),
                &value.agent,
                &body,
                &proof,
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Bindings(value) => {
            let state = match (&value.target.bridge_state, &value.target.bridge) {
                (Some(state), _) => Some(state.clone()),
                (None, Some(name)) => Some(crate::chat_lookup::named_state(&registry, name)),
                (None, None) => None,
            };
            let listing =
                crate::chat_service::bindings(&registry, state.as_deref(), &value.agent, value.all)
                    .map_err(Failure::Chat)?;
            if value.json {
                write_json(&listing.document).map_err(Failure::Output)?;
            } else {
                write_text(&listing.text).map_err(Failure::Output)?;
            }
            Ok(0)
        }
        ChatCommand::Unbind(value) => {
            let proof = bind_caller_proof(&registry, &herdr_bin);
            let result = crate::chat_service::unbind(
                &value.state.dir(&registry),
                &value.thread,
                value.reason.as_deref(),
                &proof,
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::RebindThread(value) => {
            let proof = bind_caller_proof(&registry, &herdr_bin);
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            // A thread rebind is urgent work, like the bridge and a repoint.
            let manager = ManagedAgents::new(&client, &registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Urgent);
            let (result, code) = crate::chat_service::rebind_thread(
                &value.state.dir(&registry),
                &manager,
                &crate::chat_service::RebindThreadOptions {
                    thread_id: &value.thread,
                    channel_id: value.channel_id.as_deref(),
                    root_message_id: value.root_message_id.as_deref(),
                    agent_name: &value.agent,
                    dry_run: value.dry_run,
                    wait: Duration::from_secs(u64::from(value.wait)),
                },
                &proof,
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::BindingHealth(value) => {
            let report =
                crate::chat_service::binding_health(&registry, &value.state.dir(&registry))
                    .map_err(Failure::Chat)?;
            if value.json {
                write_json(&report.document).map_err(Failure::Output)?;
            } else {
                write_text(&report.text).map_err(Failure::Output)?;
            }
            Ok(0)
        }
        ChatCommand::Reply(value) => {
            let removal = removable_chat_file(&value.file, value.keep_file)?;
            let body = value.read_reply()?;
            let reply_id = value
                .reply_id_word
                .as_deref()
                .or(value.reply_id.as_deref())
                .ok_or_else(|| Failure::Usage("chat reply requires a reply ID".to_owned()))?;
            // An explicit state and request, as every prompt before #707 chat-prompt-anatomy
            // printed, are used as given; otherwise the reply ID finds the bridge and request.
            let (state, key) = match (&value.target.bridge_state, &value.request) {
                (Some(state), Some(key)) => (state.clone(), key.clone()),
                _ => {
                    let resolved =
                        chat_target(&registry, &herdr_bin, &value.target, Some(reply_id))?;
                    let key = value
                        .request
                        .clone()
                        .or(resolved.request)
                        .ok_or_else(|| lookup_failure("the reply ID names no request"))?;
                    (resolved.state, key)
                }
            };
            // Link tokens that will stay plain are the author's to fix, so say
            // so now (#658); the reply itself is still stored and sent.
            if let Ok(bridge) = crate::chat_runtime::BridgeState::inspect(&state) {
                for warning in bridge.reply_link_warnings(&body) {
                    eprintln!("agentctl: warning: {warning}");
                }
                for notice in bridge.reply_link_notices(&body) {
                    eprintln!("agentctl: warning: {notice}");
                }
            }
            // #3060: the proved caller in the registry this command
            // resolved, who may differ from the routed target; a
            // gathering failure is unknown and never refuses the reply.
            let proof = bind_caller_proof(&registry, &herdr_bin);
            match crate::chat_service::reply_checked(
                &state,
                &key,
                reply_id,
                &body,
                value.allow_duplicates,
                &proof.post_context(crate::chat_runtime::AuthorOrigin::CommandReply),
            )
            .map_err(Failure::Chat)?
            {
                crate::chat_service::ReplyCommandOutcome::Stored(result) => {
                    write_json(&result).map_err(Failure::Output)?;
                    if let Some(file) = &removal {
                        remove_chat_file(file);
                    }
                    Ok(0)
                }
                crate::chat_service::ReplyCommandOutcome::TryAgain(reason) => {
                    eprintln!("agentctl: {reason}");
                    Ok(75)
                }
            }
        }
        ChatCommand::Close(value) => {
            let result = crate::chat_service::close(&value.state.dir(&registry), &value.request)
                .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Context(value) => {
            let output = crate::chat_context::read_context(
                &value.state.dir(&registry),
                &value.request,
                value.limit,
                value.cursor.as_deref(),
            )
            .map_err(|error| {
                Failure::Chat(crate::chat_runtime::ChatRuntimeError::Invalid(error).into())
            })?;
            write_text(&format!("{output}\n")).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::History(value) => {
            let output = crate::chat_history::read_reply_history(
                &value.state.dir(&registry),
                &value.request,
            )
            .map_err(|error| {
                Failure::Chat(crate::chat_runtime::ChatRuntimeError::Invalid(error).into())
            })?;
            write_text(&format!("{output}\n")).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Init(value) => {
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            let manager = ManagedAgents::new(&client, &registry)?;
            let result = crate::chat_service::initialize_from(
                &value.state.dir(&registry),
                &value.config,
                &manager,
                value.from.as_deref(),
            )
            .map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Tick(value) => {
            let options = value.options();
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            // A person's messages wait at urgent rank (#556 chat-delivery-latency, #2834).
            let manager = ManagedAgents::new(&client, &registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Urgent);
            let result = crate::chat_service::tick(&value.state.dir(&registry), &manager, options)
                .map_err(Failure::Chat)?;
            let code = if result.has_errors() { 75 } else { 0 };
            write_json(&result).map_err(Failure::Output)?;
            Ok(code)
        }
        ChatCommand::Run(value) => {
            let mut options = value.operate.options();
            options.delivery.deliver_while_working = value.deliver_while_working;
            options.owner_alarm_after = value.owner_alarm_after.0;
            options.stale_prompt_cap = value.stale_prompt_cap.0;
            options.trace_thread = value.trace_thread;

            options.trace_window = Duration::from_secs(value.trace_window);
            let client =
                HerdrClient::with_executable("direct", &herdr_bin).map_err(AgentError::from)?;
            // A person's messages wait at urgent rank (#556 chat-delivery-latency, #2834).
            let manager = ManagedAgents::new(&client, &registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Urgent);
            // SIGTERM sets the termination flag from the start, so every in-process drain and
            // wait reads it, and a shutdown still joining or waiting on something past the grace
            // is abandoned rather than left for systemd's stop timeout (#870
            // agentctl-service-slow-stop).
            let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            crate::agent::install_termination_handler();
            crate::agent::spawn_termination_guard(
                "chat run",
                crate::chat_service::chat_stop_grace(),
                std::sync::Arc::clone(&stopped),
                crate::chat_service::owner_loop_step,
            );
            let result = crate::chat_service::run_with_settings(
                &value.operate.state.dir(&registry),
                &client,
                &manager,
                options,
                crate::chat_service::RunSettings {
                    ignored_text_prefixes: value.ignored_text_prefixes,
                    offer_reply_command: value.offer_reply_command,
                    command_only_replies: value.command_only_replies,
                    trace_channel: value.trace_channel,
                    stale_composer_clear_after: value.stale_composer_clear_after,
                    stall_restart_after: value.stall_restart_after.0,
                    hold_replies_older_than: value.hold_replies_older_than.0,
                    reply_reminders: value.reply_reminder_idle.0.map(|idle| {
                        crate::chat_service::ReplyReminderSettings {
                            idle,
                            claude_bin: value.claude_bin.clone(),
                            notice_tools: value.reply_notice_tools,
                            notice_after: value.reply_notice_after,
                        }
                    }),
                    registry: Some(registry.clone()),
                },
            );
            stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::agent::log_stop_time("chat run");
            let result = result.map_err(Failure::Chat)?;
            write_json(&result).map_err(Failure::Output)?;
            Ok(0)
        }
        ChatCommand::Launch(value) => {
            let code = crate::chat_launch::launch(
                &registry,
                &herdr_bin,
                &crate::chat_launch::LaunchOptions {
                    state: value.state.dir(&registry),
                    config: value.config.clone(),
                    harness: value.harness.clone(),
                    model: value.model.clone(),
                    resume: value.resume.clone(),
                    harness_args: value.harness_arg.clone(),
                    agent_label: value.agent_label.clone(),
                    ready_timeout: value.ready_timeout,
                    reconcile_interval: value.reconcile_interval,
                },
            )
            .map_err(Failure::Chat)?;
            Ok(code)
        }
        ChatCommand::GracefulStopMain(value) => {
            crate::chat_service::graceful_stop_main(value.main_pid, value.main_pidfd_id)
                .map_err(Failure::Chat)?;
            Ok(0)
        }
    }
}

fn capabilities_document(
    registry: PathBuf,
    plugins: crate::plugins::PluginInventory,
    selected_backend: &str,
) -> serde_json::Value {
    let not_live = crate::plugins::MaturityStatus::discovered(false);
    json!({
        "interactive": {
            "backends": ["herdr"],
            "harnesses": ["codex", "claude", "muse", "agy", "pi"]
        },
        "term_backends": {
            "available": ["herdr", "tmux"],
            "selected": selected_backend
        },
        "agentcloud": {
            "drivers": crate::subagents::CLOUD_DRIVERS,
            "requires": ["herdr", "agentcloudctl", "agentterm"],
            "capabilities": CLOUD_CAPABILITIES
        },
        "headless": crate::headless::capabilities(),
        "queue": {
            "lanes": [
                agent_queue::queue::INBOX_V2,
                agent_queue::queue::CANCEL,
                agent_queue::queue::CANCELLED,
            ],
            "drain_bounds": ["deadline", "lock_timeout", "max_items"],
        },
        "build": crate::build_info::document(),
        "services": [{
            "name": "chat-bridge",
            "origin": "built_in",
            "status": crate::plugins::MaturityStatus::discovered(true)
        }],
        "registry": registry,
        "chat_subscriptions": {
            "core": {
                "origin": "built_in",
                "protocol_name": chat_subscription_plugin::PROTOCOL_NAME,
                "protocol_version": chat_subscription_plugin::PROTOCOL_VERSION,
                "max_frame_bytes": chat_subscription_plugin::MAX_FRAME_BYTES,
                "status": crate::plugins::MaturityStatus::discovered(true)
            },
            "reference_backends": [
                {
                    "name": "google-workspace-events",
                    "origin": "reference",
                    "status": not_live,
                    "available": ["design"],
                    "missing": [
                        "rust-provider",
                        "cloud-topic",
                        "pull-subscription",
                        "application-default-credentials",
                        "live-end-to-end-verification"
                    ]
                },
                {
                    "name": "discord-gateway",
                    "origin": "reference",
                    "status": crate::plugins::MaturityStatus::discovered(false),
                    "available": ["request-response-client"],
                    "missing": ["gateway-subscription", "live-end-to-end-verification"]
                }
            ],
            "plugins": plugins
        }
    })
}

/// Named operations an agentcloud-backed agent supports.
const CLOUD_CAPABILITIES: [&str; 9] = [
    "send",
    "status",
    "read",
    "wait",
    "stop",
    "attach",
    "pause",
    "resume",
    "final-output",
];

/// What a headless (`harness-wrapper`) agent supports.
const HEADLESS_CAPABILITIES: [&str; 11] = [
    "send",
    "drain",
    "status",
    "tail",
    "interrupt",
    "approvals",
    "approve",
    "deny",
    "compact",
    "cancel",
    "stop",
];

fn add_capabilities(value: &mut serde_json::Value) {
    if let Some(values) = value.as_array_mut() {
        for value in values {
            add_capabilities(value);
        }
    } else if value.get("name").is_some()
        && (value.get("adapter").is_some() || value.get("launch").is_some_and(Value::is_object))
    {
        // A nested agentctl-session/v2 or v3 row keeps its launch fields under `launch`.
        let launch = if value.get("adapter").is_some() {
            &*value
        } else {
            &value["launch"]
        };
        let interactive = launch["mode"] == "interactive"
            && (launch["backend"] == "herdr" || launch["backend"] == "tmux");
        let adapter = launch["adapter"].as_str().map(str::to_owned);
        let adapter = adapter.as_deref();
        value["capabilities"] = if adapter == Some("agentcloud") {
            json!(CLOUD_CAPABILITIES)
        } else if adapter == Some(crate::headless::ADAPTER) {
            json!(HEADLESS_CAPABILITIES)
        } else if matches!(
            adapter,
            Some(
                "herdr" | "herdr-pane" | "herdr-foreign" | "herdr-relay" | "tmux" | "tmux-foreign"
            )
        ) && interactive
        {
            let mut capabilities = vec![
                "send",
                "status",
                "read",
                "wait",
                "stop",
                "attach",
                "pause",
                "resume",
                "terminal-snapshot",
                "drain",
                "goal",
                "bind-session",
            ];
            if adapter == Some("herdr-relay") {
                // Goals are slash commands, which a relayed pane cannot take.
                capabilities.retain(|capability| *capability != "goal");
            }
            if adapter == Some("herdr") {
                capabilities.push("move");
            }
            if matches!(
                adapter,
                Some("herdr" | "herdr-foreign" | "herdr-pane" | "tmux" | "tmux-foreign")
            ) {
                // A custom pane's anchor only records the launch spec of its
                // pinned process, and its name is the tab label (#3137).
                capabilities.extend(["anchor", "rename"]);
                if matches!(adapter, Some("herdr" | "herdr-pane")) {
                    // Replace reuses a local interactive Herdr pane (#3137,
                    // `fresh_pane`), so an adopted, relayed or tmux record,
                    // which replace refuses by name, doesn't list it.
                    capabilities.push("replace");
                }
            } else if adapter == Some("herdr-relay") {
                capabilities.push("anchor");
            }
            // An adopted agent becomes revivable once a launch spec records what it runs.
            // On tmux there is also no runtime to report a conversation later,
            // so revive additionally needs one already recorded.
            let tmux_conversation =
                launch["backend"] != "tmux" || value["native_session"].is_object();
            if tmux_conversation
                && (matches!(
                    adapter,
                    Some("herdr" | "herdr-pane" | "herdr-relay" | "tmux")
                ) || (matches!(adapter, Some("herdr-foreign" | "tmux-foreign"))
                    && value["launch_spec"].is_object()))
            {
                capabilities.push("revive");
            }
            json!(capabilities)
        } else {
            json!(["status"])
        };
    }
}

/// Add to a `chat status` report who holds the bridged agent's lifecycle lock in `registry` and
/// who is waiting for it, as `delivery_alarm.agent_lock`, and give each stalled request that
/// has not reached the agent's queue the reason it is still waiting, as `waiting_on`. A request
/// waits for that lock behind every other sender to the agent, which the bridge's own records
/// cannot show (#556 chat-delivery-latency).
fn with_agent_lock(result: &mut Value, registry: &Path) {
    let Some(agent) = result["agent_name"].as_str().map(str::to_owned) else {
        return;
    };
    let report = crate::lock_wait::contention(registry, &agent);
    let waiting_on = crate::lock_wait::describe(&agent, &report);
    let Some(alarm) = result
        .get_mut("delivery_alarm")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if let (Some(sentence), Some(stalled)) = (
        waiting_on,
        alarm.get_mut("stalled").and_then(Value::as_array_mut),
    ) {
        for request in stalled
            .iter_mut()
            .filter(|request| matches!(request["phase"].as_str(), Some("pending" | "submitting")))
        {
            request["waiting_on"] = Value::String(sentence.clone());
        }
    }
    alarm.insert("agent_lock".to_owned(), report);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent;
    use clap::CommandFactory;

    #[test]
    fn a_manual_headless_unit_pins_the_recorded_harness_binary() {
        // #3328 review: whatever `claude` stood on PATH used to land
        // in Muse and Pi units too.
        let root = std::env::temp_dir().join(format!(
            "agentctl-unit-binary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["claude", "muse", "pi"] {
            std::fs::write(bin.join(name), "").unwrap();
        }
        let path = bin.display().to_string();
        for harness in ["claude", "muse", "pi"] {
            assert_eq!(
                headless_unit_binary(Some(harness), Some(&path), &root),
                Some(bin.join(harness)),
                "{harness}"
            );
        }
        // No record yet, or a harness with no headless adapter: the
        // installer pins nothing rather than guessing Claude Code.
        assert_eq!(headless_unit_binary(None, Some(&path), &root), None);
        assert_eq!(
            headless_unit_binary(Some("codex"), Some(&path), &root),
            None
        );
        assert_eq!(
            headless_unit_binary(Some("muse"), Some("/nonexistent"), &root),
            None
        );
        // A relative PATH entry names a file only from where this
        // command stands, and the unit doesn't run there, so the
        // candidate comes back absolute — the Herdr lookup a unit makes
        // shares the helper, empty entry and all.
        assert_eq!(
            headless_unit_binary(Some("claude"), Some("bin"), &root),
            Some(bin.join("claude"))
        );
        assert_eq!(
            headless_unit_binary(Some("claude"), Some("./bin/../bin"), &root),
            Some(root.join("bin/../bin/claude"))
        );
        std::fs::write(root.join("herdr"), "").unwrap();
        std::fs::write(bin.join("herdr"), "").unwrap();
        assert_eq!(
            executable_on_path(Path::new("herdr"), std::ffi::OsStr::new("bin"), &root),
            Some(bin.join("herdr"))
        );
        assert_eq!(
            executable_on_path(Path::new("herdr"), std::ffi::OsStr::new(":bin"), &root),
            Some(root.join("herdr"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_parses_with_bounded_defaults() {
        let parsed = Cli::try_parse_from([
            "agentctl", "idle", "--agent", "a", "--agent", "b", "--since", "10.5",
        ])
        .unwrap();
        match parsed.command {
            Some(Commands::Idle(value)) => {
                assert_eq!(value.agent, ["a", "b"]);
                assert_eq!(value.since, Some(10.5));
                assert_eq!(value.until, None);
                assert_eq!(value.limit, 200);
            }
            _ => panic!("expected idle"),
        }
        assert!(Cli::try_parse_from(["agentctl", "idle", "--limit", "0"]).is_err());
        assert!(Cli::try_parse_from(["agentctl", "idle", "--limit", "1001"]).is_err());
        assert!(Cli::try_parse_from([
            "agentctl",
            "start",
            "w",
            "--managed-by",
            "lead",
            "--no-edges",
        ])
        .is_err());
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("idle")
            .unwrap()
            .render_long_help()
            .to_string();
        for needle in [
            "--since",
            "1000",
            "headless-events",
            "explicit nulls",
            "agentctl idle --agent",
        ] {
            assert!(help.contains(needle), "{needle}: {help}");
        }
    }

    #[test]
    fn tabs_gardening_subcommands_parse_with_the_listing_forms() {
        let parsed = Cli::try_parse_from(["agentctl", "tabs", "enable", "--timer"]).unwrap();
        match parsed.command {
            Some(Commands::Tabs(TabsArgs {
                command: Some(TabsCommand::Enable(enable)),
                ..
            })) => {
                assert!(enable.timer);
                assert_eq!(enable.verify_timeout_seconds, 120);
            }
            _ => panic!("expected tabs enable"),
        }
        let parsed =
            Cli::try_parse_from(["agentctl", "tabs", "disable", "--reason", "manual layout"])
                .unwrap();
        match parsed.command {
            Some(Commands::Tabs(TabsArgs {
                command: Some(TabsCommand::Disable(disable)),
                ..
            })) => assert_eq!(disable.reason, "manual layout"),
            _ => panic!("expected tabs disable"),
        }
        assert!(
            Cli::try_parse_from(["agentctl", "tabs", "disable"]).is_err(),
            "--reason is required"
        );
        let parsed = Cli::try_parse_from(["agentctl", "tabs", "check", "--json"]).unwrap();
        match parsed.command {
            Some(Commands::Tabs(TabsArgs {
                command: Some(TabsCommand::Check(check)),
                ..
            })) => assert!(check.json),
            _ => panic!("expected tabs check"),
        }
        // The listing forms keep working without a subcommand, and
        // listing flags conflict with one.
        let parsed = Cli::try_parse_from(["agentctl", "tabs", "--dry-run"]).unwrap();
        match parsed.command {
            Some(Commands::Tabs(TabsArgs {
                command: None,
                dry_run,
                ..
            })) => assert!(dry_run),
            _ => panic!("expected bare tabs listing"),
        }
        assert!(Cli::try_parse_from(["agentctl", "tabs", "--dry-run", "enable"]).is_err());
        assert!(Cli::try_parse_from([
            "agentctl",
            "tabs",
            "enable",
            "--verify-timeout-seconds",
            "3601"
        ])
        .is_err());
    }

    #[test]
    fn daily_turnover_needs_its_source_and_no_other_install_mode() {
        // #3072: the source is never guessed, and its arguments belong
        // to no other install-units mode.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "install-units",
            "--dest",
            "/units",
            "--daily-turnover",
            "--from",
            "/mirror.git",
            "--after",
            "feed.service",
        ])
        .unwrap();
        match parsed.command {
            Some(Commands::InstallUnits(units)) => {
                assert!(units.daily_turnover);
                assert_eq!(units.from, Some(PathBuf::from("/mirror.git")));
                assert_eq!(units.revision, None);
                assert_eq!(units.after, ["feed.service"]);
            }
            _ => panic!("expected install-units"),
        }
        for refused in [
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--daily-turnover",
            ],
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--from",
                "/m.git",
            ],
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--scheduled",
                "--daily-turnover",
                "--from",
                "/m.git",
            ],
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--revision",
                "main",
            ],
        ] {
            assert!(Cli::try_parse_from(refused.clone()).is_err(), "{refused:?}");
        }
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("install-units")
            .unwrap()
            .render_long_help()
            .to_string();
        for needle in [
            "--daily-turnover",
            "05:30 America/New_York",
            "global binary turnover moves",
            "keeping that",
        ] {
            assert!(help.contains(needle), "{needle}: {help}");
        }
    }

    #[test]
    fn team_pin_needs_its_pin_named_and_takes_one_mode() {
        // #3109: no revision, source, or submodule is guessed, and
        // status is the no-flag census.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/team/.agentctl",
            "services",
            "team-pin",
            "--superproject",
            "/team",
            "--submodule",
            "tools/agent-utils",
            "--from",
            "/mirror.git",
        ])
        .unwrap();
        match parsed.command {
            Some(Commands::Services(services)) => match services.command {
                ServicesCommand::TeamPin(pin) => {
                    assert!(!pin.declare && !pin.build && !pin.apply);
                    assert_eq!(pin.submodule, PathBuf::from("tools/agent-utils"));
                }
                _ => panic!("expected services team-pin"),
            },
            _ => panic!("expected services"),
        }
        for refused in [
            vec!["agentctl", "services", "team-pin"],
            vec![
                "agentctl",
                "services",
                "team-pin",
                "--superproject",
                "/team",
                "--submodule",
                "tools/agent-utils",
                "--declare",
                "--apply",
            ],
            vec![
                "agentctl",
                "services",
                "team-pin",
                "--superproject",
                "/team",
                "--submodule",
                "tools/agent-utils",
                "--revision",
                "main",
            ],
        ] {
            assert!(Cli::try_parse_from(refused.clone()).is_err(), "{refused:?}");
        }
        let mut command = Cli::command();
        let services = command.find_subcommand_mut("services").unwrap();
        let help = services
            .find_subcommand_mut("team-pin")
            .unwrap()
            .render_long_help()
            .to_string();
        // The bare global default is not a team; ./.agentctl is.
        assert!(team_pin_named_registry(Path::new(".agentctl")).is_err());
        assert!(team_pin_named_registry(Path::new("./.agentctl")).is_ok());
        assert!(team_pin_named_registry(Path::new("/team/.agentctl")).is_ok());
        for needle in [
            "--allow-uncovered",
            "team-pin.json",
            "agentctl-services-team-pin/v1",
        ] {
            assert!(help.contains(needle), "{needle}: {help}");
        }
    }

    #[test]
    fn exclusion_window_is_opt_in_on_turnover_and_its_daily_install() {
        // #3075: no flag is the run and the entry before it; a named
        // window is validated at parse time, and the install spelling
        // belongs to --daily-turnover alone.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "services",
            "turnover",
            "--exclude-window",
            "07:00-09:00 America/New_York",
        ])
        .unwrap();
        match parsed.command {
            Some(Commands::Services(services)) => match services.command {
                ServicesCommand::Turnover(turnover) => assert_eq!(
                    turnover.exclude_window.unwrap().canonical(),
                    "07:00-09:00 America/New_York"
                ),
                _ => panic!("expected services turnover"),
            },
            _ => panic!("expected services"),
        }
        let parsed = Cli::try_parse_from(["agentctl", "services", "turnover"]).unwrap();
        match parsed.command {
            Some(Commands::Services(services)) => match services.command {
                ServicesCommand::Turnover(turnover) => {
                    assert!(turnover.exclude_window.is_none())
                }
                _ => panic!("expected services turnover"),
            },
            _ => panic!("expected services"),
        }
        let parsed = Cli::try_parse_from([
            "agentctl",
            "install-units",
            "--dest",
            "/units",
            "--daily-turnover",
            "--from",
            "/mirror.git",
            "--exclude-window",
            "07:00-09:00 America/New_York",
        ])
        .unwrap();
        match parsed.command {
            Some(Commands::InstallUnits(units)) => assert_eq!(
                units.exclude_window.unwrap().canonical(),
                "07:00-09:00 America/New_York"
            ),
            _ => panic!("expected install-units"),
        }
        for refused in [
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--exclude-window",
                "07:00-09:00 America/New_York",
            ],
            vec![
                "agentctl",
                "services",
                "turnover",
                "--exclude-window",
                "07:00-07:00 America/New_York",
            ],
            vec![
                "agentctl",
                "services",
                "turnover",
                "--exclude-window",
                "07:00-09:00 New_York",
            ],
            vec![
                "agentctl",
                "install-units",
                "--dest",
                "/units",
                "--daily-turnover",
                "--from",
                "/m.git",
                "--exclude-window",
                "mornings",
            ],
        ] {
            assert!(Cli::try_parse_from(refused.clone()).is_err(), "{refused:?}");
        }
        let mut command = Cli::command();
        let services = command.find_subcommand_mut("services").unwrap();
        let help = services
            .find_subcommand_mut("turnover")
            .unwrap()
            .render_long_help()
            .to_string();
        for needle in ["--exclude-window", "America/New_York", "exclusion_window"] {
            assert!(help.contains(needle), "{needle}: {help}");
        }
    }

    #[test]
    fn unit_dest_ignores_a_relative_xdg_config_home() {
        let home = Some(std::ffi::OsString::from("/home/tester"));
        assert_eq!(
            unit_dest_from(Some(std::ffi::OsString::from("/xdg/config")), home.clone()).ok(),
            Some(PathBuf::from("/xdg/config/systemd/user"))
        );
        assert_eq!(
            unit_dest_from(
                Some(std::ffi::OsString::from("relative/config")),
                home.clone()
            )
            .ok(),
            Some(PathBuf::from("/home/tester/.config/systemd/user"))
        );
        assert_eq!(
            unit_dest_from(None, home).ok(),
            Some(PathBuf::from("/home/tester/.config/systemd/user"))
        );
        assert!(unit_dest_from(None, None).is_err());
    }

    #[test]
    fn chat_retire_needs_a_reason_and_takes_force_and_by() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "retire",
            "R7",
            "--bridge",
            "coord",
            "--reason",
            "asked again",
            "--by",
            "ops",
            "--force",
        ])
        .expect("parse chat retire");
        match parsed.command {
            Some(Commands::Chat(Chat {
                command: ChatCommand::Retire(value),
            })) => {
                assert_eq!(value.key, "R7");
                assert_eq!(value.reason, "asked again");
                assert_eq!(value.by.as_deref(), Some("ops"));
                assert!(value.force);
            }
            _ => panic!("expected chat retire"),
        }
        assert!(
            Cli::try_parse_from(["agentctl", "chat", "retire", "R7", "--bridge", "coord"]).is_err(),
            "--reason is required"
        );
    }

    #[test]
    fn chat_stranded_parses_its_bound_listing_and_output_options() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "stranded",
            "--bridge-state",
            "/tmp/chat-state",
            "--older-than",
            "2h",
            "--all",
            "--json",
        ])
        .expect("parse chat stranded");
        match parsed.command {
            Some(Commands::Chat(Chat {
                command: ChatCommand::Stranded(value),
            })) => {
                assert_eq!(value.older_than, Duration::from_secs(2 * 60 * 60));
                assert!(value.all && value.json);
            }
            _ => panic!("expected chat stranded"),
        }
        let defaults = Cli::try_parse_from(["agentctl", "chat", "stranded", "--bridge", "coord"])
            .expect("parse defaults");
        match defaults.command {
            Some(Commands::Chat(Chat {
                command: ChatCommand::Stranded(value),
            })) => {
                assert_eq!(value.older_than, crate::chat_stranded::STRANDED_AFTER);
                assert!(!value.all && !value.json);
            }
            _ => panic!("expected chat stranded"),
        }
        assert!(Cli::try_parse_from(["agentctl", "chat", "stranded"]).is_err());
    }

    #[test]
    fn token_markers_match_only_their_generation() {
        // #2743: the printed marker is a CAS input for its own generation only.
        let token = "1700000000000000000-4242";
        let marker = crate::subagents::token_marker(token);
        assert!(marker.starts_with("sha256:"));
        assert_eq!(marker.len(), "sha256:".len() + 12);
        assert!(crate::subagents::token_matches(&marker, token));
        assert!(crate::subagents::token_matches(token, token));
        assert!(!crate::subagents::token_matches(
            &marker,
            "1700000000000000001-4242"
        ));
        assert!(crate::subagents::expected_token_valid(&marker));
        assert!(crate::subagents::expected_token_valid(token));
        assert!(!crate::subagents::expected_token_valid("sha256:xyz"));
    }

    #[test]
    fn printed_json_scrubs_token_values_but_not_message_ids() {
        // #2743: default output carries markers; lookalike IDs stay exact.
        let mut parsed = json!({
            "name": "worker",
            "token": "1700000000000000000-4242",
            "previous_token": "1700000000000000001-4242",
            "created_by": {"agent": "boss", "token": "1700000000000000000-4242"},
            "former_tokens": ["1700000000000000001-4242"],
            "archive": "/registry/archive/worker-1700000000000000000-4242",
            "runtime_home": "/registry/archive/worker-1700000000000000000-4242/runtime",
            "headless": {"takeover": {"token": "takeover-nonce-1"}},
            "abandoned_candidate": {"new_token": "0123456789abcdef0123456789abcdef", "old_token": "1700000000000000001-4242"},
            "message_id": "1700000000000000000-4242",
        });
        redact_token_value_tree(&mut parsed);
        assert!(!serde_json::to_string(&parsed)
            .unwrap()
            .contains("1700000000000000001-4242"));
        assert_eq!(
            parsed["token"],
            json!(crate::subagents::token_marker("1700000000000000000-4242"))
        );
        assert_eq!(
            parsed["created_by"]["token"],
            json!(crate::subagents::token_marker("1700000000000000000-4242"))
        );
        assert!(parsed["archive"]
            .as_str()
            .unwrap()
            .contains(&crate::subagents::token_marker("1700000000000000000-4242")));
        assert_eq!(parsed["message_id"], json!("1700000000000000000-4242"));
        assert!(parsed["runtime_home"]
            .as_str()
            .unwrap()
            .contains(&crate::subagents::token_marker("1700000000000000000-4242")));
        // The takeover nonce masks like any token value (#2743 r6):
        // its holder compares from the record, never from printed output.
        assert_eq!(
            parsed["headless"]["takeover"]["token"],
            json!(crate::subagents::token_marker("takeover-nonce-1"))
        );
        assert_eq!(
            parsed["abandoned_candidate"]["new_token"],
            json!(crate::subagents::token_marker(
                "0123456789abcdef0123456789abcdef"
            ))
        );
        assert_eq!(
            parsed["abandoned_candidate"]["old_token"],
            json!(crate::subagents::token_marker("1700000000000000001-4242"))
        );
    }

    #[test]
    fn printed_json_scrubs_every_row_of_a_multi_agent_list() {
        // #2743: every row's former tokens and archive paths are masked, not
        // only the first (the structural scrub walks the whole tree).
        let mut rows = json!([
            {"name": "one", "token": "1700000000000000000-4242",
             "former_tokens": ["1600000000000000000-4242"],
             "archive": "/r/archive/one-1700000000000000000-4242"},
            {"name": "two", "token": "0123456789abcdef0123456789abcdef",
             "former_tokens": ["0123456789abcdef0123456789abcde0"],
             "archive": "/r/archive/two-0123456789abcdef0123456789abcdef"},
        ]);
        redact_token_value_tree(&mut rows);
        let shown = serde_json::to_string(&rows).unwrap();
        for raw in [
            "1700000000000000000-4242",
            "1600000000000000000-4242",
            "0123456789abcdef0123456789abcdef",
            "0123456789abcdef0123456789abcde0",
        ] {
            assert!(!shown.contains(raw), "{raw} leaked: {shown}");
        }
        assert_eq!(
            rows[1]["former_tokens"][0],
            json!(crate::subagents::token_marker(
                "0123456789abcdef0123456789abcde0"
            ))
        );
    }

    #[test]
    fn display_token_shapes_masks_token_shaped_segments() {
        // #2743 shared table (one fixture file, read by both editions):
        // digit-led and letter-led 32-hex, nanos-pid, the .renames/,
        // .revives/ and /archive/ path shapes, and names that stay readable.
        let cases = include_str!("../testdata/token_shape_cases.txt");
        for line in cases.lines().filter(|line| !line.trim().is_empty()) {
            let (raw, shown) = line.split_once('\t').expect("tab-separated case");
            let shown = {
                let mut out = shown.to_owned();
                while let Some(at) = out.find("<marker:") {
                    let end = out[at..].find('>').expect("marker placeholder") + at;
                    let token = &out[at + "<marker:".len()..end];
                    let marker = crate::subagents::token_marker(token);
                    out.replace_range(at..=end, &marker);
                }
                out
            };
            assert_eq!(crate::subagents::display_token_shapes(raw), shown, "{raw}");
        }
    }

    #[test]
    fn printed_json_masks_relative_archive_rows_and_stranded_tokens() {
        // #2743 r6: redact file rows are registry-relative, so a leading
        // archive/ component masks like /archive/ does; stranded
        // recorded/current tokens and revive chains mask too, while a
        // shepherd chain object (no token list) stays exact.
        let token = "0123456789abcdef0123456789abcdef";
        let other = "abcdef0123456789abcdef0123456789";
        let mut parsed = json!({
            "name": "worker",
            "files": [
                {"file": format!("archive/worker-{token}/queue/processed/a.json"), "matches": 1},
                {"file": format!("archive/worker-{}/queue/processed/b.json", "a".repeat(40)), "matches": 1},
            ],
            "recorded_token": token,
            "current_token": other,
            "chain": [token, other, "Not A Token!"],
            "shepherd": {"chain": {"status": "pass"}},
        });
        redact_token_value_tree(&mut parsed);
        let shown = parsed.to_string();
        assert!(!shown.contains(token), "{shown}");
        assert!(!shown.contains(other), "{shown}");
        assert_eq!(
            parsed["files"][0]["file"],
            json!(format!(
                "archive/worker-{}/queue/processed/a.json",
                crate::subagents::token_marker(token)
            ))
        );
        // Archive segments mask fail-closed: a 40-hex segment is a
        // loader-valid token there, whatever its shape.
        assert_eq!(
            parsed["files"][1]["file"],
            json!(format!(
                "archive/worker-{}/queue/processed/b.json",
                crate::subagents::token_marker(&"a".repeat(40))
            ))
        );
        assert_eq!(
            parsed["recorded_token"],
            json!(crate::subagents::token_marker(token))
        );
        assert_eq!(
            parsed["current_token"],
            json!(crate::subagents::token_marker(other))
        );
        assert_eq!(parsed["chain"][2], json!("Not A Token!"));
        assert_eq!(parsed["shepherd"]["chain"]["status"], json!("pass"));
    }

    #[test]
    fn printed_json_classifies_tokens_by_meaning_not_enumeration() {
        // #2743 r6 B1: synonyms and long forms of token keys mask;
        // stored error text masks token-shaped runs; identifier keys
        // and non-token token-named values stay exact.
        let token = "0123456789abcdef0123456789abcdef";
        let mut parsed = json!({
            "record_token": token,
            "generation_token": token,
            "token_value": token,
            "recordToken": token,
            "tokens": [token],
            "token_list": ["abc123xy"],
            "tokensList": [token],
            "headless": {"takeover": {"token": token}},
            "short": {"token": "200-2", "note": "generation 200-2 was replaced; x200-2 is a word"},
            "edge": {"token": "abc123xy", "note": "abc123xy at start, worker-abc123xy mid, ends abc123xy"},
            "dashed": {"name": "my-worker", "archive": format!("/r/archive/my-worker-{token}")},
            "error": format!("generation {token} was replaced; see .revives/abc123xy/new/agent.json"),
            "message_id": token,
            "token_env": "AGENT_TOKEN",
            "token_count": 3,
        });
        redact_token_value_tree(&mut parsed);
        let shown = parsed.to_string();
        let marker = crate::subagents::token_marker(token);
        assert_eq!(parsed["record_token"], json!(marker));
        assert_eq!(parsed["generation_token"], json!(marker));
        assert_eq!(parsed["token_value"], json!(marker));
        assert_eq!(parsed["recordToken"], json!(marker));
        assert_eq!(parsed["tokens"][0], json!(marker));
        assert_eq!(
            parsed["token_list"][0],
            json!(crate::subagents::token_marker("abc123xy"))
        );
        assert_eq!(parsed["tokensList"][0], json!(marker));
        // A short known token masks in prose at boundaries only.
        assert_eq!(
            parsed["short"]["note"],
            json!(format!(
                "generation {} was replaced; x200-2 is a word",
                crate::subagents::token_marker("200-2")
            ))
        );
        // A dashed agent name keeps the token's own marker, once.
        assert_eq!(
            parsed["dashed"]["archive"],
            json!(format!("/r/archive/my-worker-{marker}"))
        );
        assert_eq!(parsed["headless"]["takeover"]["token"], json!(marker));
        assert!(
            parsed["error"].as_str().unwrap().contains(&marker),
            "{shown}"
        );
        assert!(
            parsed["error"]
                .as_str()
                .unwrap()
                .contains(&crate::subagents::token_marker("abc123xy")),
            "{shown}"
        );
        // String edges and dash-adjacent occurrences replace too.
        assert_eq!(
            parsed["edge"]["note"],
            json!(format!(
                "{m} at start, worker-{m} mid, ends {m}",
                m = crate::subagents::token_marker("abc123xy")
            ))
        );
        assert_eq!(parsed["message_id"], json!(token));
        assert_eq!(parsed["token_env"], json!("AGENT_TOKEN"));
        assert_eq!(parsed["token_count"], json!(3));
    }

    #[test]
    fn printed_json_keeps_a_stale_archive_name_readable() {
        // #2743: archive/NAME-stale-<record sha256> holds no token; the
        // shaped split leaves it readable instead of hashing the digest.
        let digest = "a".repeat(64);
        let mut parsed = json!({
            "name": "worker",
            "archive": format!("/r/archive/worker-stale-{digest}"),
            "cwd": "/r/archive/worker-stale-place",
        });
        redact_token_value_tree(&mut parsed);
        assert_eq!(
            parsed["archive"],
            json!(format!("/r/archive/worker-stale-{digest}"))
        );
        // A stale- segment that is not stale-<record sha256> masks
        // fail-closed: it could be a loader-valid token.
        assert_eq!(
            parsed["cwd"],
            json!(format!(
                "/r/archive/worker-{}",
                crate::subagents::token_marker("stale-place")
            ))
        );
    }

    #[test]
    fn a_queue_only_send_to_a_headless_agent_returns_once_journaled() {
        // #2330: --queue-only never waits for the model to start the input.
        assert_eq!(
            headless_send_wait(true, Duration::from_secs(900)),
            Duration::ZERO
        );
        assert_eq!(
            headless_send_wait(false, Duration::from_secs(900)),
            Duration::from_secs(900)
        );
    }

    #[test]
    fn a_headless_send_exits_by_its_outcome() {
        // #3091: pending, quarantined and cancelled used to exit 0.
        use crate::agent::QueueOutcome::*;
        assert_eq!(headless_send_exit(Delivered, false), 0);
        assert_eq!(headless_send_exit(Pending, false), 75);
        assert_eq!(
            headless_send_exit(Pending, true),
            0,
            "queue-only asked for this"
        );
        assert_eq!(headless_send_exit(PossiblySubmitted, true), 76);
        assert_eq!(headless_send_exit(Cancelled, false), 65);
        assert_eq!(headless_send_exit(Unknown, false), 1);
        assert_eq!(worst_send_exit(&[0, 75, 65]), 65);
        assert_eq!(worst_send_exit(&[76, 1]), 1);
        assert_eq!(worst_send_exit(&[]), 0);
        // #3091 review: a cancelled-only headless drain is 65, and a
        // quarantine beside a remainder is 76, not the remainder's 75.
        let drain = |outcome, quarantined: &[&str], cancelled: &[&str], blocked: bool| {
            crate::agent::QueueResult {
                message_id: String::new(),
                delivered: Vec::new(),
                quarantined: quarantined.iter().map(|id| (*id).to_owned()).collect(),
                pending: Vec::new(),
                cancelled: cancelled.iter().map(|id| (*id).to_owned()).collect(),
                unknown: Vec::new(),
                superseded: Vec::new(),
                blocked: blocked.then(|| "still waiting".to_owned()),
                blocked_id: None,
                reclassified: Vec::new(),
                outcome,
            }
        };
        assert_eq!(drain_exit(true, &drain(Cancelled, &[], &["a"], false)), 65);
        assert_eq!(
            drain_exit(true, &drain(PossiblySubmitted, &["a"], &[], true)),
            76
        );
        assert_eq!(drain_exit(false, &drain(Pending, &["a"], &[], true)), 76);
        assert_eq!(drain_exit(false, &drain(Cancelled, &[], &["a"], false)), 65);
        assert_eq!(drain_exit(true, &drain(Delivered, &[], &[], false)), 0);
    }

    #[test]
    fn set_launch_arguments_parse_values_that_start_with_a_hyphen() {
        // #2558 review: the documented forms must parse: --args takes the
        // harness's own flags, --add-arg/--remove-arg take one flag each.
        let cli = Cli::try_parse_from([
            "agentctl",
            "set",
            "zz",
            "--args",
            "--",
            "--strict-mcp-config",
            "--mcp-config",
            "/p",
        ])
        .unwrap();
        let Some(Commands::Set(value)) = cli.command else {
            panic!("not set")
        };
        // The separator is kept by the parser and stripped at dispatch.
        assert_eq!(
            value.args.as_deref(),
            Some(
                [
                    "--".to_owned(),
                    "--strict-mcp-config".to_owned(),
                    "--mcp-config".to_owned(),
                    "/p".to_owned()
                ]
                .as_slice()
            )
        );
        let cli = Cli::try_parse_from(["agentctl", "set", "x", "--add-arg", "--verbose"]).unwrap();
        let Some(Commands::Set(value)) = cli.command else {
            panic!("not set")
        };
        assert_eq!(value.add_arg.as_deref(), Some("--verbose"));
        let cli = Cli::try_parse_from(["agentctl", "set", "x", "--remove-arg", "--model"]).unwrap();
        let Some(Commands::Set(value)) = cli.command else {
            panic!("not set")
        };
        assert_eq!(value.remove_arg.as_deref(), Some("--model"));
    }

    #[test]
    fn allow_coordinator_needs_a_launch_argument_change_and_is_never_swallowed() {
        // #2558 round 13: --allow-coordinator only qualifies --args, --add-arg
        // or --remove-arg; typed before --args it is set's own flag, and typed
        // after it --args would take it, which dispatch refuses.
        let fixture = crate::subagents::tests::Fixture::new();
        let argv = |rest: &[&str]| {
            let mut argv: Vec<OsString> = vec![
                "agentctl".into(),
                "--registry".into(),
                fixture.root.join("registry").into_os_string(),
                "--herdr-bin=/definitely/missing/herdr".into(),
                "set".into(),
                "worker".into(),
            ];
            argv.extend(rest.iter().map(OsString::from));
            argv
        };
        for rest in [
            &["--allow-coordinator", "--clear-args"][..],
            &["--allow-coordinator", "--standing"][..],
        ] {
            let error = run(Cli::try_parse_from(argv(rest)).unwrap(), &|_| None).unwrap_err();
            let Failure::Usage(message) = error else {
                panic!("expected a usage refusal for {rest:?}");
            };
            assert!(
                message.contains("--allow-coordinator applies only"),
                "{rest:?}: {message}"
            );
        }
        let cli = Cli::try_parse_from(argv(&[
            "--allow-coordinator",
            "--args",
            "--",
            "--effort=low",
        ]))
        .unwrap();
        let Some(Commands::Set(value)) = cli.command else {
            panic!("not set")
        };
        assert!(value.allow_coordinator);
        assert_eq!(
            value.args.as_deref(),
            Some(["--".to_owned(), "--effort=low".to_owned()].as_slice())
        );
        let error = run(
            Cli::try_parse_from(argv(&[
                "--args",
                "--",
                "--effort=low",
                "--allow-coordinator",
            ]))
            .unwrap(),
            &|_| None,
        )
        .unwrap_err();
        let Failure::Usage(message) = error else {
            panic!("expected the swallowed-flag refusal");
        };
        assert!(message.contains("swallowed"), "{message}");
    }

    #[test]
    fn the_lean_hook_parses_its_policy_and_stays_hidden() {
        let cli = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/team/.agentctl",
            "lean-hook",
            "--agent",
            "lead",
            "--bash-timeout",
            "20",
            "--lane",
            "lead-hands",
            "--extra-command",
            "/opt/t report",
        ])
        .unwrap();
        let Some(Commands::LeanHook(hook)) = cli.command else {
            panic!("not the lean hook")
        };
        assert_eq!(hook.agent, "lead");
        assert_eq!(hook.bash_timeout, 20);
        assert_eq!(hook.lanes, vec!["lead-hands".to_owned()]);
        assert_eq!(hook.extra_commands, vec!["/opt/t report".to_owned()]);
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("lean-hook"), "{help}");
    }

    #[test]
    fn the_command_guard_hook_parses_and_stays_hidden() {
        let cli = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/team/.agentctl",
            "command-guard-hook",
            "--agent",
            "worker",
            "--protected-root",
            "/data",
            "--allowed-root",
            "/data/mine",
            "--own-folder",
            "/lane",
        ])
        .unwrap();
        let Some(Commands::CommandGuardHook(hook)) = cli.command else {
            panic!("not the command guard hook")
        };
        assert_eq!(hook.agent, "worker");
        assert_eq!(hook.protected_roots, ["/data"]);
        assert_eq!(hook.allowed_roots, ["/data/mine"]);
        assert_eq!(hook.own_folder.as_deref(), Some("/lane"));
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("command-guard-hook"), "{help}");
    }

    #[test]
    fn tail_follow_refuses_agents_that_will_never_write_an_event_log() {
        // `tail -f` on an interactive or foreign agent used to poll a
        // nonexistent log forever (2026-10-29); only a headless record may
        // be followed before its first event exists.
        let directory =
            std::env::temp_dir().join(format!("agentctl-tail-record-{}", std::process::id()));
        let write = |record: &str| {
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("agent.json"), record).unwrap();
        };
        write(r#"{"adapter":"herdr-pane","mode":"interactive"}"#);
        assert!(!tail_record_is_headless(&directory));
        write(r#"{"adapter":"herdr-foreign","mode":"interactive"}"#);
        assert!(!tail_record_is_headless(&directory));
        write(r#"{"adapter":"herdr-foreign"}"#);
        assert!(!tail_record_is_headless(&directory));
        write(r#"{"adapter":"harness-wrapper","mode":"interactive"}"#);
        assert!(!tail_record_is_headless(&directory));
        write(r#"{"adapter":"harness-wrapper","mode":"headless"}"#);
        assert!(tail_record_is_headless(&directory));
        write("not json");
        assert!(!tail_record_is_headless(&directory));
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(!tail_record_is_headless(&directory));
    }

    #[test]
    fn a_send_into_a_harness_queue_says_so_and_names_the_backlog() {
        let screen = crate::turn_state::read_screen(include_str!(
            "../testdata/harness-turns/codex-long-turn-queued.txt"
        ));
        let backlog = crate::turn_state::Backlog {
            sent_during_turn: 6,
            oldest_sent_during_turn_seconds: Some(140_400.0),
            ..crate::turn_state::Backlog::default()
        };
        let turn = crate::turn_state::turn_document(&screen, &backlog).unwrap();
        assert_eq!(
            queued_warning("lane-a", &turn).unwrap(),
            "queued: lane-a has been inside one turn for 46 h 54 m; the prompt waits in Codex's \
             queued follow-up inputs, submitted only when the turn ends; 5 earlier messages are \
             also undelivered. `agentctl send lane-a --urgent TEXT` interrupts the turn and \
             submits them"
        );
        let idle = crate::turn_state::read_screen("• done\n\n» Ask Codex to do anything\n");
        assert!(crate::turn_state::turn_document(&idle, &backlog).is_none());
        let running = crate::turn_state::read_screen(include_str!(
            "../testdata/harness-turns/codex-after-interrupt.txt"
        ));
        let turn = crate::turn_state::turn_document(&running, &backlog).unwrap();
        assert_eq!(
            queued_warning("lane-a", &turn),
            None,
            "nothing queued, no warning"
        );
    }

    #[test]
    fn chat_reply_id_may_start_with_a_hyphen() {
        // Reply IDs are `{base64url nonce}_{ordinal}`; a nonce starting with `-` was refused
        // as an unknown option (#827), in exactly the positional form a prompt prints.
        let cli =
            Cli::try_parse_from(["agentctl", "chat", "reply", "-3abc_1", "--file", "reply.md"])
                .unwrap();
        let Some(Commands::Chat(chat)) = cli.command else {
            panic!("chat");
        };
        let ChatCommand::Reply(reply) = chat.command else {
            panic!("reply");
        };
        assert_eq!(reply.reply_id_word.as_deref(), Some("-3abc_1"));
        for words in [
            vec!["agentctl", "chat", "sent", "-3abc_1"],
            vec!["agentctl", "chat", "thread", "-3abc_1"],
            vec!["agentctl", "chat", "help", "-3abc_1"],
        ] {
            assert!(Cli::try_parse_from(words.clone()).is_ok(), "{words:?}");
        }
    }

    #[test]
    fn send_relationship_addressing_parses() {
        // #1904: --to-manager / --to-children replace the NAME, never combine.
        let cli = Cli::try_parse_from(["agentctl", "send", "--to-manager", "gate green"]).unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        // The single positional is the prompt text, held in `name` by clap;
        // the handler takes it as the text and never as a recipient.
        assert!(send.to_manager && send.name.as_deref() == Some("gate green"));
        let cli = Cli::try_parse_from(["agentctl", "send", "--to-children", "--file", "brief.md"])
            .unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        assert!(send.to_children && send.name.is_none());
        // The two flags conflict with each other at parse time; a named
        // recipient beside a flag (both positionals) parses and is refused
        // by the handler, which alone can tell the shapes apart.
        assert!(
            Cli::try_parse_from(["agentctl", "send", "--to-manager", "--to-children", "now"])
                .is_err()
        );
        let cli =
            Cli::try_parse_from(["agentctl", "send", "lane-a", "now", "--to-manager"]).unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        assert!(send.to_manager && send.prompt.text.as_deref() == Some("now"));
        let error = Cli::try_parse_from(["agentctl", "send", "--help"])
            .err()
            .unwrap();
        let help = error.to_string();
        assert!(help.contains("--to-manager"), "{help}");
        assert!(help.contains("--to-children"), "{help}");
        assert!(help.contains("skip-level"), "{help}");
    }

    #[test]
    fn send_raw_slash_parses_and_conflicts_with_working_delivery() {
        // #2838 agentctl-model-failure-idle: idle-gated only, so the
        // two working-delivery flags conflict at parse time; the queue
        // options still combine.
        let cli = Cli::try_parse_from([
            "agentctl",
            "send",
            "lane-a",
            "/compact",
            "--raw-slash",
            "--queue-only",
            "--ttl",
            "900",
            "--supersede-key",
            "compact",
            "--message-id",
            "compact-1",
        ])
        .unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        assert!(send.raw_slash && send.queue_only);
        assert!(
            Cli::try_parse_from(["agentctl", "send", "lane-a", "/compact", "--raw-slash"]).is_ok()
        );
        for working in ["--urgent", "--deliver-while-working"] {
            assert!(
                Cli::try_parse_from([
                    "agentctl",
                    "send",
                    "lane-a",
                    "/compact",
                    "--raw-slash",
                    working
                ])
                .is_err(),
                "{working}"
            );
        }
        let help = Cli::try_parse_from(["agentctl", "send", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("--raw-slash"), "{help}");
        assert!(help.contains("attributed"), "{help}");
    }

    #[test]
    fn send_urgent_and_progress_parse() {
        let cli = Cli::try_parse_from([
            "agentctl",
            "send",
            "lane-a",
            "now",
            "--urgent",
            "--boundary-wait",
            "5",
        ])
        .unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        assert!(send.urgent);
        assert_eq!(send.boundary_wait, 5.0);
        assert!(
            Cli::try_parse_from(["agentctl", "send", "lane-a", "now", "--boundary-wait", "5"])
                .is_err()
        );
        assert!(Cli::try_parse_from([
            "agentctl", "send", "lane-a", "now", "--urgent", "--ttl", "5"
        ])
        .is_err());
        // #1156: --supersede-key parses beside --ttl and conflicts with --urgent.
        let cli = Cli::try_parse_from([
            "agentctl",
            "send",
            "lane-a",
            "notice",
            "--ttl",
            "900",
            "--supersede-key",
            "tick-hub:harness",
        ])
        .unwrap();
        let Some(Commands::Send(send)) = cli.command else {
            panic!("send");
        };
        assert_eq!(send.supersede_key.as_deref(), Some("tick-hub:harness"));
        assert!(Cli::try_parse_from([
            "agentctl",
            "send",
            "lane-a",
            "now",
            "--urgent",
            "--supersede-key",
            "k"
        ])
        .is_err());
        let cli = Cli::try_parse_from([
            "agentctl",
            "progress",
            "lane-a",
            "--file",
            "status.md",
            "--matching",
            "crashes",
            "--hours",
            "6",
        ])
        .unwrap();
        let Some(Commands::Progress(progress)) = cli.command else {
            panic!("progress");
        };
        assert_eq!(progress.hours, 6.0);
        assert!(Cli::try_parse_from([
            "agentctl",
            "progress",
            "lane-a",
            "--file",
            "a",
            "--command",
            "b"
        ])
        .is_err());
        assert!(
            Cli::try_parse_from(["agentctl", "progress", "lane-a", "--matching", "x"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "agentctl",
            "progress",
            "lane-a",
            "--command",
            "b",
            "--hours",
            "0"
        ])
        .is_err());
        assert!(
            Cli::try_parse_from(["agentctl", "watch-agents", "--turn-minutes", "10081"]).is_err()
        );
        // #1145: watch --duty accepts known duties and refuses unknown ones at parse.
        assert!(Cli::try_parse_from(["agentctl", "watch", "--duty", "unit_repair=off"]).is_ok());
        assert!(Cli::try_parse_from(["agentctl", "watch", "--duty", "bogus=off"]).is_err());
        assert!(Cli::try_parse_from(["agentctl", "watch", "--duty", "unit_repair=maybe"]).is_err());
    }

    #[test]
    fn watch_agents_notice_interval_defaults_to_600_and_keeps_a_pin() {
        let interval = |args: &[&str]| {
            let cli = Cli::try_parse_from(args).unwrap();
            let Some(Commands::WatchAgents(watch)) = cli.command else {
                panic!("watch-agents");
            };
            watch.min_notice_interval
        };
        assert_eq!(interval(&["agentctl", "watch-agents"]), 600);
        assert_eq!(
            interval(&["agentctl", "watch-agents", "--min-notice-interval", "300"]),
            300,
            "an existing unit that pins 300 keeps 300"
        );
        assert_eq!(
            interval(&["agentctl", "watch-agents", "--min-notice-interval", "0"]),
            0
        );
    }

    fn profile_resume_arguments(root: &Path) -> Vec<OsString> {
        vec![
            "agentctl".into(),
            "--registry".into(),
            root.join("registry").into_os_string(),
            "--herdr-bin=/definitely/missing/herdr".into(),
            "start".into(),
            "worker".into(),
            "--cwd".into(),
            root.as_os_str().to_owned(),
            "--profile=reviewer".into(),
            "--resume=saved-conversation".into(),
        ]
    }

    #[test]
    fn chat_status_names_the_lock_holder_and_waiters_for_stalled_requests() {
        let registry = std::env::temp_dir().join(format!(
            "agentctl-cli-agent-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        crate::agent::create_private_directory(&registry, "registry", true, true).unwrap();
        agent_queue::registry::prepare(&registry).unwrap();
        let lock = crate::agent::open_private_lock(
            &crate::lock_wait::lock_path(&registry, "coordinator"),
            "lock",
        )
        .unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let _waiting = crate::lock_wait::register(
            &registry,
            "coordinator",
            agent_queue::fsio::LockRank::Urgent,
        )
        .unwrap();
        let mut status = json!({
            "agent_name": "coordinator",
            "delivery_alarm": {"stalled": [
                {"key": "a", "phase": "submitting"},
                {"key": "b", "phase": "delivery_uncertain"},
            ]},
        });
        // The holder is found in /proc/locks, whose generation on a
        // loaded host is not atomic: an entry can be missed while
        // thousands of locks churn around it. Poll until this
        // process's own lock is listed; the bound only reports a hang.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            with_agent_lock(&mut status, &registry);
            if status["delivery_alarm"]["agent_lock"]["holder"]["pid"] == json!(std::process::id())
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "own lock holder never listed: {}",
                status["delivery_alarm"]["agent_lock"]
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let alarm = &status["delivery_alarm"];
        assert_eq!(
            alarm["agent_lock"]["holder"]["pid"],
            json!(std::process::id())
        );
        assert_eq!(alarm["agent_lock"]["waiters"][0]["priority"], json!(true));
        assert_eq!(alarm["agent_lock"]["waiters"][0]["rank"], json!("urgent"));
        let waiting_on = alarm["stalled"][0]["waiting_on"].as_str().unwrap();
        assert!(waiting_on.starts_with("1 sender waiting for agent coordinator's"));
        assert!(alarm["stalled"][1].get("waiting_on").is_none());
        let _ = fs::remove_dir_all(&registry);
    }
    #[test]
    fn python_only_commands_are_detected_behind_global_options() {
        let cases: &[(&[&str], Option<&str>)] = &[
            (&["agentctl", "mcp"], None),
            (&["agentctl", "--registry", "/tmp/r", "migrate"], None),
            (&["agentctl", "--herdr-bin=/bin/herdr", "reset"], None),
            (&["agentctl", "chat", "launch", "--config", "c.json"], None),
            (&["agentctl", "--state=/tmp/r", "chat", "history"], None),
            (&["agentctl", "chat", "context"], None),
            (&["agentctl", "--", "mcp"], None),
            (&["agentctl", "chat", "--", "launch"], None),
            (&["agentctl", "help", "mcp"], None),
            (&["agentctl", "help", "chat", "launch"], None),
            (&["agentctl", "chat", "help", "launch"], None),
            (&["agentctl", "chat", "status"], None),
            (&["agentctl", "chat", "--help"], None),
            (&["agentctl", "chat", "--help", "launch"], None),
            (&["agentctl", "--help", "mcp"], None),
            (&["agentctl", "--version", "mcp"], None),
            (&["agentctl", "help", "list"], None),
            (&["agentctl", "help", "chat", "status"], None),
            (&["agentctl", "list"], None),
            (&["agentctl", "--registry", "mcp", "list"], None),
            (&["agentctl", "send", "reviewer", "mcp"], None),
        ];
        for (argv, expected) in cases {
            let arguments: Vec<OsString> = argv.iter().map(OsString::from).collect();
            assert_eq!(
                python_only_command(&arguments).as_deref(),
                *expected,
                "{argv:?}"
            );
        }
    }

    #[test]
    fn profile_resume_cli_accepts_the_combination_and_documents_its_local_scope() {
        let fixture = crate::subagents::tests::Fixture::new();
        let parsed = Cli::try_parse_from(profile_resume_arguments(&fixture.root)).unwrap();
        let Some(Commands::Start(start)) = parsed.command else {
            panic!("start command");
        };
        assert_eq!(start.profile.as_deref(), Some("reviewer"));
        assert_eq!(start.resume.as_deref(), Some("saved-conversation"));
        let help = Cli::try_parse_from(["agentctl", "start", "--help"])
            .err()
            .unwrap()
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(help.contains("local interactive Claude, Codex, or Muse"));
        assert!(help.contains("--profile reviewer --resume CONVERSATION_ID"));
        assert!(help.contains("other explicit launch settings conflict"));
    }

    #[test]
    fn profile_resume_cli_retains_every_other_explicit_profile_override_conflict() {
        let fixture = crate::subagents::tests::Fixture::new();
        // #1879: --mode no longer conflicts with --profile; it switches the
        // profile's mode (e.g. an interactive profile started headless).
        for (flag, arguments) in [
            ("--harness", vec!["--harness=codex"]),
            ("--model", vec!["--model=other-model"]),
            ("--reasoning-effort", vec!["--reasoning-effort=high"]),
            ("--harness-arg", vec!["--harness-arg=--other-policy"]),
            ("--env", vec!["--env=REVIEW_MODE=other"]),
            ("--cloud-harness", vec!["--cloud-harness=native"]),
            ("--provision", vec!["--provision"]),
            ("--envspec", vec!["--provision", "--envspec=example"]),
            // #1342: --purpose is recorded metadata, not a launch setting, so
            // it deliberately does not conflict with --profile.
            ("--cloud-workspace", vec!["--cloud-workspace=/work/example"]),
            ("--node-id", vec!["--node-id=example"]),
        ] {
            let mut argv = profile_resume_arguments(&fixture.root);
            argv.extend(arguments.iter().map(OsString::from));
            let error = run(Cli::try_parse_from(argv).unwrap(), &|_| None).unwrap_err();
            let Failure::Usage(message) = error else {
                panic!("expected usage refusal for {flag}");
            };
            assert!(message.contains("--profile conflicts"), "{flag}: {message}");
            assert!(message.contains(flag), "{flag}: {message}");
            assert!(!message.contains("--resume"), "{flag}: {message}");
        }
        assert!(!fixture.root.join("registry").exists());
    }

    #[test]
    fn profile_resume_cli_keeps_headless_and_agentcloud_out_of_native_resume_scope() {
        for (harness, mode) in [("codex", "headless"), ("agentcloud", "interactive")] {
            let fixture = crate::subagents::tests::Fixture::new();
            assert!(std::process::Command::new("/usr/bin/git")
                .args(["init", "-q"])
                .arg(&fixture.root)
                .status()
                .unwrap()
                .success());
            fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
            let directory = fixture.root.join(".agentctl");
            agent::create_private_directory(&directory, "test launch profiles", false, false)
                .unwrap();
            agent::atomic_json(
                &directory.join("profiles.json"),
                &json!({
                    "schema": "agentctl-profiles/v1",
                    // The agentcloud case declares an effort so it reaches the resume
                    // refusal; the headless case declares none, so the effort refusal
                    // (which names the mode) is what stops it.
                    "profiles": {"reviewer": if mode == "interactive" {
                        json!({"harness": harness, "mode": mode, "reasoning_effort": "high"})
                    } else {
                        json!({"harness": harness, "mode": mode})
                    }},
                }),
            )
            .unwrap();
            let error = run(
                Cli::try_parse_from(profile_resume_arguments(&fixture.root)).unwrap(),
                &|_| None,
            )
            .unwrap_err();
            if mode == "headless" {
                let Failure::Usage(message) = error else {
                    panic!("expected headless usage refusal");
                };
                assert!(message.contains("headless"));
            } else {
                let Failure::Agent(error) = error else {
                    panic!("expected agentcloud resume refusal");
                };
                assert_eq!(error.exit_code(), 75);
                assert!(error
                    .to_string()
                    .contains("--resume does not apply to agentcloud"));
            }
            assert!(!fixture.root.join("registry").exists());
        }
    }

    #[test]
    fn stop_advice_parser_uses_recognized_grammar_and_successfully_parsed_globals() {
        let prefix = [
            "agentctl",
            "--registry=/work/record dir/'registry'",
            "--herdr-bin=-literal herdr $argument",
        ];
        let expected = StopContext::new(
            Path::new("/work/record dir/'registry'"),
            Path::new("-literal herdr $argument"),
        )
        .command(&RecoveryAction::Doctor);
        for suffix in [
            &["stop"][..],
            &["stop", "worker", "--unknown-option"][..],
            &["stop", "worker", "--expected-token"][..],
        ] {
            for arguments in [
                [&prefix[..], suffix].concat(),
                [&prefix[..1], &suffix[..1], &prefix[1..], &suffix[1..]].concat(),
                [
                    &[
                        "agentctl",
                        "--registry=/work/earlier",
                        "--herdr-bin=earlier",
                    ][..],
                    &suffix[..1],
                    &prefix[1..],
                    &suffix[1..],
                ]
                .concat(),
            ] {
                let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
                assert_eq!(
                    Cli::try_parse_from(arguments.iter().cloned())
                        .err()
                        .unwrap()
                        .exit_code(),
                    2
                );
                assert_eq!(
                    partial_stop_context(&arguments, &|_| None)
                        .expect("grammar identified stop before the error")
                        .command(&RecoveryAction::Doctor),
                    expected
                );
            }
        }
        // The prefix scan applied and stripped every `-C` it could
        // place before the parser ran, so one still standing here sat
        // behind a word the scan couldn't place. Folding it in by hand
        // would name a `.agentctl` under it whether or not a registry
        // sits there, and the recovery promises an exact command or
        // none at all. The binary test covers the placed shape, where
        // discovery from a nested start names the project's registry.
        let arguments: Vec<OsString> = [
            "agentctl",
            "-C",
            "/work/project",
            "-C",
            "a/..",
            "--herdr-bin",
            "./bin/herdr",
            "stop",
            "worker",
            "--unknown-option",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert!(partial_stop_context(&arguments, &|_| None).is_none());
        // The environment decides before the upward walk, exactly as it
        // does for the command that would have run.
        let arguments: Vec<OsString> = ["agentctl", "stop", "worker", "--unknown-option"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            partial_stop_context(&arguments, &|name| {
                (name == "AGENTCTL_REGISTRY").then(|| "/work/env-reg".to_owned())
            })
            .expect("stop with an environment registry")
            .command(&RecoveryAction::Doctor),
            "agentctl --registry=/work/env-reg --herdr-bin=herdr doctor"
        );
        for arguments in [
            vec!["agentctl", "--registry", "stop"],
            vec!["agentctl", "--herdr-bin=stop", "status"],
            vec!["agentctl", "send", "worker", "stop", "--unknown-option"],
        ] {
            let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
            assert!(partial_stop_context(&arguments, &|_| None).is_none());
        }
    }

    #[test]
    fn stop_advice_bound_flags_accept_leading_hyphen_tokens_as_one_argument() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "stop",
            "worker",
            "--expected-token=-original-generation",
            "--skip-cloud-halt",
        ])
        .unwrap();
        let Some(Commands::Stop(options)) = parsed.command else {
            panic!("stop command");
        };
        assert_eq!(
            options.expected_token.as_deref(),
            Some("-original-generation")
        );
        assert!(options.skip_cloud_halt);
    }

    #[test]
    fn revive_requires_one_scope_and_limits_startup_deadlines() {
        for arguments in [
            vec!["agentctl", "revive"],
            vec!["agentctl", "revive", "worker", "--all"],
            vec![
                "agentctl",
                "revive",
                "--all",
                "--expected-token",
                "generation",
            ],
            vec!["agentctl", "revive", "worker", "--startup-timeout", "0"],
            vec!["agentctl", "revive", "worker", "--startup-timeout", "301"],
            vec!["agentctl", "revive", "worker", "--startup-timeout", "NaN"],
        ] {
            assert_eq!(Cli::try_parse_from(arguments).err().unwrap().exit_code(), 2);
        }
        let parsed = Cli::try_parse_from([
            "agentctl",
            "revive",
            "worker",
            "--expected-token",
            "generation",
            "--dry-run",
        ])
        .unwrap();
        let Some(Commands::Revive(value)) = parsed.command else {
            panic!("revive command");
        };
        assert_eq!(value.name.as_deref(), Some("worker"));
        assert_eq!(value.expected_token.as_deref(), Some("generation"));
        assert!(value.dry_run);
        assert!(!value.all);
        assert_eq!(value.startup_timeout, 30.0);
        assert!(Cli::try_parse_from([
            "agentctl",
            "revive",
            "--all",
            "--dry-run",
            "--startup-timeout",
            "300"
        ])
        .is_ok());
        let help = Cli::try_parse_from(["agentctl", "revive", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "NAME",
            "--all",
            "--dry-run",
            "--expected-token",
            "--startup-timeout",
        ] {
            assert!(help.contains(option));
        }
    }

    #[test]
    fn restore_teams_registries_are_repeatable_and_never_defaulted() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "restore-teams",
            "--registry",
            "/home/owner/one/.agentctl",
            "--registry",
            "/home/owner/two/.agentctl",
            "--cert-wait-seconds",
            "0",
            "--dry-run",
        ])
        .unwrap();
        let Some(Commands::RestoreTeams(value)) = parsed.command else {
            panic!("restore-teams command");
        };
        assert_eq!(
            value.registry,
            [
                PathBuf::from("/home/owner/one/.agentctl"),
                PathBuf::from("/home/owner/two/.agentctl")
            ]
        );
        assert_eq!(value.cert_wait_seconds, 0);
        assert!(value.dry_run);
        assert_eq!(value.config, None);
        // No filter at all: the global --registry default must not leak
        // in as an implicit team selection (that is a usage error in
        // resolve_entries, never host-wide discovery).
        let bare = Cli::try_parse_from(["agentctl", "restore-teams"]).unwrap();
        let Some(Commands::RestoreTeams(value)) = bare.command else {
            panic!("restore-teams command");
        };
        // Clap propagates the global default in as the sole value; the
        // filter helper must drop exactly that, so the run stays a
        // usage error (resolve_entries), never an implicit local restore.
        assert_eq!(value.registry, [PathBuf::from(".agentctl")]);
        assert!(restore_teams_filters(&value.registry)
            .unwrap_or_else(|_| panic!("filters"))
            .is_empty());
        assert_eq!(value.cert_wait_seconds, 600);
        // An explicit global --registry before the subcommand is an
        // explicit selection of exactly that registry.
        let global = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/home/owner/one/.agentctl",
            "restore-teams",
        ])
        .unwrap();
        let Some(Commands::RestoreTeams(value)) = global.command else {
            panic!("restore-teams command");
        };
        assert_eq!(
            restore_teams_filters(&value.registry).unwrap_or_else(|_| panic!("filters")),
            [PathBuf::from("/home/owner/one/.agentctl")]
        );
        let help = Cli::try_parse_from(["agentctl", "restore-teams", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "--config",
            "--registry",
            "--cert-wait-seconds",
            "--startup-timeout",
            "agentctl-restore-teams/v1",
            "limits the run to one registry",
        ] {
            assert!(help.contains(option), "{option} missing from help");
        }
    }

    #[test]
    fn team_verify_flags_parse_with_documented_defaults() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/home/owner/project/.agentctl",
            "team",
            "verify",
            "--check-only",
        ])
        .unwrap();
        let Some(Commands::Team(value)) = parsed.command else {
            panic!("team command");
        };
        let TeamCommand::Verify(check) = value.command else {
            panic!("verify command");
        };
        assert!(check.check_only);
        assert_eq!(check.state_dir, None);
        assert_eq!(check.ack_timeout_seconds, 1800);
        let help = Cli::try_parse_from(["agentctl", "team", "verify", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "--check-only",
            "--state-dir",
            "--ack-timeout-seconds",
            "desired-live",
            "pane-at-prompt",
            "coordinator-ack",
        ] {
            assert!(help.contains(option), "{option} missing from help");
        }
    }

    #[test]
    fn team_manifest_flags_parse_with_documented_defaults() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/home/owner/project/.agentctl",
            "team",
            "manifest",
        ])
        .unwrap();
        let Some(Commands::Team(value)) = parsed.command else {
            panic!("team command");
        };
        let TeamCommand::Manifest(check) = value.command else {
            panic!("manifest command");
        };
        assert_eq!(check.state_dir, None);
        assert_eq!(check.ack_timeout_seconds, 1800);
        assert!(!writes_registry(&Commands::Team(Team {
            command: TeamCommand::Manifest(TeamManifest {
                state_dir: None,
                ack_timeout_seconds: 1800,
            }),
        })));
        let help = Cli::try_parse_from(["agentctl", "team", "manifest", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "--state-dir",
            "--ack-timeout-seconds",
            "agentctl-team-manifest/v1",
            "record_gaps",
        ] {
            assert!(help.contains(option), "{option} missing from help");
        }
    }

    #[test]
    fn team_act_flags_parse_with_documented_defaults() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/home/owner/project/.agentctl",
            "team",
            "act",
            "--incident",
            "0123abcd4567",
            "--request-id",
            "shepherd-1",
            "revive",
            "lane",
        ])
        .unwrap();
        let Some(Commands::Team(value)) = parsed.command else {
            panic!("team command");
        };
        let TeamCommand::Act(act) = value.command else {
            panic!("act command");
        };
        assert_eq!(act.incident, "0123abcd4567");
        assert_eq!(act.request_id, "shepherd-1");
        assert_eq!(act.wait_seconds, 600);
        assert!(!act.dry_run);
        assert!(matches!(act.action, TeamActAction::Revive { .. }));
        assert!(writes_registry(&Commands::Team(Team {
            command: TeamCommand::Act(act),
        })));
        let help = Cli::try_parse_from(["agentctl", "team", "act", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "--incident",
            "--request-id",
            "--dry-run",
            "--wait-seconds",
            "agentctl-team-act/v1",
        ] {
            assert!(help.contains(option), "{option} missing from help");
        }
        let kill_help = Cli::try_parse_from(["agentctl", "team", "act", "kill-pid", "--help"])
            .err()
            .unwrap()
            .to_string();
        for option in [
            "--expect-cmdline",
            "--expect-start",
            "--boot-id",
            "--signal",
        ] {
            assert!(kill_help.contains(option), "{option} missing from help");
        }
    }

    #[test]
    fn team_driver_and_kick_flags_parse_with_documented_defaults() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--registry",
            "/home/owner/project/.agentctl",
            "team",
            "restore-driver",
        ])
        .unwrap();
        let Some(Commands::Team(value)) = parsed.command else {
            panic!("team command");
        };
        let TeamCommand::RestoreDriver(driver) = value.command else {
            panic!("restore-driver command");
        };
        assert_eq!(driver.driver.state_dir, None);
        assert_eq!(driver.driver.handoff_timeout_seconds, 1800);
        assert_eq!(driver.driver.ack_timeout_seconds, 1800);
        let parsed = Cli::try_parse_from([
            "agentctl",
            "team",
            "kick",
            "--all",
            "--config",
            "/home/owner/.config/agentctl/teams.json",
        ])
        .unwrap();
        let Some(Commands::Team(value)) = parsed.command else {
            panic!("team command");
        };
        let TeamCommand::Kick(kick) = value.command else {
            panic!("kick command");
        };
        assert!(kick.all);
        assert!(kick.config.is_some());
        for (argv, options) in [
            (
                vec!["agentctl", "team", "restore-driver", "--help"],
                vec![
                    "--state-dir",
                    "--handoff-timeout-seconds",
                    "--escalation-config",
                    "agentctl-team-driver/v1",
                ],
            ),
            (
                vec!["agentctl", "team", "kick", "--help"],
                vec!["--all", "--config", "agentctl-team-kick/v1"],
            ),
        ] {
            let help = Cli::try_parse_from(argv).err().unwrap().to_string();
            for option in options {
                assert!(help.contains(option), "{option} missing from help: {help}");
            }
        }
    }

    #[test]
    fn revive_capability_requires_an_owned_interactive_adapter() {
        for (adapter, mode, expected) in [
            ("herdr", "interactive", true),
            ("herdr-pane", "interactive", true),
            ("herdr-relay", "interactive", true),
            ("herdr-foreign", "interactive", false),
            ("codex-app-server", "headless", false),
        ] {
            let mut record =
                json!({"name":"worker", "adapter":adapter, "mode":mode, "backend":"herdr"});
            add_capabilities(&mut record);
            assert_eq!(
                record["capabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("revive")),
                expected,
                "{adapter}"
            );
        }
    }

    #[test]
    fn the_lock_report_allowlists_match_the_real_parser() {
        // #2290: `lock_wait` names an agentctl holder only through
        // these lists, so a new top-level option or subcommand must
        // update them here rather than silently change what a report
        // may echo. Until it does, the derivation omits the action.
        let mut command = Cli::command();
        command.build();
        let mut subcommands: Vec<&str> = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .filter(|name| *name != "help")
            .collect();
        subcommands.sort_unstable();
        assert_eq!(subcommands, crate::lock_wait::SUBCOMMANDS);
        let (mut values, mut flags) = (Vec::new(), Vec::new());
        for argument in command.get_arguments() {
            let long = argument
                .get_long()
                .expect("a top-level positional changes the lock report derivation");
            if matches!(long, "help" | "version") {
                continue;
            }
            // `-C` is the one short top-level option, and `lock_wait` knows
            // its three spellings beside the long list below. Another one
            // would change the derivation again, so it fails here first.
            assert_eq!(
                argument.get_short(),
                (long == "chdir").then_some('C'),
                "--{long}: a short top-level option changes the lock report derivation"
            );
            let names = std::iter::once(long)
                .chain(argument.get_all_aliases().unwrap_or_default())
                .map(|name| format!("--{name}"));
            if argument.get_action().takes_values() {
                values.extend(names);
            } else {
                flags.extend(names);
            }
        }
        values.sort_unstable();
        flags.sort_unstable();
        assert_eq!(values, crate::lock_wait::TOP_LEVEL_VALUE_OPTIONS);
        assert_eq!(flags, crate::lock_wait::TOP_LEVEL_FLAG_OPTIONS);
    }

    #[test]
    fn the_grouped_top_level_matches_the_real_parser() {
        // The table holds names and headings only, and this is what keeps
        // the next command from silently landing under no heading: every
        // visible command appears once, no hidden command appears, and no
        // name in the table is missing from the parser.
        let mut command = cli_command();
        command.build();
        let visible: Vec<String> = command
            .get_subcommands()
            .filter(|subcommand| !subcommand.is_hide_set())
            .map(|subcommand| subcommand.get_name().to_owned())
            .collect();
        let grouped: Vec<&str> = crate::cli_help::GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        assert_eq!(
            grouped.len(),
            grouped
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            "a command stands under two headings"
        );
        assert_eq!(
            grouped
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            visible
                .iter()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>()
        );
        let hidden: Vec<String> = command
            .get_subcommands()
            .filter(|subcommand| subcommand.is_hide_set())
            .map(|subcommand| subcommand.get_name().to_owned())
            .collect();
        assert_eq!(hidden.len(), 4, "{hidden:?}");
        for name in &hidden {
            assert!(
                !grouped.contains(&name.as_str()),
                "{name} is a hidden protocol command"
            );
        }

        let help = command.render_long_help().to_string();
        for name in &hidden {
            assert!(
                !help.contains(name.as_str()),
                "root help names {name}:\n{help}"
            );
        }
        // Headings in order, with the commands a reader expects under them.
        let mut at = 0;
        for (heading, _) in crate::cli_help::GROUPS {
            let found = help[at..]
                .find(&format!("\n{heading}:\n"))
                .unwrap_or_else(|| panic!("root help lacks {heading:?} in order:\n{help}"));
            at += found + 1;
        }
        let learn = help.find("\nLearn more:\n").expect("learn more");
        for name in ["quickstart", "userguide", "help"] {
            assert!(
                help[learn..].contains(&format!("\n  {name} ")),
                "{name} isn't under Learn more:\n{help}"
            );
        }
        // Summaries come from the parser, so the listing says what the
        // command's own help opens with, shortened rather than rewritten.
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("start Launch an interactive agent"), "{flat}");
        assert!(flat.contains("list List"), "{flat}");
        // The rendered part wraps at the page width. Clap's own about and
        // examples aren't wrapped here at all, as they weren't before.
        let rendered = &help[help.find("\nOptions:\n").expect("options")..];
        let rendered = &rendered[..rendered.find("\nExamples:").unwrap_or(rendered.len())];
        for line in rendered.lines() {
            assert!(
                line.chars().count() <= 100,
                "a line runs past the page: {line:?}"
            );
        }

        // The top level shows three options and says where the rest live.
        // `--registry` stays in that prose, and the walk up to the nearest
        // `.agentctl` is said out loud, home stop included.
        let top = &help[..help.find("\nWork with an agent:\n").expect("first heading")];
        for needle in [
            "-C, --chdir <DIR>",
            "-h, --help",
            "-V, --version",
            "--registry",
            "each command's own help",
            "walking up",
            "home directory",
        ] {
            let top_flat = top.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                top_flat.contains(needle),
                "the top level lacks {needle:?}:\n{top}"
            );
        }
        for absent in [
            "--herdr-bin",
            "--show-tokens",
            "--userguide",
            "--tmux-socket",
            "--agentcloud-url",
        ] {
            assert!(
                !top.contains(absent),
                "the top level lists {absent}:\n{top}"
            );
        }
    }

    #[test]
    fn grouped_root_help_leaves_every_other_help_to_clap() {
        // A subcommand's help is clap's, byte for byte what the plain parser
        // prints, globals included. Only the top level changed.
        for arguments in [
            vec!["agentctl", "status", "--help"],
            vec!["agentctl", "send", "--help"],
            vec!["agentctl", "chat", "--help"],
            vec!["agentctl", "help", "chat", "run"],
            vec!["agentctl", "list", "--help"],
        ] {
            let words: Vec<OsString> = arguments.iter().map(OsString::from).collect();
            let grouped = parse_cli(&words).err().expect("help").to_string();
            let plain = Cli::try_parse_from(arguments.iter().copied())
                .err()
                .expect("help")
                .to_string();
            assert_eq!(grouped, plain, "{arguments:?}");
        }
        let status = Cli::try_parse_from(["agentctl", "status", "--help"])
            .err()
            .unwrap()
            .to_string();
        for needle in ["--registry", "--show-tokens", "--json", "--message"] {
            assert!(
                status.contains(needle),
                "status help lacks {needle}:\n{status}"
            );
        }
        // `chat help ID` is a real command, and the root template doesn't
        // get in its way.
        let words: Vec<OsString> = ["agentctl", "chat", "help", "007"]
            .iter()
            .map(OsString::from)
            .collect();
        match parse_cli(&words).expect("chat help").command {
            Some(Commands::Chat(Chat {
                command: ChatCommand::Help(value),
            })) => assert_eq!(value.topic.as_deref(), Some("007")),
            _ => panic!("expected chat help"),
        }
        // `-h` and `--help` group the same way; the about is the difference
        // clap itself makes between them.
        for flag in ["-h", "--help", "help"] {
            let words: Vec<OsString> = ["agentctl", flag].iter().map(OsString::from).collect();
            let error = parse_cli(&words).err().expect("help");
            assert_eq!(error.exit_code(), 0, "{flag}");
            let text = error.to_string();
            assert!(text.contains("Work with an agent:"), "{flag}:\n{text}");
            assert!(text.contains("Recovery:"), "{flag}:\n{text}");
        }
    }

    #[test]
    fn chdir_is_top_level_only_and_repeatable() {
        for (arguments, expected) in [
            (vec!["agentctl", "-C", "a", "list"], vec!["a"]),
            (vec!["agentctl", "-Ca", "list"], vec!["a"]),
            (vec!["agentctl", "-C=a", "list"], vec!["a"]),
            (vec!["agentctl", "--chdir", "a", "list"], vec!["a"]),
            (vec!["agentctl", "--chdir=a", "list"], vec!["a"]),
            (
                vec!["agentctl", "-C", "a", "-C", "b", "--chdir=c", "list"],
                vec!["a", "b", "c"],
            ),
        ] {
            let parsed = Cli::try_parse_from(arguments.clone()).expect("parse");
            assert_eq!(
                parsed.chdir,
                expected.iter().map(PathBuf::from).collect::<Vec<_>>(),
                "{arguments:?}"
            );
            // One value per `-C`: the command after it is never a directory.
            assert!(
                matches!(parsed.command, Some(Commands::List(_))),
                "{arguments:?}"
            );
        }
        // Never global. The lean hook depends on this, since it refuses an
        // unknown option before the subcommand and checks only the registry
        // and --show-tokens after one.
        for arguments in [
            vec!["agentctl", "status", "lane", "-C", "/other"],
            vec!["agentctl", "interrupt", "lane", "-C", "/other"],
            vec!["agentctl", "list", "--chdir", "/other"],
            vec!["agentctl", "chat", "-C", "/other", "status"],
            vec!["agentctl", "send", "lane", "-C", "/other", "hi"],
        ] {
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?}"
            );
        }
        assert!(Cli::try_parse_from(["agentctl", "-C"]).is_err());
        let message =
            apply_chdirs(&[PathBuf::from("no-such-directory-here")]).expect_err("a bad -C");
        assert_eq!(
            message,
            "cannot change directory to 'no-such-directory-here': No such file or directory"
        );
    }

    #[test]
    fn chdir_does_not_hide_a_python_only_command() {
        // The real lists are empty, so the scan is driven over lists a test
        // can fill. Every `-C` spelling has to carry its directory past the
        // command, and only at the top level.
        let cases: &[(&[&str], Option<&str>)] = &[
            (&["agentctl", "-C", "dir", "pyonly"], Some("pyonly")),
            (&["agentctl", "-Cdir", "pyonly"], Some("pyonly")),
            (&["agentctl", "-C=dir", "pyonly"], Some("pyonly")),
            (&["agentctl", "--chdir", "dir", "pyonly"], Some("pyonly")),
            (&["agentctl", "--chdir=dir", "pyonly"], Some("pyonly")),
            (
                &["agentctl", "-C", "a", "-C", "b", "pyonly"],
                Some("pyonly"),
            ),
            (&["agentctl", "-C", "pyonly", "list"], None),
            (
                &["agentctl", "-C", "dir", "chat", "chatonly"],
                Some("chat chatonly"),
            ),
            (&["agentctl", "-C", "dir", "help", "pyonly"], Some("pyonly")),
            (
                &["agentctl", "--tmux-socket", "s", "pyonly"],
                Some("pyonly"),
            ),
            (&["agentctl", "--show-tokens", "pyonly"], Some("pyonly")),
            // Clap refuses `-C` after the command, so the scan leaves it.
            (&["agentctl", "chat", "-C", "dir", "chatonly"], None),
            (&["agentctl", "chat", "--chdir", "dir", "chatonly"], None),
            (&["agentctl", "chat", "--chdir=dir", "chatonly"], None),
            (&["agentctl", "help", "-C", "dir", "pyonly"], None),
        ];
        for (argv, expected) in cases {
            let arguments: Vec<OsString> = argv.iter().map(OsString::from).collect();
            assert_eq!(
                python_only_command_in(&arguments, &["pyonly"], &["chatonly"]).as_deref(),
                *expected,
                "{argv:?}"
            );
        }
    }

    #[test]
    fn the_chdir_prefix_runs_before_the_parser() {
        let scan = |arguments: &[&str]| {
            let words: Vec<OsString> = arguments.iter().map(OsString::from).collect();
            let (cleaned, directories) = chdir_prefix(&words);
            (
                cleaned
                    .iter()
                    .map(|word| word.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
                directories,
            )
        };
        let paths = |values: &[&str]| values.iter().map(PathBuf::from).collect::<Vec<_>>();
        // Help, version and the guide don't stop the scan, and a bad word
        // or a missing value after the chain doesn't keep the chain from
        // running first. The binary test shows the sentences.
        for arguments in [
            vec!["-C", "missing", "--help"],
            vec!["--help", "-C", "missing"],
            vec!["-C", "missing", "--version"],
            vec!["--userguide", "-C", "missing"],
            vec!["-C", "missing", "list", "--help"],
            vec!["-C", "missing", "--bogus"],
            vec!["-C", "missing", "--registry"],
        ] {
            assert_eq!(scan(&arguments).1, paths(&["missing"]), "{arguments:?}");
        }
        // Every spelling, cumulative and stripped, with the other globals
        // kept exactly as they stood.
        assert_eq!(
            scan(&[
                "--show-tokens",
                "-C",
                "a",
                "-Cb",
                "-C=c",
                "--chdir",
                "d",
                "--chdir=e",
                "--registry",
                "./reg",
                "--tmux-socket=s",
                "list",
                "-C",
                "later"
            ]),
            (
                [
                    "--show-tokens",
                    "--registry",
                    "./reg",
                    "--tmux-socket=s",
                    "list",
                    "-C",
                    "later"
                ]
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>(),
                paths(&["a", "b", "c", "d", "e"])
            )
        );
        // A value is never a directory, a negative number is one, and the
        // scan stops where clap has to judge for itself.
        assert_eq!(scan(&["--registry", "-C", "list"]).1, paths(&[]));
        assert_eq!(scan(&["-C", "-1", "list"]).1, paths(&["-1"]));
        assert_eq!(scan(&["-C", "chat", "list"]).1, paths(&["chat"]));
        for arguments in [
            vec!["--bogus", "-C", "a", "list"],
            vec!["-hC", "a"],
            vec!["--registry", "--bogus", "-C", "a"],
            vec!["--", "-C", "a"],
            vec!["list", "-C", "a"],
            vec!["-C"],
            vec!["-C", "--help"],
            vec!["--registry"],
        ] {
            assert_eq!(scan(&arguments).1, paths(&[]), "{arguments:?}");
        }
    }

    #[test]
    fn json_is_a_per_command_contract_on_the_core_reads() {
        for (arguments, name) in [
            (vec!["agentctl", "capabilities", "--json"], "capabilities"),
            (vec!["agentctl", "profiles", "--json"], "profiles"),
            (vec!["agentctl", "list", "--json"], "list"),
            (vec!["agentctl", "status", "lane", "--json"], "status"),
            (
                vec!["agentctl", "status", "lane", "--message", "m1", "--json"],
                "status",
            ),
            (vec!["agentctl", "doctor", "--json"], "doctor"),
            (
                vec!["agentctl", "doctor", "--archived-native-sessions", "--json"],
                "doctor",
            ),
            (vec!["agentctl", "read", "lane", "--json"], "read"),
            (
                vec!["agentctl", "receipt", "lane", "m1", "--json"],
                "receipt",
            ),
            (vec!["agentctl", "tree", "--json"], "tree"),
            (vec!["agentctl", "history", "lane", "--json"], "history"),
            (vec!["agentctl", "requests", "--json"], "requests"),
        ] {
            let command = Cli::try_parse_from(arguments.clone())
                .expect("parse")
                .command
                .expect("command");
            assert_eq!(json_read_command(&command), Some(name), "{arguments:?}");
        }
        // Without the flag there's no JSON error document either, and a
        // command outside the set never gets one: `tail --json` is a
        // verbatim event stream, not a document.
        for arguments in [
            vec!["agentctl", "list"],
            vec!["agentctl", "status", "lane"],
            vec!["agentctl", "tail", "lane", "--json"],
            vec!["agentctl", "chat", "status", "--bridge", "b"],
        ] {
            let command = Cli::try_parse_from(arguments.clone())
                .expect("parse")
                .command
                .expect("command");
            assert_eq!(json_read_command(&command), None, "{arguments:?}");
        }
        // A global `--json` would collide with the fields that own the name.
        assert!(Cli::try_parse_from(["agentctl", "--json", "list"]).is_err());

        let document = json!({"name": "lane", "clean": true, "schema": "record/v3"});
        assert_eq!(with_schema(document.clone(), "x/v1", false), document);
        assert_eq!(
            with_schema(document, "x/v1", true),
            json!({"name": "lane", "clean": true, "schema": "x/v1"})
        );
        // A `..` stays: through a link the kernel follows the link
        // first, so popping it would name a directory the manager never
        // opened. The binary test puts a real link in the path.
        assert_eq!(
            absolute_lexical(Path::new("/a/b/./c/../.agentctl")),
            PathBuf::from("/a/b/c/../.agentctl")
        );
        assert_eq!(absolute_lexical(Path::new("/")), PathBuf::from("/"));
        assert_eq!(
            json_failure(&Failure::Usage("nope".to_owned())),
            Some(("nope".to_owned(), 2))
        );
        assert_eq!(
            json_failure(&Failure::Output(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "x"
            ))),
            None
        );
        // The error document goes through the same writer as every other
        // document, so a token quoted in a message is masked there too.
        let rendered = render_json(
            &json!({
                "schema": "agentctl-error/v1",
                "command": "status",
                "error": "cannot read archive/lane-17938060650000000000000000000002/agent.json",
                "exit_code": 75,
            }),
            false,
        )
        .expect("render");
        assert!(
            !rendered.contains("17938060650000000000000000000002"),
            "{rendered}"
        );
        // A read document has no token key to learn from, so its plain
        // terminal text is shape-scanned. No archive path here, because
        // one of those needles scans the whole string anyway, and a
        // commit isn't a token.
        let token = "17938060650000000000000000000002";
        let message_id = "17938060650000000000-123";
        let rendered = render_json(
            &json!({
                "schema": "agentctl-read/v1",
                "name": "lane",
                "output": "tail",
                "text": format!(
                    "token is {token} ok\n--expected-token={token}\nmessage {message_id}\ncommit {}\n",
                    "a".repeat(40)
                ),
            }),
            false,
        )
        .expect("render");
        assert!(!rendered.contains(token), "{rendered}");
        // The scan's cost, which the help and the guide now say out
        // loud: a message id in pane text has a token's shape and the
        // read document carries no id of its own to protect it, so it
        // masks too.
        assert!(!rendered.contains(message_id), "{rendered}");
        assert!(
            rendered.contains(&crate::subagents::token_marker(token)),
            "{rendered}"
        );
        assert!(rendered.contains(&"a".repeat(40)), "{rendered}");
        // Only that document's text: an MCP result carries a whole
        // rendered document under `text`, and a message id inside it
        // isn't a token, whatever its shape.
        let mut mcp = json!({"content": [{"type": "text",
            "text": "{\"message_id\": \"17938060650000000000-123\"}"}]});
        let before = mcp.clone();
        redact_token_value_tree(&mut mcp);
        assert_eq!(mcp, before);
    }

    #[test]
    fn subcommands_have_local_help_and_registry_is_global() {
        Cli::command().debug_assert();
        for arguments in [
            ["agentctl", "--registry", "custom", "status", "worker"],
            ["agentctl", "status", "worker", "--state", "custom"],
        ] {
            assert_eq!(
                Cli::try_parse_from(arguments).unwrap().registry,
                PathBuf::from("custom")
            );
        }
        let error = Cli::try_parse_from(["agentctl", "send", "--help"])
            .err()
            .unwrap();
        let help = error.to_string();
        assert!(help.contains("--message-id"));
        assert!(help.contains("Seconds to wait"));
        assert!(!help.contains("--startup-timeout"));
        let error = Cli::try_parse_from(["agentctl", "adopt", "--help"])
            .err()
            .unwrap();
        let help = error.to_string();
        for required in ["--pane", "--workspace", "--cwd", "--harness", "--session"] {
            assert!(help.contains(required));
        }
        assert!(help.contains("without taking ownership"));
        assert!(help.contains("Muse requires a pinned foreground process"));
        // #1593 existing-tab-adoption: adopt help alone must show the
        // read-only discovery, ID against label, tab against pane, the new
        // local NAME, and one registry throughout (clap wraps, so the
        // whitespace is flattened first).
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for required in [
            "herdr pane list",
            "herdr pane get w1:p2",
            "herdr workspace get w1",
            "read-only discovery",
            "never the tab_id",
            "not the workspace ID (w1)",
            "New local registry name",
            "adoption renames nothing in the backend",
            "same --registry for adopt and every later command",
            "tmux list-panes -a",
        ] {
            assert!(flat.contains(required), "{required}: {flat}");
        }
        assert!(!flat.contains("Registered agent name"), "{flat}");
        let error = Cli::try_parse_from(["agentctl", "stop", "--help"])
            .err()
            .unwrap();
        let help = error.to_string();
        for required in [
            "--recover-legacy-adoption",
            "--retire-dead-adoption",
            "--expected-token",
            "--expected-record-sha256",
        ] {
            assert!(help.contains(required));
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "status",
            "--bridge-state",
            "/tmp/chat-state",
            "--registry",
            "/tmp/registry",
        ])
        .is_ok());
        assert!(Cli::try_parse_from(["agentctl", "chat", "quickstart"]).is_ok());
        let error = Cli::try_parse_from(["agentctl", "chat", "run", "--help"])
            .err()
            .expect("chat run help");
        let help = error.to_string();
        for required in [
            "--bridge-state",
            "--ready-timeout",
            "--working-timeout",
            "--reconcile-interval",
        ] {
            assert!(help.contains(required));
        }
        let error = Cli::try_parse_from(["agentctl", "chat", "publish", "--help"])
            .err()
            .expect("chat publish help");
        let help = error.to_string();
        for required in [
            "--bridge-state",
            "--channel-id",
            "--thread-id",
            "--request-id",
            "--file",
            "receipt.message_id",
            "Authorship (#3060",
            "cryptographic",
            "unknown",
        ] {
            assert!(help.contains(required), "{required}: {help}");
        }
        let retry = Cli::try_parse_from([
            "agentctl",
            "chat",
            "retry-checkpoint-gap",
            "--bridge-state",
            "/tmp/chat-state",
            "--expected-gap-sha256",
            &"a".repeat(64),
            "--expected-checkpoint-sha256",
            &"b".repeat(64),
            "--expected-configuration-sha256",
            &"c".repeat(64),
            "--keep-cursor",
            "cursor-safe",
            "--evidence-file",
            "/tmp/evidence.json",
            "--evidence-sha256",
            &"d".repeat(64),
        ])
        .expect("parse explicit checkpoint retry");
        assert!(matches!(
            retry.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::RetryCheckpointGap(_),
            }))
        ));
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "retry-checkpoint-gap",
            "--bridge-state",
            "/tmp/chat-state",
        ])
        .is_err());
        let exact_retry = Cli::try_parse_from([
            "agentctl",
            "chat",
            "retry-boundary-gap",
            "--bridge-state",
            "/tmp/chat-state",
            "--expected-gap-sha256",
            &"a".repeat(64),
            "--expected-checkpoint-sha256",
            &"b".repeat(64),
            "--expected-configuration-sha256",
            &"c".repeat(64),
            "--keep-cursor",
            "cursor-safe",
            "--evidence-file",
            "/tmp/evidence.json",
            "--evidence-sha256",
            &"d".repeat(64),
        ])
        .expect("parse explicit exact-boundary retry");
        assert!(matches!(
            exact_retry.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::RetryBoundaryGap(_),
            }))
        ));
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "retry-boundary-gap",
            "--bridge-state",
            "/tmp/chat-state",
        ])
        .is_err());
        let help = Cli::try_parse_from(["agentctl", "chat", "retry-boundary-gap", "--help"])
            .err()
            .expect("exact-boundary help")
            .to_string();
        for option in [
            "--bridge-state",
            "--expected-gap-sha256",
            "--expected-checkpoint-sha256",
            "--expected-configuration-sha256",
            "--keep-cursor",
            "--evidence-file",
            "--evidence-sha256",
        ] {
            assert!(help.contains(option), "{option}");
        }
        assert!(help.contains("newer exact provider commit"));
        let accept = Cli::try_parse_from([
            "agentctl",
            "chat",
            "accept-checkpoint-boundary",
            "--bridge-state",
            "/tmp/chat-state",
            "--keep-cursor",
            "cursor-safe",
            "--expected-checkpoint-sha256",
            &"b".repeat(64),
            "--expected-configuration-sha256",
            &"c".repeat(64),
        ])
        .expect("parse checkpoint boundary acceptance");
        assert!(matches!(
            accept.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::AcceptCheckpointBoundary(_),
            }))
        ));
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "accept-checkpoint-boundary",
            "--bridge-state",
            "/tmp/chat-state",
            "--keep-cursor",
            "cursor-safe",
        ])
        .is_err());
        let help =
            Cli::try_parse_from(["agentctl", "chat", "accept-checkpoint-boundary", "--help"])
                .err()
                .expect("acceptance help")
                .to_string();
        for option in [
            "--bridge-state",
            "--keep-cursor",
            "--expected-checkpoint-sha256",
            "--expected-configuration-sha256",
        ] {
            assert!(help.contains(option), "{option}");
        }
        assert!(help.contains("every saved boundary message is a stored request"));
        let inspect = Cli::try_parse_from([
            "agentctl",
            "chat",
            "inspect",
            "--bridge-state",
            "/tmp/chat-state",
            "--request",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ])
        .expect("parse read-only request inspection");
        assert!(matches!(
            inspect.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::Inspect(ChatInspect { .. })
            }))
        ));
        let thread_last = |arguments: &[&str]| {
            let mut argv = vec![
                "agentctl",
                "chat",
                "thread",
                "--bridge-state",
                "/tmp/chat-state",
            ];
            argv.extend_from_slice(arguments);
            match Cli::try_parse_from(argv).map(|parsed| parsed.command) {
                Ok(Some(Commands::Chat(Chat {
                    command: ChatCommand::Thread(thread),
                }))) => Ok((thread.thread, thread.last)),
                Ok(_) => panic!("chat thread parsed as another command"),
                Err(error) => Err(error.to_string()),
            }
        };
        assert_eq!(
            thread_last(&["--thread", "spaces/example/threads/one"]),
            Ok((Some("spaces/example/threads/one".to_owned()), 10))
        );
        assert_eq!(
            thread_last(&["--thread", "-leading-hyphen", "--last", "100"]),
            Ok((Some("-leading-hyphen".to_owned()), 100))
        );
        // The short form a prompt prints names the request by its reply ID.
        assert_eq!(thread_last(&["007"]), Ok((None, 10)));
        assert!(thread_last(&["--thread", "t", "--last", "0"]).is_err());
        assert!(thread_last(&["--thread", "t", "--last", "101"]).is_err());
        assert!(thread_last(&["--last", "5"]).is_err());
        let error = Cli::try_parse_from(["agentctl", "chat", "thread", "--help"])
            .err()
            .expect("chat thread help");
        let help = error.to_string();
        for required in [
            "--bridge-state",
            "--thread",
            "--last",
            "(1-100)",
            "[default: 10]",
            "Examples:",
            "REPLY_ID",
        ] {
            assert!(help.contains(required), "{required} missing from:\n{help}");
        }
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "graceful-stop-main",
            "--main-pid",
            "123",
            "--main-pidfd-id",
            "456",
        ])
        .expect("parse internal systemd stop helper");
        assert!(matches!(
            parsed.command,
            Some(Commands::Chat(Chat {
                command: ChatCommand::GracefulStopMain(ChatGracefulStopMain {
                    main_pid: 123,
                    main_pidfd_id: 456,
                })
            }))
        ));
    }

    #[test]
    fn only_the_chat_service_and_its_stop_helper_timestamp_their_final_error() {
        let writes_service_log = |arguments: &[&str]| {
            Cli::try_parse_from(std::iter::once("agentctl").chain(arguments.iter().copied()))
                .expect("parse")
                .writes_service_log()
        };
        assert!(writes_service_log(&[
            "chat",
            "run",
            "--bridge-state",
            "/tmp/s"
        ]));
        assert!(writes_service_log(&[
            "chat",
            "graceful-stop-main",
            "--main-pid",
            "123",
            "--main-pidfd-id",
            "456",
        ]));
        assert!(!writes_service_log(&[
            "chat",
            "tick",
            "--bridge-state",
            "/tmp/s"
        ]));
        assert!(!writes_service_log(&[
            "chat",
            "status",
            "--bridge-state",
            "/tmp/s"
        ]));
        assert!(!writes_service_log(&["list"]));
        assert!(!writes_service_log(&[]));
    }

    #[test]
    fn chat_run_bounds_every_delivery_and_runs_a_stall_watchdog_by_default() {
        // #783: a delivery took the registry's 10-minute send deadline and stopped the loop.
        let parse = |extra: &[&str]| {
            let mut words = vec![
                "agentctl",
                "chat",
                "run",
                "--bridge-state",
                "/tmp/chat-state",
            ];
            words.extend_from_slice(extra);
            let Some(Commands::Chat(Chat {
                command: ChatCommand::Run(run),
            })) = Cli::try_parse_from(words).unwrap().command
            else {
                panic!("expected chat run");
            };
            run
        };
        let run = parse(&[]);
        let delivery = run.operate.options().delivery;
        assert_eq!(
            delivery.lock_timeout,
            Some(crate::chat_service::BRIDGE_LOCK_TIMEOUT)
        );
        assert_eq!(
            delivery.deadline,
            Some(crate::chat_service::BRIDGE_DELIVERY_DEADLINE)
        );
        assert_eq!(
            run.stall_restart_after.0,
            Some(crate::chat_service::DEFAULT_STALL_RESTART_AFTER)
        );
        let run = parse(&["--ready-timeout", "20", "--stall-restart-after", "0"]);
        assert_eq!(
            run.operate.options().delivery.deadline,
            Some(Duration::from_secs(20) + crate::chat_service::BRIDGE_DELIVERY_DEADLINE)
        );
        assert_eq!(run.stall_restart_after.0, None);
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "run",
            "--bridge-state",
            "/tmp/chat-state",
            "--stall-restart-after",
            "10s",
        ])
        .is_err());
    }

    #[test]
    fn chat_run_parses_repeated_runtime_only_ignored_text_prefixes() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "run",
            "--bridge-state",
            "/tmp/chat-state",
            "--ignore-text-prefix",
            "[assistant",
            "--ignore-text-prefix",
            "[notice]",
        ])
        .unwrap();
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Run(run),
        })) = parsed.command
        else {
            panic!("expected chat run");
        };
        assert_eq!(run.ignored_text_prefixes, ["[assistant", "[notice]"]);
        for prefix in ["", "  ", "invalid\n"] {
            assert!(Cli::try_parse_from([
                "agentctl",
                "chat",
                "run",
                "--bridge-state",
                "/tmp/chat-state",
                "--ignore-text-prefix",
                prefix,
            ])
            .is_err());
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "tick",
            "--bridge-state",
            "/tmp/chat-state",
            "--ignore-text-prefix",
            "[assistant",
        ])
        .is_err());
    }

    #[test]
    fn chat_reply_takes_a_reply_id_that_starts_with_a_hyphen_and_needs_every_argument() {
        let key = "0123456789abcdef".repeat(4);
        let arguments = [
            "--bridge-state",
            "/tmp/chat-state",
            "--request",
            key.as_str(),
            "--reply-id",
            "-AbC_1",
            "--file",
            "reply.md",
        ];
        let parsed =
            Cli::try_parse_from(["agentctl", "chat", "reply"].into_iter().chain(arguments))
                .unwrap();
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Reply(reply),
        })) = parsed.command
        else {
            panic!("expected chat reply");
        };
        assert_eq!(
            reply.target.bridge_state.as_deref(),
            Some(std::path::Path::new("/tmp/chat-state"))
        );
        assert_eq!(reply.request.as_deref(), Some(key.as_str()));
        assert_eq!(reply.reply_id.as_deref(), Some("-AbC_1"));
        assert_eq!(reply.file, std::path::Path::new("reply.md"));
        // The reply ID and the file are required; the state and request are found by lookup
        // when left out (#707 chat-prompt-anatomy).
        for (missing, required) in [(0, false), (1, false), (2, true), (3, true)] {
            let rest = arguments
                .chunks(2)
                .enumerate()
                .filter(|(index, _)| *index != missing)
                .flat_map(|(_, pair)| pair.iter().copied());
            assert_eq!(
                Cli::try_parse_from(["agentctl", "chat", "reply"].into_iter().chain(rest)).is_err(),
                required,
                "without {}",
                arguments[2 * missing]
            );
        }
        // The short form a prompt prints, and a hyphen-led ID after `--` or in --reply-id.
        for argv in [
            &["agentctl", "chat", "reply", "007", "--file", "reply.md"][..],
            &[
                "agentctl", "chat", "reply", "--file", "reply.md", "--", "-AbC_1",
            ][..],
            &[
                "agentctl",
                "chat",
                "reply",
                "--reply-id",
                "-AbC_1",
                "--file",
                "reply.md",
            ][..],
        ] {
            let Some(Commands::Chat(Chat {
                command: ChatCommand::Reply(reply),
            })) = Cli::try_parse_from(argv).unwrap().command
            else {
                panic!("expected chat reply");
            };
            assert!(reply.target.bridge_state.is_none() && reply.request.is_none());
            assert!(
                reply.reply_id_word.is_some() || reply.reply_id.is_some(),
                "{argv:?}"
            );
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "reply",
            "007",
            "--reply-id",
            "007",
            "--file",
            "f"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "reply",
            "007",
            "--bridge-state",
            "d",
            "--bridge",
            "b",
            "--file",
            "f"
        ])
        .is_err());
        // Only `chat run` takes the flag that offers the command, and it is off by default.
        for (flag, offered) in [(None, false), (Some("--offer-reply-command"), true)] {
            let parsed = Cli::try_parse_from(
                [
                    "agentctl",
                    "chat",
                    "run",
                    "--bridge-state",
                    "/tmp/chat-state",
                ]
                .into_iter()
                .chain(flag),
            )
            .unwrap();
            let Some(Commands::Chat(Chat {
                command: ChatCommand::Run(run),
            })) = parsed.command
            else {
                panic!("expected chat run");
            };
            assert_eq!(run.offer_reply_command, offered);
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "tick",
            "--bridge-state",
            "/tmp/chat-state",
            "--offer-reply-command",
        ])
        .is_err());
    }

    #[test]
    fn chat_run_parses_the_opt_in_delivery_flags_and_both_default_off() {
        let run = |extra: &[&str]| {
            let parsed = Cli::try_parse_from(
                [
                    "agentctl",
                    "chat",
                    "run",
                    "--bridge-state",
                    "/tmp/chat-state",
                ]
                .iter()
                .chain(extra),
            )?;
            let Some(Commands::Chat(Chat {
                command: ChatCommand::Run(run),
            })) = parsed.command
            else {
                panic!("expected chat run");
            };
            Ok::<_, clap::Error>(run)
        };
        let defaults = run(&[]).unwrap();
        assert!(!defaults.deliver_while_working);
        assert_eq!(defaults.stale_composer_clear_after, None);
        let set = run(&[
            "--deliver-while-working",
            "--stale-composer-clear-after",
            "30m",
        ])
        .unwrap();
        assert!(set.deliver_while_working);
        assert_eq!(
            set.stale_composer_clear_after,
            Some(Duration::from_secs(1_800))
        );
        for bad in ["10s", "30", "1d", "soon"] {
            assert!(
                run(&["--stale-composer-clear-after", bad]).is_err(),
                "{bad}"
            );
        }
        // #720 agentctl-muse-stale-draft: the owner alarm is on by default.
        assert_eq!(
            defaults.owner_alarm_after,
            OwnerAlarmAfter(Some(Duration::from_secs(300)))
        );
        assert_eq!(
            run(&["--owner-alarm-after", "15m"])
                .unwrap()
                .owner_alarm_after,
            OwnerAlarmAfter(Some(Duration::from_secs(900)))
        );
        assert_eq!(
            run(&["--owner-alarm-after", "off"])
                .unwrap()
                .owner_alarm_after,
            OwnerAlarmAfter(None)
        );
        assert!(run(&["--owner-alarm-after", "10s"]).is_err());
        // #1372: the stale-prompt cap defaults to 10m and can be turned off.
        assert_eq!(
            defaults.stale_prompt_cap,
            StalePromptCap(Some(Duration::from_secs(600)))
        );
        assert_eq!(
            run(&["--stale-prompt-cap", "off"])
                .unwrap()
                .stale_prompt_cap,
            StalePromptCap(None)
        );
        assert!(run(&["--stale-prompt-cap", "10s"]).is_err());
        // chat-fallback-dedup: only `chat run` takes --command-only-replies, off by
        // default, and its help names the flag, its example and the config key.
        assert!(!defaults.command_only_replies);
        assert!(
            run(&["--command-only-replies"])
                .unwrap()
                .command_only_replies
        );
        let help = Cli::command()
            .find_subcommand_mut("chat")
            .expect("chat")
            .find_subcommand_mut("run")
            .expect("chat run")
            .render_long_help()
            .to_string();
        assert!(help.contains("--command-only-replies"), "{help}");
        assert!(
            help.contains(
                "chat run --bridge-state ~/.local/state/agentctl/chat --command-only-replies"
            ),
            "{help}"
        );
        assert!(help.contains("commanded only by run flag"), "{help}");
        assert!(help.contains("command_only_replies"), "{help}");
        for flag in [
            "--deliver-while-working",
            "--stale-composer-clear-after=30m",
            "--owner-alarm-after=5m",
            "--command-only-replies",
        ] {
            assert!(Cli::try_parse_from([
                "agentctl",
                "chat",
                "tick",
                "--bridge-state",
                "/tmp/chat-state",
                flag,
            ])
            .is_err());
        }
    }

    #[test]
    fn chat_run_reminds_after_sixty_idle_seconds_unless_told_otherwise() {
        let run = |extra: &[&str]| {
            let parsed = Cli::try_parse_from(
                [
                    "agentctl",
                    "chat",
                    "run",
                    "--bridge-state",
                    "/tmp/chat-state",
                ]
                .iter()
                .chain(extra),
            )?;
            let Some(Commands::Chat(Chat {
                command: ChatCommand::Run(run),
            })) = parsed.command
            else {
                panic!("expected chat run");
            };
            Ok::<_, clap::Error>(run)
        };
        let defaults = run(&[]).unwrap();
        assert_eq!(
            defaults.reply_reminder_idle.0,
            Some(Duration::from_secs(60))
        );
        assert_eq!(defaults.claude_bin, std::path::Path::new("claude"));
        let set = run(&[
            "--reply-reminder-idle",
            "2m",
            "--claude-bin",
            "/opt/claude/bin/claude",
        ])
        .unwrap();
        assert_eq!(set.reply_reminder_idle.0, Some(Duration::from_secs(120)));
        assert_eq!(
            set.claude_bin,
            std::path::Path::new("/opt/claude/bin/claude")
        );
        assert_eq!(
            run(&["--reply-reminder-idle", "0"])
                .unwrap()
                .reply_reminder_idle
                .0,
            None,
            "0 turns reminders off"
        );
        for bad in ["5s", "13h", "25h", "1d", "soon"] {
            assert!(run(&["--reply-reminder-idle", bad]).is_err(), "{bad}");
        }
        // Mid-turn notices for a headless coordinator (#2386): 3 tool calls over 2 minutes by
        // default, 0 tool calls for off, and bounded both ways.
        assert_eq!(defaults.reply_notice_tools, 3);
        assert_eq!(defaults.reply_notice_after, Duration::from_secs(120));
        let set = run(&["--reply-notice-tools", "5", "--reply-notice-after", "90"]).unwrap();
        assert_eq!(set.reply_notice_tools, 5);
        assert_eq!(set.reply_notice_after, Duration::from_secs(90));
        assert_eq!(
            run(&["--reply-notice-tools", "0"])
                .unwrap()
                .reply_notice_tools,
            0
        );
        for bad in [
            &["--reply-notice-tools", "101"][..],
            &["--reply-notice-tools", "x"],
            &["--reply-notice-after", "29s"],
            &["--reply-notice-after", "61m"],
            &["--reply-notice-after", "2d"],
        ] {
            assert!(run(bad).is_err(), "{bad:?}");
        }
        for flag in ["--reply-reminder-idle=60s", "--claude-bin=claude"] {
            assert!(Cli::try_parse_from([
                "agentctl",
                "chat",
                "tick",
                "--bridge-state",
                "/tmp/chat-state",
                flag,
            ])
            .is_err());
        }
    }

    #[test]
    fn start_slot_options_parse_and_need_slot() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "start",
            "worker",
            "--slot",
            "s1",
            "--slot-isolation",
            "root",
            "--slot-project",
            "/p",
        ])
        .unwrap();
        let Some(Commands::Start(start)) = parsed.command else {
            panic!("expected start");
        };
        assert_eq!(start.slot.as_deref(), Some("s1"));
        assert_eq!(start.slot_isolation.as_deref(), Some("root"));
        assert_eq!(start.slot_project, Some(PathBuf::from("/p")));
        for arguments in [
            vec!["agentctl", "start", "worker", "--slot-isolation", "userns"],
            vec!["agentctl", "start", "worker", "--slot-project", "/p"],
            vec![
                "agentctl",
                "start",
                "worker",
                "--slot",
                "s1",
                "--slot-isolation",
                "namespace",
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
        let parsed = Cli::try_parse_from([
            "agentctl",
            "start",
            "planner",
            "--project-box",
            "--box-writable",
            "project",
            "--box-isolation",
            "root",
            "--box-project",
            "/p",
            "--box-name",
            "lead",
        ])
        .unwrap();
        let Some(Commands::Start(start)) = parsed.command else {
            panic!("expected start");
        };
        assert!(start.project_box);
        assert_eq!(start.box_writable.as_deref(), Some("project"));
        assert_eq!(start.box_isolation.as_deref(), Some("root"));
        assert_eq!(start.box_project, Some(PathBuf::from("/p")));
        assert_eq!(start.box_name.as_deref(), Some("lead"));
        for arguments in [
            vec!["agentctl", "start", "w", "--box-writable", "project"],
            vec!["agentctl", "start", "w", "--box-isolation", "root"],
            vec!["agentctl", "start", "w", "--box-name", "lead"],
            vec!["agentctl", "start", "w", "--project-box", "--slot", "s1"],
            vec![
                "agentctl",
                "start",
                "w",
                "--project-box",
                "--box-writable",
                "all",
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
        let help = Cli::try_parse_from(["agentctl", "start", "--help"])
            .err()
            .unwrap()
            .to_string();
        for flag in [
            "--slot <SLOT>",
            "--slot-isolation",
            "--slot-project",
            "--project-box",
            "--box-writable",
            "--box-isolation",
            "--box-project",
            "--box-name",
            "AGENTCTL_WRKSLOTS_BIN",
        ] {
            assert!(help.contains(flag), "{flag} missing from start help");
        }
    }

    #[test]
    fn stop_parser_preserves_all_legacy_recovery_assertions() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "stop",
            "legacy",
            "--recover-legacy-adoption",
            "--expected-token",
            "generation-1",
            "--expected-record-sha256",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ])
        .unwrap();
        let Some(Commands::Stop(stop)) = parsed.command else {
            panic!("expected stop command");
        };
        assert_eq!(stop.agent.name, "legacy");
        assert!(stop.recover_legacy_adoption);
        assert!(!stop.retire_dead_adoption);
        assert_eq!(stop.expected_token.as_deref(), Some("generation-1"));
        assert_eq!(
            stop.expected_record_sha256.as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
    }

    /// #721: stopping the designated coordinator needs a handover or an
    /// explicit forced stop; both spellings parse.
    #[test]
    fn stop_parser_accepts_coordinator_handover_flags() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "stop",
            "coord-old",
            "--handover-to",
            "coord-new",
        ])
        .unwrap();
        let Some(Commands::Stop(stop)) = parsed.command else {
            panic!("expected stop command");
        };
        assert_eq!(stop.handover_to.as_deref(), Some("coord-new"));
        assert!(!stop.force_coordinator);
        let parsed =
            Cli::try_parse_from(["agentctl", "stop", "coord-old", "--force-coordinator"]).unwrap();
        let Some(Commands::Stop(stop)) = parsed.command else {
            panic!("expected stop command");
        };
        assert!(stop.force_coordinator);
        assert_eq!(stop.handover_to, None);
    }

    /// #3000: the handover retry a kept stop is refused with carries
    /// --keep-slot; an ordinary stop's does not invent it.
    #[test]
    fn coordinator_handover_retry_carries_keep_slot() {
        assert!(coordinator_stop_refusal("coord", true)
            .contains("`agentctl stop coord --handover-to NEW --keep-slot`"));
        assert!(!coordinator_stop_refusal("coord", false).contains("--keep-slot"));
    }

    /// #3000: stop help itself carries the exact keep-slot sequence --
    /// live, dead shell token retry, unknown native status command.
    #[test]
    fn stop_help_carries_the_exact_keep_slot_sequence() {
        let help = Cli::try_parse_from(["agentctl", "stop", "--help"])
            .err()
            .unwrap()
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for exact in [
            "1. Live, handed-off, released, dirty, or successor-held slot",
            "agentctl stop NAME --keep-slot",
            "2. Harness exited, its pane at the idle shell",
            "agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME --expected-token=sha256:<12 hex> --keep-slot",
            "3. Unknown native: `agentctl status NAME` prints dead_native_recovery",
            "--retire-dead-native --expected-token=sha256:<12 hex> --expected-record-sha256=<64 hex> --keep-slot",
            "archives the pinned record bytes, and closes no pane",
            "A stopping record -- a stop that died before archival -- takes cases 2 and 3 on the same proof (#3050).",
        ] {
            assert!(help.contains(exact), "stop help lacks {exact:?}: {help}");
        }
    }

    #[test]
    fn stop_parser_preserves_dead_adoption_assertions_and_refuses_both_selectors() {
        let digest = "a".repeat(64);
        let parsed = Cli::try_parse_from([
            "agentctl",
            "stop",
            "adopted",
            "--retire-dead-adoption",
            "--expected-token",
            "generation-1",
            "--expected-record-sha256",
            &digest,
        ])
        .unwrap();
        let Some(Commands::Stop(stop)) = parsed.command else {
            panic!("expected stop command");
        };
        assert!(stop.retire_dead_adoption);
        assert!(!stop.recover_legacy_adoption);
        assert_eq!(stop.expected_token.as_deref(), Some("generation-1"));
        assert_eq!(
            stop.expected_record_sha256.as_deref(),
            Some(digest.as_str())
        );
        let error = Cli::try_parse_from([
            "agentctl",
            "stop",
            "adopted",
            "--recover-legacy-adoption",
            "--retire-dead-adoption",
        ])
        .err()
        .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn embedded_chat_guide_requires_derived_stop_and_measured_resource_bounds() {
        for required in [
            "hello_seconds + close_seconds + shutdown_grace_seconds + 7",
            "outbound_command.timeout_millis +",
            "maximum of the applicable provider window",
            "complete selected provider timeout tuple",
            "agentctl-chat-request-inspection/v1",
            "ack_completed_at_millis",
            "outcome-unknown operations",
            "systemd 258 or newer",
            "ExecStop=/absolute/path/agentctl chat graceful-stop-main",
            "TimeoutStopSec=<DERIVED_SECONDS_WITH_MARGIN>",
            "TimeoutStopFailureMode=kill",
            "TasksMax=<MEASURED_TASKS_WITH_HEADROOM>",
            "MemoryMax=<MEASURED_HARD_LIMIT>",
        ] {
            assert!(
                crate::CHAT_USER_GUIDE.contains(required),
                "embedded Chat guide omitted {required:?}"
            );
        }
        for stale in [
            "TimeoutStopSec=60",
            "TimeoutStopSec=75",
            "TimeoutStopSec=85",
            "TasksMax=2048",
            "MemoryMax=4G",
        ] {
            assert!(
                !crate::CHAT_USER_GUIDE.contains(stale),
                "embedded Chat guide retained stale prescription {stale:?}"
            );
        }
    }

    #[test]
    fn embedded_chat_guides_teach_no_direct_slack_read() {
        // `#1698`: reads go through vibe-talk or bridge state; the bridge's own
        // internal calls are described without an agent recipe to copy. Only
        // these agent-facing surfaces are guarded: the bridge's internal
        // transport code (chat-subscription-slack src/, its cli.rs included)
        // is explicitly exempt, as is the example's write recipe.
        // Read at runtime, not include_str!: the packaged crate carries none
        // of these neighbours, and a compile-time read breaks its smoke build.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let neighbours: Vec<String> = [
            "../../skills/agentctl-chat/SKILL.md",
            "../chat-subscription-slack/examples/slack_format_compare.rs",
            "../chat-subscription-slack/README.md",
            "src/chat_service/sender_grants.rs",
        ]
        .iter()
        .filter_map(|path| std::fs::read_to_string(root.join(path)).ok())
        .collect();
        for guide in [crate::CHAT_USER_GUIDE, crate::CHAT_QUICKSTART]
            .into_iter()
            .chain(neighbours.iter().map(String::as_str))
        {
            for direct in [
                "slack.user describe",
                "slack.message list",
                "slack.file download",
                "slack.conversation members",
            ] {
                assert!(!guide.contains(direct), "a guide still teaches {direct:?}");
            }
        }
        assert!(crate::CHAT_USER_GUIDE.contains("\"$VT\" file --file-id="));
        assert!(crate::CHAT_USER_GUIDE.contains("search-server"));
        assert!(crate::CHAT_USER_GUIDE.contains("#1695"));
    }

    #[test]
    fn chat_bindings_and_unbind_parse_their_shapes() {
        // #2839 agentctl-bind-guard.
        let parsed = Cli::try_parse_from(["agentctl", "chat", "bindings", "museli-lt"])
            .expect("bindings with no bridge named");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Bindings(bindings),
        })) = parsed.command
        else {
            panic!("expected bindings command");
        };
        assert_eq!(bindings.agent, "museli-lt");
        assert!(!bindings.all);
        assert!(!bindings.json);
        assert!(bindings.target.bridge_state.is_none());
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "bindings",
            "museli-lt",
            "--bridge-state",
            "/tmp/chat-state",
            "--all",
            "--json",
        ])
        .expect("bindings with flags");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Bindings(bindings),
        })) = parsed.command
        else {
            panic!("expected bindings command");
        };
        assert!(bindings.all);
        assert!(bindings.json);
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "unbind",
            "--bridge-state",
            "/tmp/chat-state",
            "--thread",
            "spaces/example/threads/abc",
            "--reason",
            "the user asked",
        ])
        .expect("unbind");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Unbind(unbind),
        })) = parsed.command
        else {
            panic!("expected unbind command");
        };
        assert_eq!(unbind.thread, "spaces/example/threads/abc");
        assert_eq!(unbind.reason.as_deref(), Some("the user asked"));
        // Unbind without a bridge state is a usage error.
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "unbind",
            "--thread",
            "spaces/example/threads/abc",
        ])
        .is_err());
    }

    #[test]
    fn every_chat_subcommand_has_a_fence_class_row() {
        // #3085 chat-bridge-deregister. The integration test cannot
        // call the private classifier, so this table proves the
        // class of every argv shape it runs against a real archive,
        // the three argument splits included: latency without
        // --export or --backfill reads, held without --send or
        // --drop reads, and alarm reads only at status. Two dry
        // shapes are mutations all the same, because both fence:
        // rebind-thread --dry-run and migrate-state without --apply.
        let state = "/tmp/chat-state";
        // One 64-hex word serves as every pin and request key: the
        // parser checks none of them, and a fence refuses before a
        // handler could compare one.
        let key = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let thread = "spaces/example/threads/one";
        let mut rows: Vec<(&str, Vec<&str>)> = Vec::new();
        let mut row = |class: &'static str, argv: &[&'static str]| {
            rows.push((class, argv.to_vec()));
        };
        row("no_state", &["quickstart"]);
        row("no_state", &["userguide"]);
        row(
            "mutation",
            &[
                "init",
                "--bridge-state",
                state,
                "--config",
                "/tmp/bridge.json",
            ],
        );
        row(
            "mutation",
            &[
                "init",
                "--bridge-state",
                "/tmp/new-chat-state",
                "--config",
                "/tmp/bridge.json",
                "--from",
                state,
            ],
        );
        row("read_only", &["status", "--bridge-state", state]);
        row(
            "mutation",
            &[
                "grant",
                "--bridge-state",
                state,
                "users/guest",
                "--for",
                "12h",
            ],
        );
        row("read_only", &["grants", "--bridge-state", state, "--json"]);
        row(
            "mutation",
            &["revoke", "--bridge-state", state, "users/guest"],
        );
        row(
            "mutation",
            &["grant-limit", "--bridge-state", state, "--for", "7d"],
        );
        row(
            "mutation",
            &["repoint", "--bridge-state", state, "--agent", "coordinator"],
        );
        row("read_only", &["health", "--bridge-state", state, "--json"]);
        row("read_only", &["latency", "--bridge-state", state, "--json"]);
        row(
            "read_only",
            &[
                "latency",
                "--bridge-state",
                state,
                "--by",
                "profile",
                "--json",
            ],
        );
        row(
            "mutation",
            &["latency", "--bridge-state", state, "--export"],
        );
        row(
            "mutation",
            &["latency", "--bridge-state", state, "--backfill"],
        );
        row(
            "mutation",
            &[
                "latency",
                "--bridge-state",
                state,
                "--by",
                "profile",
                "--backfill",
            ],
        );
        row(
            "mutation",
            &[
                "jam",
                "--bridge-state",
                state,
                "--start",
                "45m",
                "--cause",
                "other",
            ],
        );
        row(
            "read_only",
            &["stranded", "--bridge-state", state, "--all", "--json"],
        );
        row("read_only", &["help"]);
        row("read_only", &["help", "reply"]);
        row("read_only", &["help", "--bridge-state", state, "001"]);
        row(
            "read_only",
            &["thread", "--bridge-state", state, "--thread", thread],
        );
        row("read_only", &["late-blocks", "--bridge-state", state]);
        row("read_only", &["held", "--bridge-state", state, "--json"]);
        row("read_only", &["alarm", "--bridge-state", state, "--json"]);
        row("read_only", &["alarm", "--bridge-state", state, "status"]);
        row("mutation", &["alarm", "--bridge-state", state, "ack"]);
        row(
            "mutation",
            &["alarm", "--bridge-state", state, "ack", "--bridge-down"],
        );
        row(
            "mutation",
            &["alarm", "--bridge-state", state, "snooze", "2h"],
        );
        row("mutation", &["alarm", "--bridge-state", state, "clear"]);
        for name in ["retry-checkpoint-gap", "retry-boundary-gap"] {
            row(
                "mutation",
                &[
                    name,
                    "--bridge-state",
                    state,
                    "--expected-gap-sha256",
                    key,
                    "--expected-checkpoint-sha256",
                    key,
                    "--expected-configuration-sha256",
                    key,
                    "--keep-cursor",
                    "cursor",
                    "--evidence-file",
                    "/tmp/evidence.json",
                    "--evidence-sha256",
                    key,
                ],
            );
        }
        row(
            "mutation",
            &[
                "accept-checkpoint-boundary",
                "--bridge-state",
                state,
                "--expected-checkpoint-sha256",
                key,
                "--expected-configuration-sha256",
                key,
                "--keep-cursor",
                "cursor",
            ],
        );
        row(
            "read_only",
            &["inspect", "--bridge-state", state, "--request", key],
        );
        // The flag is --settle-as, whatever the help example says:
        // the field is settle_as with a bare #[arg(long)].
        row(
            "mutation",
            &[
                "settle",
                "--bridge-state",
                state,
                key,
                "--settle-as",
                "delivered",
            ],
        );
        row(
            "mutation",
            &["retire", "--bridge-state", state, key, "--reason", "stale"],
        );
        row(
            "read_only",
            &["sent", "--bridge-state", state, "--request", key, "--json"],
        );
        for flag in ["--send", "--drop"] {
            // The handle's shape is judged by the handler, after
            // the gate, so any word classifies the split.
            row(
                "mutation",
                &["held", "--bridge-state", state, flag, "key/1"],
            );
        }
        row(
            "mutation",
            &[
                "publish",
                "--bridge-state",
                state,
                "--channel-id",
                "spaces/example",
                "--request-id",
                "123e4567-e89b-42d3-a456-426614174000",
                "hello",
            ],
        );
        row(
            "mutation",
            &[
                "open-thread",
                "--bridge-state",
                state,
                "--agent",
                "coordinator",
                "--text",
                "hello",
            ],
        );
        row(
            "read_only",
            &["bindings", "--bridge-state", state, "coordinator", "--json"],
        );
        row(
            "mutation",
            &["unbind", "--bridge-state", state, "--thread", thread],
        );
        row(
            "mutation",
            &[
                "rebind-thread",
                "--bridge-state",
                state,
                "--thread",
                thread,
                "--agent",
                "coordinator",
            ],
        );
        row(
            "mutation",
            &[
                "rebind-thread",
                "--bridge-state",
                state,
                "--thread",
                thread,
                "--agent",
                "coordinator",
                "--dry-run",
            ],
        );
        row(
            "read_only",
            &["binding-health", "--bridge-state", state, "--json"],
        );
        row("mutation", &["tick", "--bridge-state", state]);
        row("mutation", &["run", "--bridge-state", state]);
        row(
            "mutation",
            &[
                "reply",
                "--bridge-state",
                state,
                "--request",
                key,
                "--reply-id",
                "001",
                "--file",
                "/tmp/reply.md",
            ],
        );
        row(
            "mutation",
            &["close", "--bridge-state", state, "--request", key],
        );
        row(
            "read_only",
            &["history", "--bridge-state", state, "--request", key],
        );
        row(
            "read_only",
            &["context", "--bridge-state", state, "--request", key],
        );
        row("mutation", &["migrate-state", "--bridge-state", state]);
        row(
            "mutation",
            &["migrate-state", "--bridge-state", state, "--apply"],
        );
        row("deregister_exempt", &["deregister", "--bridge", "old"]);
        row(
            "deregister_exempt",
            &["deregister", "--bridge-state", state],
        );
        row(
            "deregister_exempt",
            &[
                "deregister",
                "--apply",
                "--bridge-state",
                state,
                "--archive-to",
                "/tmp/archive",
                "--expected-bridge-id",
                "0123456789abcdef",
                "--expected-state",
                "1:2",
                "--expected-plan-sha256",
                key,
                "--reason",
                "replaced",
            ],
        );
        row(
            "mutation",
            &[
                "launch",
                "--bridge-state",
                state,
                "--config",
                "/tmp/bridge.json",
            ],
        );
        // No state argument stands here, so no fence test is
        // possible; the class row and the pidfd mismatch test in
        // chat_service.rs are its whole cover.
        row(
            "mutation",
            &[
                "graceful-stop-main",
                "--main-pid",
                "1",
                "--main-pidfd-id",
                "0",
            ],
        );

        for (class, argv) in &rows {
            let mut words = vec!["agentctl", "chat"];
            words.extend_from_slice(argv);
            let parsed = Cli::try_parse_from(words.iter().copied())
                .unwrap_or_else(|error| panic!("{argv:?} did not parse: {error}"));
            let Some(Commands::Chat(chat)) = parsed.command else {
                panic!("{argv:?} parsed as another command");
            };
            assert_eq!(
                chat_command_class(&chat.command),
                *class,
                "{argv:?} has the wrong fence class"
            );
        }
        // Exhaustive, not merely long: the table's first words are
        // exactly the subcommands clap reports under chat, so a new
        // variant appears here whether or not anyone adds a row.
        // Chat disables clap's own help subcommand, so the help in
        // this list is the real Help variant and nothing is
        // filtered out.
        let mut command = Cli::command();
        command.build();
        let declared: std::collections::BTreeSet<&str> = command
            .find_subcommand_mut("chat")
            .expect("chat")
            .get_subcommands()
            .map(clap::Command::get_name)
            .collect();
        let tabled: std::collections::BTreeSet<&str> =
            rows.iter().map(|(_, argv)| argv[0]).collect();
        assert_eq!(
            tabled, declared,
            "the fence table and the chat subcommands disagree; \
             give every chat command a class row here, and a fence, \
             read-only, or exempt row in chat_deregister_cli.rs"
        );
    }

    #[test]
    fn deregister_and_alarm_help_state_their_limits() {
        // #3085 chat-bridge-deregister. A pin, not a fix: every
        // limit the acceptance criteria enumerate stands in
        // DEREGISTER_HELP already, and this keeps a later edit
        // from quietly promising more than the command proves.
        // Clap wraps, so the whitespace is flattened first.
        let help = |name: &str| {
            let rendered = Cli::command()
                .find_subcommand_mut("chat")
                .expect("chat")
                .find_subcommand_mut(name)
                .unwrap_or_else(|| panic!("chat {name}"))
                .render_long_help()
                .to_string();
            rendered.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let deregister = help("deregister");
        for phrase in [
            "readable stopped discovered state only",
            "same filesystem",
            "no force and no undo",
            "There is no --force and no undo",
            "no unit proof",
            "Stop and remove the bridge's unit first",
            "Arbitrary units, scripts, and other registries are not searched",
            "edits no unit, restore, or alert settings",
            "a stale opt-out word may be reported unknown afterwards",
            "no proof about a same-key owner out of scope, with the index off, \
             or unregistered",
            "such an owner's queue ID can be tombstoned",
            "A window stands between the ownership scan and a queue write",
            "53bcc1a5e",
            "the oldest tombstone-honouring drainer",
            "once the claims are gone there is no watcher row",
            "An old build does not honour the journal fence",
            "may re-register or run an archived state if pointed at it",
            "Nothing is posted, no owner reply is stored",
            "no provider, helper, plugin, terminal backend, service manager, \
             or child process is contacted",
            "A dry run creates nothing",
            "renames with no replacement",
            "Every ambiguous queue refuses",
            "`init` or `launch` there would make a new bridge",
            "a manual copy makes no journal and removes no claim",
            "The Python edition refuses deregister but honours the journal fence",
            "agentctl-chat-deregister/v1",
            "75 once a journal stands incomplete or blocked",
            "--write-off-open-work",
            "--expected-plan-sha256",
        ] {
            assert!(
                deregister.contains(phrase),
                "{phrase:?} missing from chat deregister --help: {deregister}"
            );
        }
        // The alarm page carries the other half of the separation:
        // acknowledgement, opt-out, and lifecycle are three things,
        // and a record that cannot be read is never absent.
        let alarm = help("alarm");
        for phrase in [
            "No episode saved says nothing about requests or messages held in \
             bridge state",
            "a corrupt or undecodable record is unreadable, never absent",
            "snooze or clear never overwrites a corrupt silence record",
            "a corrupt episode alone stops neither",
            "ack --bridge-down acknowledges the watcher's bridge-down episode \
             (#3059), with no in-bridge episode needed",
            "plain ack and snooze silence no watcher notice, clear removes \
             that stamp too, and the bridge row still says down",
            "The per-bridge bridge_alerts_opt_out is a different thing again",
            "never for one holding a deregistration journal",
            "Neither removes a bridge; chat deregister is the lifecycle command",
            "None of them touches a request",
            "agentctl-chat-alarm/v1",
            "episode_state (present, absent or unreadable)",
        ] {
            assert!(
                alarm.contains(phrase),
                "{phrase:?} missing from chat alarm --help: {alarm}"
            );
        }
    }

    #[test]
    fn chat_binding_health_parses_and_its_help_states_the_contract() {
        // #3056 chat-binding-health.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "binding-health",
            "--bridge-state",
            "/tmp/chat-state",
            "--json",
        ])
        .expect("binding-health");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::BindingHealth(health),
        })) = parsed.command
        else {
            panic!("expected binding-health command");
        };
        assert!(health.json);
        assert!(
            Cli::try_parse_from(["agentctl", "chat", "binding-health", "--bridge", "coord",])
                .is_ok()
        );
        // One bridge is required, and both spellings conflict.
        assert!(Cli::try_parse_from(["agentctl", "chat", "binding-health"]).is_err());
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "binding-health",
            "--bridge-state",
            "/tmp/chat-state",
            "--bridge",
            "coord",
        ])
        .is_err());
        // The global flag parses; the document ignores it by
        // construction, which the binary test proves.
        assert!(Cli::try_parse_from([
            "agentctl",
            "--show-tokens",
            "chat",
            "binding-health",
            "--bridge-state",
            "/tmp/chat-state",
            "--json",
        ])
        .is_ok());
        let help = Cli::command()
            .find_subcommand_mut("chat")
            .expect("chat")
            .find_subcommand_mut("binding-health")
            .expect("chat binding-health")
            .render_long_help()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "agentctl-chat-binding-health/v1",
            "binding-health.json",
            "every 10 seconds of loop progress",
            "first check 30 seconds or more after its last write",
            "not proved pane liveness",
            "not a synonym for healthy",
            "No raw token appears even with --show-tokens",
            "need not sum to the bridge count",
            "a request crossing the stalled bound changes it",
            "unconfirmed even when the registry is unavailable",
            "follows its live rename alias read-only",
            "target.agent_name and every route stay the configured name",
            "An expired or broken alias is not pruned",
            "never contacts Herdr or the provider",
            "0 whenever a document is produced",
            "--bridge-state",
            "--bridge",
            "--json",
        ] {
            assert!(flat.contains(phrase), "{phrase:?} missing from {flat}");
        }
    }

    #[test]
    fn chat_rebind_thread_parses_and_its_help_states_the_contract() {
        // #3058 chat-rebind-thread.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "rebind-thread",
            "--bridge-state",
            "/tmp/chat-state",
            "--thread",
            "-thread",
            "--agent",
            "lane",
            "--channel-id",
            "spaces/example",
            "--root-message-id",
            "-root",
            "--dry-run",
            "--wait",
            "600",
        ])
        .expect("rebind-thread");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::RebindThread(rebind),
        })) = parsed.command
        else {
            panic!("expected rebind-thread command");
        };
        assert_eq!(rebind.thread, "-thread");
        assert_eq!(rebind.root_message_id.as_deref(), Some("-root"));
        assert!(rebind.dry_run);
        assert_eq!(rebind.wait, 600);
        let base = [
            "agentctl",
            "chat",
            "rebind-thread",
            "--bridge",
            "coord",
            "--thread",
            "t",
            "--agent",
            "lane",
        ];
        assert!(Cli::try_parse_from(base).is_ok());
        for wait in ["0", "601"] {
            let mut arguments = base.to_vec();
            arguments.extend(["--wait", wait]);
            assert!(Cli::try_parse_from(arguments).is_err(), "--wait {wait}");
        }
        assert!(Cli::try_parse_from(["agentctl", "chat", "rebind-thread"]).is_err());
        let help = Cli::command()
            .find_subcommand_mut("chat")
            .expect("chat")
            .find_subcommand_mut("rebind-thread")
            .expect("chat rebind-thread")
            .render_long_help()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "agentctl-chat-rebind-thread/v1",
            "Use `chat repoint` instead",
            "would_try_to_move, never moved",
            "no helper is required",
            "may not assert an unproved canonical thread",
            "record-running or starting, not pane-proved",
            "one live direct thread per agent",
            "same agent is a real rebind",
            "raw and /goal work included",
            "Granted-sender, settled, answered, and closed work stays",
            "existing 30-minute resolver",
            "No token, message text, or sender appears",
            "75 while the recorded operation stays pending",
            "--channel-id",
            "--root-message-id",
            "--dry-run",
            "--wait",
        ] {
            assert!(flat.contains(phrase), "{phrase:?} missing from {flat}");
        }
    }

    #[test]
    fn rename_binding_flags_parse_and_conflict() {
        // #2818 agentctl-rename-binding-guard.
        let parsed = Cli::try_parse_from([
            "agentctl",
            "rename",
            "worker",
            "reviewer",
            "--move-bindings",
            "--bridge-state",
            "/tmp/one",
            "--bridge-state",
            "/tmp/two",
        ])
        .expect("rename with move-bindings");
        let Some(Commands::Rename(rename)) = parsed.command else {
            panic!("expected rename command");
        };
        assert!(rename.move_bindings);
        assert!(!rename.end_bindings);
        assert_eq!(rename.bridge_state.len(), 2);
        let error = Cli::try_parse_from([
            "agentctl",
            "rename",
            "worker",
            "reviewer",
            "--move-bindings",
            "--end-bindings",
        ])
        .err()
        .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn chat_open_thread_parses_agent_and_exactly_one_input_shape() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "open-thread",
            "--bridge-state",
            "/tmp/chat-state",
            "--agent",
            "museli-lt",
            "--text",
            "please check the gate",
        ])
        .expect("open-thread with text");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::OpenThread(open),
        })) = parsed.command
        else {
            panic!("expected open-thread command");
        };
        assert_eq!(open.agent, "museli-lt");
        assert_eq!(open.text.as_deref(), Some("please check the gate"));
        assert!(open.file.is_none());
        assert!(open.channel_id.is_none());
        // Both input shapes at once are refused.
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "open-thread",
            "--bridge-state",
            "/tmp/chat-state",
            "--agent",
            "museli-lt",
            "--text",
            "hello",
            "--file",
            "ask.md",
        ])
        .is_err());
    }

    #[test]
    fn chat_publish_parses_exactly_one_bounded_input_shape_and_lowercase_uuid() {
        let uuid = "123e4567-e89b-42d3-a456-426614174000";
        let parsed = Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "spaces/example",
            "--request-id",
            uuid,
            "hello",
        ])
        .expect("positional publish text");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Publish(publish),
        })) = parsed.command
        else {
            panic!("expected publish command");
        };
        assert_eq!(publish.channel_id, "spaces/example");
        assert_eq!(publish.request_id, uuid);
        assert_eq!(publish.text.as_deref(), Some("hello"));
        assert!(publish.file.is_none());
        assert!(publish.thread_id.is_none());
        // #2629: plain publish carries no reply-to; the flag names its target.
        assert!(publish.reply_to.is_none());
        let answering = Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "C0123ABCD",
            "--request-id",
            uuid,
            "--reply-to",
            "C0123ABCD/messages/1700000000.000100",
            "hello",
        ])
        .expect("publish with reply-to");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Publish(answering),
        })) = answering.command
        else {
            panic!("expected publish command");
        };
        assert_eq!(
            answering.reply_to.as_deref(),
            Some("C0123ABCD/messages/1700000000.000100")
        );

        let threaded = Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "spaces/example",
            "--thread-id",
            "spaces/example/threads/one",
            "--request-id",
            uuid,
            "--file",
            "message.txt",
        ])
        .expect("threaded publish");
        let Some(Commands::Chat(Chat {
            command: ChatCommand::Publish(threaded),
        })) = threaded.command
        else {
            panic!("expected threaded publish command");
        };
        assert_eq!(
            threaded.thread_id.as_deref(),
            Some("spaces/example/threads/one")
        );

        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "spaces/example",
            "--request-id",
            uuid,
            "--file",
            "message.txt",
        ])
        .is_ok());
        for invalid in [
            "123E4567-e89b-42d3-a456-426614174000",
            "123e4567-e89b-12d3-a456-426614174000",
            "not-a-uuid",
        ] {
            assert!(Cli::try_parse_from([
                "agentctl",
                "chat",
                "publish",
                "--bridge-state",
                "/tmp/chat-state",
                "--channel-id",
                "spaces/example",
                "--request-id",
                invalid,
                "hello",
            ])
            .is_err());
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "spaces/example",
            "--request-id",
            uuid,
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "agentctl",
            "chat",
            "publish",
            "--bridge-state",
            "/tmp/chat-state",
            "--channel-id",
            "spaces/example",
            "--request-id",
            uuid,
            "hello",
            "--file",
            "message.txt",
        ])
        .is_err());
    }
    #[test]
    fn invalid_timeouts_and_ambiguous_prompts_are_rejected() {
        for value in ["NaN", "inf", "-1", "31536001"] {
            assert!(seconds(value).is_err());
        }
        assert!(startup_seconds("0").is_err());
        assert!(positive_seconds("0").is_err());
        for option in ["--ready-timeout", "--working-timeout"] {
            assert!(Cli::try_parse_from([
                "agentctl",
                "chat",
                "run",
                "--bridge-state",
                "/tmp/chat-state",
                option,
                "30.000001",
            ])
            .is_err());
        }
        assert!(Cli::try_parse_from([
            "agentctl",
            "goal",
            "worker",
            "--goal-command-json",
            "[\"codex\",\"app-server\"]"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "agentctl", "send", "worker", "prompt", "--file", "task.txt"
        ])
        .is_err());
    }

    #[test]
    fn chat_capabilities_separate_code_installation_from_runtime_evidence() {
        let plugins = crate::plugins::PluginInventory {
            home: Some(PathBuf::from("/tmp/fixture-home")),
            discovered: vec![crate::plugins::DiscoveredPlugin {
                name: "fixture-chat".to_owned(),
                capability: "chat-subscription.fixture".to_owned(),
                executable: "backend".to_owned(),
                protocol_name: chat_subscription_plugin::PROTOCOL_NAME,
                protocol_min: 1,
                protocol_max: 1,
                origin: "discovered",
                status: crate::plugins::MaturityStatus::discovered(true),
                process_phase_timeouts:
                    chat_subscription_plugin::process::ProcessPhaseTimeouts::new(
                        std::time::Duration::from_secs(10),
                        std::time::Duration::from_secs(30),
                        std::time::Duration::from_secs(30),
                        std::time::Duration::from_secs(10),
                        std::time::Duration::from_secs(2),
                    )
                    .expect("fixture process phase timeouts"),
                executable_identity: None,
                ignored_manifest_keys: Vec::new(),
            }],
            refused: vec![crate::plugins::RefusedPlugin {
                entry: "old-chat".to_owned(),
                code: "incompatible_protocol",
                detail: "fixture refusal".to_owned(),
            }],
        };
        let document = capabilities_document(PathBuf::from("registry"), plugins, "herdr");
        assert_eq!(document["interactive"]["backends"], json!(["herdr"]));
        assert_eq!(
            document["term_backends"]["available"],
            json!(["herdr", "tmux"])
        );
        assert_eq!(document["term_backends"]["selected"], "herdr");
        assert_eq!(document["chat_subscriptions"]["core"]["origin"], "built_in");
        assert_eq!(
            document["chat_subscriptions"]["core"]["protocol_name"],
            "agentctl-chat-subscription"
        );
        let discovered = &document["chat_subscriptions"]["plugins"]["discovered"][0];
        assert_eq!(discovered["origin"], "discovered");
        assert_eq!(discovered["status"]["implemented"], true);
        assert_eq!(discovered["status"]["configured"], false);
        assert_eq!(discovered["status"]["connected"], false);
        assert_eq!(discovered["status"]["live_verified"], false);
        assert_eq!(
            document["chat_subscriptions"]["plugins"]["refused"][0]["code"],
            "incompatible_protocol"
        );
        assert_eq!(
            document["chat_subscriptions"]["reference_backends"][0]["status"]["implemented"],
            false
        );
        assert_eq!(
            document["chat_subscriptions"]["reference_backends"][0]["available"],
            json!(["design"])
        );
        assert!(
            document["chat_subscriptions"]["reference_backends"][0]["missing"]
                .as_array()
                .expect("missing capability list")
                .contains(&json!("rust-provider"))
        );
    }

    #[test]
    fn agentcloud_start_flags_parse_document_and_refuse_misuse() {
        let parsed = Cli::try_parse_from([
            "agentctl",
            "--agentcloudctl-bin",
            "/opt/bin/agentcloudctl",
            "start",
            "sub-cloud",
            "--harness",
            "agentcloud",
            "--cloud-harness",
            "claude-code",
            "--provision",
            "--envspec",
            "monorepo",
            "--purpose",
            "sub-cloud checkout",
            "--agentterm-bin",
            "/opt/bin/agentterm",
        ])
        .expect("agentcloud start parses");
        assert_eq!(
            parsed.agentcloudctl_bin,
            PathBuf::from("/opt/bin/agentcloudctl")
        );
        assert_eq!(parsed.agentterm_bin, PathBuf::from("/opt/bin/agentterm"));
        let Some(Commands::Start(start)) = parsed.command else {
            panic!("expected start");
        };
        assert!(start.provision);
        assert_eq!(start.cloud_harness.as_deref(), Some("claude-code"));
        for invalid in [
            vec![
                "start",
                "sub-cloud",
                "--harness",
                "agentcloud",
                "--envspec",
                "monorepo",
            ],
            vec![
                "start",
                "sub-cloud",
                "--harness",
                "agentcloud",
                "--provision",
                "--node-id",
                "n1",
            ],
            vec![
                "start",
                "sub-cloud",
                "--harness",
                "agentcloud",
                "--cloud-harness",
                "claude",
            ],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("agentctl").chain(invalid.iter().copied()))
                    .is_err(),
                "accepted {invalid:?}"
            );
        }
        let help = Cli::try_parse_from(["agentctl", "start", "--help"])
            .err()
            .expect("start help")
            .to_string();
        for required in [
            "--cloud-harness",
            "--provision",
            "--envspec",
            "--purpose",
            "--cloud-workspace",
            "--node-id",
            "--agentcloudctl-bin",
            "--agentterm-bin",
            "agentterm -s SESSION_ID",
            "300",
        ] {
            assert!(help.contains(required), "start help omitted {required:?}");
        }
        for (command, required) in [
            ("stop", "--skip-cloud-halt"),
            ("send", "idempotency"),
            ("read", "--output last"),
            ("wait", "--until settle"),
        ] {
            let help = Cli::try_parse_from(["agentctl", command, "-h"])
                .err()
                .expect("short help")
                .to_string();
            assert!(help.contains(required), "{command} -h omitted {required:?}");
        }
    }

    #[test]
    fn agentcloud_flags_are_usage_errors_outside_agentcloud_launches() {
        let registry = std::env::temp_dir().join(format!(
            "agentctl-cli-cloud-{}-{}",
            std::process::id(),
            line!()
        ));
        let registry = registry.display().to_string();
        for arguments in [
            vec![
                "--registry",
                registry.as_str(),
                "--herdr-bin",
                "/nonexistent/herdr",
                "start",
                "sub-local",
                "--harness",
                "codex",
                "--provision",
            ],
            vec![
                "--registry",
                registry.as_str(),
                "--herdr-bin",
                "/nonexistent/herdr",
                "start",
                "sub-local",
                "--profile",
                "cloud",
                "--cloud-workspace",
                "/w",
            ],
        ] {
            let code = main(arguments.iter().map(OsString::from));
            assert_eq!(code, 2, "{arguments:?}");
        }
        assert!(!Path::new(&registry).exists());
        assert_eq!(
            main(["skill", "install", "--agentterm-bin", "/x"].map(OsString::from)),
            2
        );
    }

    #[test]
    fn an_empty_from_session_pins_a_human_send_even_inside_a_session() {
        let inside = Some("c0ffee00-0000-4000-8000-000000000001".to_owned());
        assert_eq!(caller_session(Some(String::new()), inside.clone()), None);
        assert_eq!(caller_session(None, inside.clone()), inside);
        assert_eq!(
            caller_session(Some("a".to_owned()), inside),
            Some("a".to_owned())
        );
        assert_eq!(caller_session(None, Some(String::new())), None);
        assert_eq!(caller_session(None, None), None);
    }

    #[test]
    fn agentcloud_records_advertise_only_the_cloud_interface() {
        let mut record = json!({
            "name": "sub-cloud",
            "adapter": "agentcloud",
            "mode": "interactive",
            "backend": "herdr",
        });
        add_capabilities(&mut record);
        assert_eq!(record["capabilities"], json!(CLOUD_CAPABILITIES));
        assert!(!record["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("drain")));
    }

    #[test]
    fn adopted_interactive_records_advertise_the_full_named_interface() {
        let mut record = json!({
            "name": "foreign",
            "adapter": "herdr-foreign",
            "mode": "interactive",
            "backend": "herdr",
        });
        add_capabilities(&mut record);
        assert_eq!(
            record["capabilities"],
            json!([
                "send",
                "status",
                "read",
                "wait",
                "stop",
                "attach",
                "pause",
                "resume",
                "terminal-snapshot",
                "drain",
                "goal",
                "bind-session",
                "anchor",
                "rename"
            ])
        );
    }

    #[test]
    fn replace_capability_matches_the_local_herdr_pane_scope() {
        // #3137: replace reuses a local interactive Herdr pane, which is
        // all `fresh_pane` accepts. An adopted, relayed or tmux record
        // mustn't advertise an operation replace refuses by name, while
        // rename really does cover every one of these but the relay.
        for (adapter, backend, replace, rename) in [
            ("herdr", "herdr", true, true),
            ("herdr-pane", "herdr", true, true),
            ("herdr-foreign", "herdr", false, true),
            ("herdr-relay", "herdr", false, false),
            ("tmux", "tmux", false, true),
            ("tmux-foreign", "tmux", false, true),
        ] {
            let mut record = json!({
                "name": "worker",
                "adapter": adapter,
                "mode": "interactive",
                "backend": backend,
            });
            add_capabilities(&mut record);
            let capabilities = record["capabilities"].as_array().unwrap();
            assert_eq!(
                capabilities.contains(&json!("replace")),
                replace,
                "{adapter}: {record}"
            );
            assert_eq!(
                capabilities.contains(&json!("rename")),
                rename,
                "{adapter}: {record}"
            );
        }
    }
}
#[test]
fn ordinary_session_control_does_not_discover_plugins() {
    assert!(plugin_discovery_required(&Commands::Capabilities(
        CapabilitiesArgs { json: false }
    )));
    assert!(!plugin_discovery_required(&Commands::List(ListArgs {
        show_argv: false,
        no_probe: false,
        json: false,
    })));
    assert!(!plugin_discovery_required(&Commands::Status(StatusArgs {
        name: "worker".to_owned(),
        show_argv: false,
        message: None,
        json: false,
    })));
}

#[test]
fn watch_settings_migration_flag_previews_conflicts_and_documents_its_floor() {
    // #3071: a preview writes no registry, layout included; the apply
    // is the restore write its siblings are.
    for (arguments, writes) in [
        (
            vec!["agentctl", "restore", "--migrate-watch-settings"],
            false,
        ),
        (
            vec!["agentctl", "restore", "--migrate-watch-settings", "--apply"],
            true,
        ),
    ] {
        let command = Cli::try_parse_from(arguments).unwrap().command.unwrap();
        let Commands::Restore(value) = &command else {
            panic!("restore");
        };
        assert!(value.migrate_watch_settings);
        assert_eq!(writes_registry(&command), writes);
    }
    for mode in [
        "--boot",
        "--force",
        "--dry-run",
        "--write-agents",
        "--migrate-reports",
    ] {
        assert!(
            Cli::try_parse_from(["agentctl", "restore", "--migrate-watch-settings", mode]).is_err(),
            "{mode} must conflict"
        );
    }
    let help = Cli::try_parse_from(["agentctl", "restore", "--help"])
        .err()
        .unwrap()
        .to_string();
    let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "--migrate-watch-settings",
        "backups/watch-settings-<unix seconds>/",
        "differing values",
        "0.8.0 or later",
        "exit 0, or 75",
    ] {
        assert!(flat.contains(needle), "restore help lacks {needle}: {flat}");
    }
}

#[test]
fn direct_report_delegate_and_takes_reports_parse_and_help() {
    let cli = Cli::try_parse_from([
        "agentctl",
        "delegate",
        "--to",
        "sub",
        "lane-a",
        "lane-b",
        "--brief-file",
        "b.md",
        "--dry-run",
    ])
    .unwrap();
    let Some(Commands::Delegate(value)) = cli.command else {
        panic!("delegate");
    };
    assert_eq!(value.to, "sub");
    assert_eq!(value.names, ["lane-a", "lane-b"]);
    assert!(value.dry_run);
    assert!(!writes_registry(&Commands::Delegate(Delegate {
        to: "sub".to_owned(),
        names: vec!["lane-a".to_owned()],
        brief_file: PathBuf::from("b.md"),
        dry_run: true,
    })));
    assert!(writes_registry(&Commands::Delegate(Delegate {
        to: "sub".to_owned(),
        names: vec!["lane-a".to_owned()],
        brief_file: PathBuf::from("b.md"),
        dry_run: false,
    })));
    assert!(Cli::try_parse_from(["agentctl", "delegate", "--to", "sub", "lane-a"]).is_err());
    assert!(Cli::try_parse_from([
        "agentctl",
        "start",
        "sub",
        "--takes-reports",
        "lane-a,lane-b",
        "--file",
        "b.md",
    ])
    .is_ok());
    assert_eq!(parse_takes_reports("a,b-c").ok().unwrap(), ["a", "b-c"]);
    for bad in ["", "a,,b", "a,a", "Bad", "a,"] {
        assert!(parse_takes_reports(bad).is_err(), "{bad:?}");
    }
    for (command, needles) in [
        (
            "start",
            &[
                "direct_report_cap",
                "--takes-reports",
                "Requires --file",
                "exit 1",
            ][..],
        ),
        (
            "delegate",
            &["--brief-file", "--dry-run", "created_by", "exit 1"][..],
        ),
        ("manage", &["direct_report_cap"][..]),
        ("adopt", &["direct_report_cap"][..]),
        ("tree", &["direct_report_cap"][..]),
    ] {
        let help = Cli::try_parse_from(["agentctl", command, "--help"])
            .err()
            .unwrap()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in needles {
            assert!(
                flat.contains(needle),
                "{command} help lacks {needle}: {flat}"
            );
        }
    }
}

#[test]
fn coordinator_prune_index_parses_writes_no_registry_and_documents_its_proof() {
    fn coordinator(command: CoordinatorCommand) -> Commands {
        Commands::Coordinator(Coordinator { command })
    }
    // Set, clear, and a repair apply write the caller's registry;
    // prune-index is host-wide, so neither mode may auto-migrate it
    // (#724), and a repair audit writes nothing (#3129).
    assert!(writes_registry(&coordinator(CoordinatorCommand::Set(
        Named {
            name: "coordinator".to_owned(),
        }
    ))));
    assert!(writes_registry(&coordinator(CoordinatorCommand::Clear)));
    assert!(!writes_registry(&coordinator(CoordinatorCommand::Show)));
    for apply in [false, true] {
        assert!(!writes_registry(&coordinator(
            CoordinatorCommand::PruneIndex(PruneIndex { apply })
        )));
    }
    let preview = Cli::try_parse_from(["agentctl", "coordinator", "prune-index"]).unwrap();
    assert!(matches!(
        preview.command,
        Some(Commands::Coordinator(Coordinator {
            command: CoordinatorCommand::PruneIndex(PruneIndex { apply: false }),
        }))
    ));
    let applied =
        Cli::try_parse_from(["agentctl", "coordinator", "prune-index", "--apply"]).unwrap();
    assert!(matches!(
        applied.command,
        Some(Commands::Coordinator(Coordinator {
            command: CoordinatorCommand::PruneIndex(PruneIndex { apply: true }),
        }))
    ));
    for (arguments, needles) in [
        (
            &["agentctl", "coordinator", "--help"][..],
            &[
                "prune-index is the one host-wide verb",
                "ignores --registry",
                "needs no Herdr",
            ][..],
        ),
        (
            &["agentctl", "coordinator", "prune-index", "--help"][..],
            &[
                "agentctl coordinator prune-index --apply",
                "--registry is ignored",
                "$AGENTCTL_COORDINATOR_INDEX_DIR",
                "$XDG_STATE_HOME/agentctl/coordinators",
                "~/.local/state/agentctl/coordinators",
                "agentctl-coordinator-index/v1",
                "agentctl-coordinator-index-prune/v1",
                "registry-exists",
                "unproved-registry",
                "unproved-entry",
                "ignored",
                "Exit 0",
                "1 when a deletion or the directory sync failed",
                "2 for a usage error",
                "75 when the index cannot be listed",
            ][..],
        ),
    ] {
        let help = Cli::try_parse_from(arguments.iter().copied())
            .err()
            .unwrap()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in needles {
            assert!(flat.contains(needle), "help lacks {needle}: {flat}");
        }
    }
}

#[test]
fn org_move_and_speaker_parse_write_the_right_things_and_document_themselves() {
    let root =
        Cli::try_parse_from(["agentctl", "org", "move", "--root", "liaison", "--dry-run"]).unwrap();
    assert!(matches!(
        root.command,
        Some(Commands::Org(Org {
            command: OrgCommand::Move(OrgMove { dry_run: true, .. })
        }))
    ));
    assert!(Cli::try_parse_from([
        "agentctl",
        "org",
        "move",
        "lane-a",
        "--under",
        "lieutenant",
        "--json"
    ])
    .is_ok());
    for verb in ["grant", "revoke"] {
        assert!(Cli::try_parse_from(["agentctl", "org", "speaker", verb, "lieutenant"]).is_ok());
    }
    assert!(Cli::try_parse_from(["agentctl", "org", "speaker", "list"]).is_ok());
    for bad in [
        vec!["agentctl", "org", "move"],
        vec!["agentctl", "org", "move", "lane-a"],
        vec!["agentctl", "org", "move", "lane-a", "--root", "liaison"],
        vec![
            "agentctl", "org", "move", "--root", "liaison", "--under", "coord",
        ],
        vec!["agentctl", "org", "speaker", "list", "lieutenant"],
    ] {
        assert!(Cli::try_parse_from(bad.clone()).is_err(), "{bad:?}");
    }
    fn org(command: OrgCommand) -> Commands {
        Commands::Org(Org { command })
    }
    let mv = |dry_run| {
        org(OrgCommand::Move(OrgMove {
            name: None,
            root: Some("liaison".to_owned()),
            under: None,
            dry_run,
            json: false,
        }))
    };
    assert!(!writes_registry(&mv(true)), "a dry run must not migrate");
    assert!(writes_registry(&mv(false)));
    for command in [
        OrgSpeakerCommand::Grant(Named {
            name: "lieutenant".to_owned(),
        }),
        OrgSpeakerCommand::Revoke(Named {
            name: "lieutenant".to_owned(),
        }),
    ] {
        assert!(writes_registry(&org(OrgCommand::Speaker(OrgSpeaker {
            command
        }))));
    }
    assert!(!writes_registry(&org(OrgCommand::Speaker(OrgSpeaker {
        command: OrgSpeakerCommand::List,
    }))));
    for (arguments, needles) in [
        (
            &["agentctl", "org", "--help"][..],
            &[
                "org move --root liaison --dry-run",
                "never an ancestry trick",
            ][..],
        ),
        (
            &["agentctl", "org", "move", "--help"][..],
            &[
                "agentctl-org-move/v1",
                "--dry-run takes no locks and writes nothing at all",
                "direct_report_cap",
                "restore.json, chat bridges, and watcher units are not changed",
                "75 for a partial write failure",
                "Text is the default",
            ][..],
        ),
        (
            &["agentctl", "org", "speaker", "--help"][..],
            &[
                "does not recall mail already in an outbox",
                "grant time only",
            ][..],
        ),
        (
            &["agentctl", "org", "speaker", "list", "--help"][..],
            &["agentctl-team-speakers/v1", "no raw token"][..],
        ),
        (&["agentctl", "tree", "--help"][..], &["team speaker"][..]),
    ] {
        let help = Cli::try_parse_from(arguments.iter().copied())
            .err()
            .unwrap()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in needles {
            assert!(
                flat.contains(needle),
                "{arguments:?} help lacks {needle}: {flat}"
            );
        }
    }
}

#[test]
fn coordinator_repair_reports_parses_audits_by_default_and_documents_its_proof() {
    fn coordinator(command: CoordinatorCommand) -> Commands {
        Commands::Coordinator(Coordinator { command })
    }
    assert!(!writes_registry(&coordinator(
        CoordinatorCommand::RepairReports(RepairReports {
            from: None,
            apply: false,
        })
    )));
    assert!(writes_registry(&coordinator(
        CoordinatorCommand::RepairReports(RepairReports {
            from: Some("coord-old".to_owned()),
            apply: true,
        })
    )));
    let audit = Cli::try_parse_from(["agentctl", "coordinator", "repair-reports"]).unwrap();
    assert!(matches!(
        audit.command,
        Some(Commands::Coordinator(Coordinator {
            command: CoordinatorCommand::RepairReports(RepairReports {
                from: None,
                apply: false,
            }),
        }))
    ));
    let applied = Cli::try_parse_from([
        "agentctl",
        "coordinator",
        "repair-reports",
        "--from",
        "coord-old",
        "--apply",
    ])
    .unwrap();
    assert!(matches!(
        &applied.command,
        Some(Commands::Coordinator(Coordinator {
            command: CoordinatorCommand::RepairReports(RepairReports {
                from: Some(from),
                apply: true,
            }),
        })) if from == "coord-old"
    ));
    for (arguments, needles) in [
        (
            &["agentctl", "coordinator", "--help"][..],
            &[
                "agentctl coordinator repair-reports --apply",
                "first rewires the reports the old generation's tokens prove",
                "direct_reports.rewired",
                "direct_reports.coordinator_edge_cleared",
                "would leave it in a raw cycle",
            ][..],
        ),
        (
            &["agentctl", "coordinator", "repair-reports", "--help"][..],
            &[
                "agentctl --registry ~/project/.agentctl coordinator repair-reports --apply",
                "--from coord-old --apply",
                "dry-run audit that takes no lock and writes nothing",
                "default: the designated coordinator's own name",
                "never an alias lookup",
                "never claimed",
                "no readable record here answers to",
                "not a designation history",
                "--apply refuses while any record stands unreadable",
                "would_clear_coordinator_edge or coordinator_edge_cleared",
                "agentctl-coordinator-repair-reports/v1",
                "repair_command",
                "Exit 0",
                "1 when no designated coordinator resolves",
                "--apply meets an unreadable record",
                "2 for a usage error",
                "75 when the registry or a lock cannot be read or taken",
            ][..],
        ),
    ] {
        let help = Cli::try_parse_from(arguments.iter().copied())
            .err()
            .unwrap()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in needles {
            assert!(
                flat.contains(needle),
                "{arguments:?} help lacks {needle}: {flat}"
            );
        }
    }
}

#[test]
fn pacing_parses_reads_no_registry_writer_and_documents_its_limits() {
    let parsed = Cli::try_parse_from(["agentctl", "pacing"]).unwrap();
    assert!(matches!(
        parsed.command,
        Some(Commands::Pacing(Pacing {
            state_dir: None,
            days: 7
        }))
    ));
    assert!(!writes_registry(parsed.command.as_ref().unwrap()));
    assert!(Cli::try_parse_from(["agentctl", "pacing", "--days", "0"]).is_err());
    assert!(Cli::try_parse_from(["agentctl", "pacing", "--days", "366"]).is_err());
    assert!(
        Cli::try_parse_from(["agentctl", "pacing", "--days", "30", "--state-dir", "/w"]).is_ok()
    );
    let help = Cli::try_parse_from(["agentctl", "pacing", "--help"])
        .err()
        .unwrap()
        .to_string();
    let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "agentctl pacing --days 30",
        "agentctl-pacing/v1",
        "unjoinable",
        "ambiguous",
        "uncertain",
        "failed-archive-",
        "nearest rank",
        "total queue delay",
        "rolling 60 seconds",
        "90 days",
        "Exit 0",
    ] {
        assert!(flat.contains(needle), "pacing help lacks {needle}: {flat}");
    }
}
